//! Upgrade old inbox IDs and their dismissal marks in one transaction.

use super::{parse_mark_time, Cache, CacheError, Thread};
use rusqlite::{params, OptionalExtension};

pub(super) fn parts(id: &str) -> (&str, &str) {
    id.strip_prefix("forge:")
        .and_then(|r| r.split_once(':'))
        .unwrap_or(("github", id))
}
pub(super) fn wire(owner: &str, native: &str) -> String {
    if owner == "github" {
        native.to_string()
    } else {
        format!("forge:{owner}:{native}")
    }
}
pub(super) fn normalized(id: &str) -> String {
    let (owner, native) = parts(id);
    wire(owner, native)
}

fn carry_local_state(old: &Thread, current: &mut Thread) {
    if old.repository.key != current.repository.key {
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

/// Earlier GitLab versions stored one row per To-Do. A fresh snapshot groups
/// all pending To-Dos for an MR or issue. Match by native membership or the
/// old thread's repository, target kind and IID, inside this account only.
pub(super) fn reconcile_gitlab_groups(
    tx: &rusqlite::Transaction<'_>,
    owner: &str,
    current: &mut [Thread],
    aliases: &std::collections::BTreeMap<String, String>,
) -> Result<(), CacheError> {
    use perch_core::{ItemKind, SubjectKey};
    use std::collections::HashMap;
    let subject = |t: &Thread| {
        let kind = match t.subject.kind {
            perch_core::model::SubjectKind::Issue => ItemKind::Issue,
            perch_core::model::SubjectKind::PullRequest => ItemKind::PullRequest,
            _ => return None,
        };
        Some(SubjectKey::new(
            t.repository.key.clone(),
            kind,
            t.number_hint()?,
        ))
    };
    let mut by_id = HashMap::new();
    let mut by_subject = HashMap::new();
    for (index, row) in current.iter().enumerate() {
        let native = parts(&row.id).1;
        let Some((project, target)) = native
            .strip_prefix("gl:todo:")
            .and_then(|s| s.split_once(':'))
        else {
            continue;
        };
        let Some(key) = subject(row) else { continue };
        let kind = if key.kind == ItemKind::Issue {
            "issue"
        } else {
            "mr"
        };
        if project.parse::<u64>().ok().is_none_or(|n| n == 0)
            || target != format!("{kind}:{}", key.number)
        {
            continue;
        }
        by_id.insert(native.to_owned(), index);
        // A reused repository name can refer to two distinct project IDs.
        by_subject
            .entry(key)
            .and_modify(|prior| *prior = None)
            .or_insert(Some(index));
    }
    if by_id.is_empty() {
        return Ok(());
    }
    let mut read=tx.prepare(
        "SELECT id,json,NULL FROM threads WHERE forge_id=?1 AND id GLOB 'gl:todo:[0-9]*' AND instr(substr(id,9),':')=0
         UNION ALL SELECT thread_id,json,updated_at FROM notification_dismissals WHERE forge_id=?1 AND thread_id GLOB 'gl:todo:[0-9]*' AND instr(substr(thread_id,9),':')=0")?;
    let old = read
        .query_map([owner], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, json, marked) in old {
        let old: Option<Thread> = json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        let old_subject = old.as_ref().and_then(subject);
        let member = aliases
            .get(&id)
            .and_then(|native| by_id.get(native))
            .copied();
        let index = member.or_else(|| by_subject.get(old_subject.as_ref()?).copied().flatten());
        let Some(row) = index.map(|i| &mut current[i]) else {
            continue;
        };
        if old_subject.is_some() && old_subject != subject(row) {
            continue;
        }
        if let Some(old) = old {
            carry_local_state(&old, row)
        }
        if let Some(stamp) = marked {
            let native = parts(&row.id).1;
            let existing:Option<String>=tx.query_row("SELECT updated_at FROM notification_dismissals WHERE forge_id=?1 AND thread_id=?2",params![owner,native],|r|r.get(0)).optional()?;
            let existing = existing
                .as_deref()
                .map(|s| parse_mark_time(native, "updated_at", s))
                .transpose()?;
            let incoming = parse_mark_time(&id, "updated_at", &stamp)?;
            if existing.is_none_or(|prior| incoming > prior) {
                // A complete snapshot below supplies the grouped row's JSON,
                // including when the old mark had only its revision.
                tx.execute("INSERT INTO notification_dismissals(forge_id,thread_id,updated_at,snoozed_until)
                      SELECT forge_id,?3,updated_at,snoozed_until FROM notification_dismissals WHERE forge_id=?1 AND thread_id=?2
                      ON CONFLICT(forge_id,thread_id) DO UPDATE SET updated_at=excluded.updated_at,snoozed_until=excluded.snoozed_until",
                    params![owner,id,native])?;
            }
            tx.execute(
                "DELETE FROM notification_dismissals WHERE forge_id=?1 AND thread_id=?2",
                params![owner, id],
            )?;
        }
    }
    Ok(())
}

#[derive(Debug)]
struct Row {
    id: String,
    owner: String,
    stamp: String,
    thread: Option<Thread>,
    raw: Option<String>,
    until: Option<String>,
}

const SCHEMA: &str = r#"
CREATE TABLE threads (
    position INTEGER NOT NULL, id TEXT NOT NULL, updated_at TEXT NOT NULL, json TEXT NOT NULL,
    forge_id TEXT NOT NULL DEFAULT 'github', PRIMARY KEY(forge_id,id), UNIQUE(forge_id,position)
);
CREATE TABLE notification_dismissals (
    thread_id TEXT NOT NULL, updated_at TEXT NOT NULL, json TEXT, snoozed_until TEXT,
    forge_id TEXT NOT NULL DEFAULT 'github', PRIMARY KEY(forge_id,thread_id)
);
"#;

fn rows(tx: &rusqlite::Transaction<'_>, marks: bool) -> Result<Vec<Row>, CacheError> {
    let sql = if marks {
        "SELECT thread_id,forge_id,updated_at,json,snoozed_until FROM notification_dismissals ORDER BY thread_id, forge_id"
    } else {
        "SELECT id,forge_id,updated_at,json,NULL FROM threads ORDER BY position,forge_id"
    };
    let mut stmt = tx.prepare(sql)?;
    let mapped = stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get(4)?,
        ))
    })?;
    let mut result = Vec::new();
    for row in mapped {
        let (id, owner, stamp, json, until) = row?;
        result.push(Row {
            id,
            owner,
            stamp,
            thread: json.as_deref().and_then(|s| serde_json::from_str(s).ok()),
            raw: json,
            until,
        });
    }
    Ok(result)
}

fn write_rows(
    tx: &rusqlite::Transaction<'_>,
    rows: Vec<Row>,
    marks: bool,
) -> Result<(), CacheError> {
    let mut merged: Vec<Row> = Vec::new();
    let mut by_id = std::collections::HashMap::new();
    for mut r in rows {
        let key = (r.owner.clone(), r.id.clone());
        if let Some(&index) = by_id.get(&key) {
            let dest: &mut Row = &mut merged[index];
            let old_at = parse_mark_time(&dest.id, "updated_at", &dest.stamp)?;
            let new_at = parse_mark_time(&r.id, "updated_at", &r.stamp)?;
            if new_at > old_at || (new_at == old_at && r.thread.is_some() && dest.thread.is_none())
            {
                std::mem::swap(dest, &mut r);
            }
            if let (Some(old), Some(current)) = (r.thread.as_ref(), dest.thread.as_mut()) {
                carry_local_state(old, current);
                dest.raw = None;
            }
        } else {
            by_id.insert(key, merged.len());
            merged.push(r);
        }
    }
    let mut positions = std::collections::HashMap::<String, i64>::new();
    for r in merged {
        let json = match r.raw {
            Some(raw) => Some(raw),
            None => r.thread.as_ref().map(serde_json::to_string).transpose()?,
        };
        if marks {
            tx.execute("INSERT INTO notification_dismissals(forge_id,thread_id,updated_at,json,snoozed_until) VALUES(?1,?2,?3,?4,?5)",params![r.owner,r.id,r.stamp,json,r.until])?;
        } else {
            let pos = positions.entry(r.owner.clone()).or_default();
            tx.execute(
                "INSERT INTO threads(forge_id,id,updated_at,json,position) VALUES(?1,?2,?3,?4,?5)",
                params![r.owner, r.id, r.stamp, json, *pos],
            )?;
            *pos += 1;
        }
    }
    Ok(())
}

pub(super) fn migrate(tx: &rusqlite::Transaction<'_>) -> Result<(), CacheError> {
    for table in ["threads", "notification_dismissals"] {
        if !super::has_column(tx, table, "forge_id")? {
            tx.execute(
                &format!("ALTER TABLE {table} ADD COLUMN forge_id TEXT NOT NULL DEFAULT 'github'"),
                [],
            )?;
        }
    }
    let canonicalize = |mut rows: Vec<Row>| {
        for r in &mut rows {
            if let Some((owner, native)) =
                r.id.strip_prefix("forge:")
                    .and_then(|rest| rest.split_once(':'))
            {
                r.owner = owner.to_owned();
                r.id = native.to_owned();
            }
            if r.owner != "github" {
                let expected = wire(&r.owner, &r.id);
                if let Some(t) = r.thread.as_mut().filter(|t| t.id != expected) {
                    t.id = expected;
                    r.raw = None;
                }
            }
        }
        rows
    };
    let threads = canonicalize(rows(tx, false)?);
    let marks = canonicalize(rows(tx, true)?);
    tx.execute_batch("DROP TABLE threads; DROP TABLE notification_dismissals;")?;
    tx.execute_batch(SCHEMA)?;
    write_rows(tx, threads, false)?;
    write_rows(tx, marks, true)?;
    // V42 seeded an otherwise unused cursor key. The legacy validator is
    // authoritative, including its absence after a credential reset.
    tx.execute(
        "DELETE FROM meta WHERE key='notifications_cursor:github'",
        [],
    )?;
    tx.execute("INSERT INTO meta(key,value) SELECT 'notifications_cursor:github',value FROM meta WHERE key=?1",[super::NOTIFICATIONS_LAST_MODIFIED_KEY])?;
    tx.execute(
        "DELETE FROM meta WHERE key=?1",
        [super::NOTIFICATIONS_LAST_MODIFIED_KEY],
    )?;
    Ok(())
}
impl Cache {
    pub fn rekey_notifications(
        &self,
        key: impl Fn(&str, Option<&str>, Option<&Thread>) -> (String, String),
    ) -> Result<(), CacheError> {
        let tx = self.conn.unchecked_transaction()?;
        let bound: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM meta WHERE key='notifications.account_keys')",
            [],
            |r| r.get(0),
        )?;
        for marks in [false, true] {
            let mut entries = rows(&tx, marks)?;
            let mut changed = false;
            for r in &mut entries {
                let fallback = wire(&r.owner, &r.id);
                let previous = r
                    .thread
                    .as_ref()
                    .map_or(fallback.as_str(), |t| t.id.as_str());
                let (next, owner) = key(
                    previous,
                    (bound || r.owner != "github").then_some(r.owner.as_str()),
                    r.thread.as_ref(),
                );
                let native = parts(&next).1.to_owned();
                changed |=
                    (r.thread.is_some() && previous != next) || native != r.id || owner != r.owner;
                if let Some(t) = r.thread.as_mut().filter(|t| t.id != next) {
                    t.id = next;
                    r.raw = None;
                }
                r.id = native;
                r.owner = owner;
            }
            if changed {
                tx.execute(
                    if marks {
                        "DELETE FROM notification_dismissals"
                    } else {
                        "DELETE FROM threads"
                    },
                    [],
                )?;
                write_rows(&tx, entries, marks)?;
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
