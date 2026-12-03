//! Upgrade old inbox IDs and their dismissal marks in one transaction.

use super::{parse_mark_time, Cache, CacheError, Thread};
use rusqlite::{params, OptionalExtension};

pub(super) fn account(id: &str) -> &str {
    id.strip_prefix("forge:")
        .and_then(|rest| rest.split_once(':'))
        .map_or("github", |(owner, _)| owner)
}

fn carry_local_state(old: &Thread, current: &mut Thread) {
    if !old
        .repository
        .full_name
        .eq_ignore_ascii_case(&current.repository.full_name)
    {
        return;
    }
    current.restored_at = current.restored_at.max(old.restored_at);
    if old.local_read && old.updated_at == current.updated_at {
        current.local_read = true;
        current.unread = false;
        current.last_read_at = current.last_read_at.max(old.last_read_at);
    } else if old.local_unread && !current.unread && !current.local_read {
        current.local_unread = true;
        current.unread = true;
    }
    if current.subject_snapshot.is_none() {
        current.subject_snapshot.clone_from(&old.subject_snapshot);
    }
    if current.run_snapshot.is_none() {
        current.run_snapshot.clone_from(&old.run_snapshot);
    }
}

impl Cache {
    /// Move a legacy native ID together with its serialized thread, read state
    /// and any Done or Snoozed watermark. Rows with unknown provenance retain
    /// their marks under the inaccessible ID supplied by the routing layer.
    pub fn rekey_notifications(
        &self,
        key: impl Fn(&str, Option<&str>, Option<&Thread>) -> (String, String),
    ) -> Result<(), CacheError> {
        let tx = self.conn.unchecked_transaction()?;
        // Old binaries left forge_id at its default for GitLab and Enterprise.
        // After the upgrade each new watermark, even without JSON, records its source.
        let bound: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM meta WHERE key='notifications.account_keys')",
            [],
            |r| r.get(0),
        )?;
        for (table, column) in [("threads", "id"), ("notification_dismissals", "thread_id")] {
            let updates = {
                let mut stmt = tx.prepare(&format!(
                    "SELECT {column}, forge_id, updated_at, json FROM {table}"
                ))?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                })?;
                let mut updates = Vec::new();
                for row in rows {
                    let (id, owner, stamp, json) = row?;
                    let mut thread: Option<Thread> =
                        json.as_deref().map(serde_json::from_str).transpose()?;
                    let (next, source) = key(
                        &id,
                        (bound || owner != "github").then_some(owner.as_str()),
                        thread.as_ref(),
                    );
                    if id != next || source != owner {
                        if let Some(t) = &mut thread {
                            t.id.clone_from(&next);
                        }
                        updates.push((id, next, source, stamp, thread));
                    }
                }
                updates
            };
            for (id, next, owner, stamp, mut thread) in updates {
                if id != next {
                    let collision = tx
                        .query_row(
                            &format!("SELECT updated_at, json FROM {table} WHERE {column}=?1"),
                            [&next],
                            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                        )
                        .optional()?;
                    if let Some((dest_stamp, json)) = collision {
                        let source_at = parse_mark_time(&id, "updated_at", &stamp)?;
                        let dest_at = parse_mark_time(&next, "updated_at", &dest_stamp)?;
                        let mut dest: Option<Thread> =
                            json.as_deref().map(serde_json::from_str).transpose()?;
                        let source_wins = source_at > dest_at
                            || (source_at == dest_at && thread.is_some() && dest.is_none());
                        if source_wins {
                            if let (Some(old), Some(current)) = (&dest, &mut thread) {
                                carry_local_state(old, current);
                            }
                            tx.execute(&format!("DELETE FROM {table} WHERE {column}=?1"), [&next])?;
                        } else {
                            if let (Some(old), Some(current)) = (&thread, &mut dest) {
                                carry_local_state(old, current);
                                tx.execute(
                                    &format!("UPDATE {table} SET json=?2 WHERE {column}=?1"),
                                    params![next, serde_json::to_string(current)?],
                                )?;
                            }
                            tx.execute(&format!("DELETE FROM {table} WHERE {column}=?1"), [&id])?;
                            continue;
                        }
                    }
                }
                let json = thread.as_ref().map(serde_json::to_string).transpose()?;
                tx.execute(
                    &format!(
                        "UPDATE {table} SET {column}=?2, forge_id=?3, json=?4 WHERE {column}=?1"
                    ),
                    params![id, next, owner, json],
                )?;
            }
        }
        tx.execute(
            "INSERT OR IGNORE INTO meta(key,value) VALUES ('notifications.account_keys','1')",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }
}
