//! Remote IDs belong to an item. Existing row IDs remain the durable targets
//! of drafts, runs, findings, and submission outcomes.
use super::{has_column, CacheError};
use rusqlite::{params, Connection, Transaction};

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<(), CacheError> {
    if !has_column(tx, "comment_messages", "worktree_id")? {
        tx.execute(
            "ALTER TABLE comment_messages ADD COLUMN worktree_id TEXT",
            [],
        )?;
    }
    tx.execute_batch(
        "UPDATE comment_messages SET worktree_id = (SELECT worktree_id FROM comment_threads t
             WHERE t.id = comment_messages.thread_id) WHERE worktree_id IS NULL;",
    )?;
    if has_column(tx, "comment_threads", "github_id")?
        && has_column(tx, "comment_threads", "node_id")?
        && has_column(tx, "comment_messages", "github_id")?
        && has_column(tx, "comment_messages", "node_id")?
    {
        for table in ["comment_threads", "comment_messages"] {
            tx.execute_batch(&format!(
                // Older adapters wrote zero for a missing native ID even when the
                // receipt supplied a real, distinct opaque node for each reply.
                "UPDATE {table} SET github_id=NULL WHERE trim(github_id) IN ('', '0');
                 UPDATE {table} SET remote_id=NULL WHERE trim(remote_id) IN ('', '0', 'gh:rest:0');
                 UPDATE {table} SET node_id=NULL WHERE trim(node_id) IN ('', '0', 'gh:rest:0');
                 UPDATE {table} SET remote_id = CASE
                     WHEN NULLIF(node_id,'') IS NOT NULL AND instr(node_id,':') > 0 THEN node_id
                     WHEN NULLIF(node_id,'') IS NOT NULL THEN 'gh:node:' || node_id
                     WHEN github_id IS NOT NULL THEN 'gh:rest:' || github_id
                 END WHERE origin = 'github' AND (remote_id IS NULL OR remote_id = github_id);"
            ))?;
        }
        // A v43 refresh could insert the server's mirror while a locally posted
        // draft was waiting for its receipt. Fold that copy into the authored row.
        // At most one local authoring identity can be chosen without guessing.
        for table in ["comment_messages", "comment_threads"] {
            coalesce_mirrors(tx, table, "github_id")?;
            coalesce_mirrors(tx, table, "remote_id")?;
        }
        tx.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS comment_threads_remote
                 ON comment_threads(worktree_id,remote_id) WHERE remote_id IS NOT NULL;
             CREATE UNIQUE INDEX IF NOT EXISTS comment_messages_remote
                 ON comment_messages(worktree_id,remote_id) WHERE remote_id IS NOT NULL;
             CREATE UNIQUE INDEX IF NOT EXISTS comment_threads_native
                 ON comment_threads(worktree_id,github_id) WHERE github_id IS NOT NULL;
             CREATE UNIQUE INDEX IF NOT EXISTS comment_messages_native
                 ON comment_messages(worktree_id,github_id) WHERE github_id IS NOT NULL;",
        )?;
    }
    create_scope_triggers(tx)?;
    Ok(())
}

fn create_scope_triggers(conn: &Connection) -> Result<(), CacheError> {
    conn.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS comment_message_scope_insert BEFORE INSERT ON comment_messages
         WHEN NEW.worktree_id IS NOT NULL AND NEW.worktree_id IS NOT
             (SELECT worktree_id FROM comment_threads WHERE id=NEW.thread_id)
         BEGIN SELECT RAISE(ABORT,'comment belongs to another item'); END;
         CREATE TRIGGER IF NOT EXISTS comment_message_scope_default AFTER INSERT ON comment_messages
         WHEN NEW.worktree_id IS NULL
         BEGIN UPDATE comment_messages SET worktree_id =
             (SELECT worktree_id FROM comment_threads WHERE id=NEW.thread_id) WHERE id=NEW.id; END;
         CREATE TRIGGER IF NOT EXISTS comment_message_scope_update BEFORE UPDATE OF worktree_id,thread_id
             ON comment_messages WHEN (OLD.thread_id != NEW.thread_id AND OLD.worktree_id IS NOT NEW.worktree_id)
             OR NEW.worktree_id IS NOT (SELECT worktree_id FROM comment_threads WHERE id=NEW.thread_id)
         BEGIN SELECT RAISE(ABORT,'comment belongs to another item'); END;
         CREATE TRIGGER IF NOT EXISTS comment_thread_scope_move AFTER UPDATE OF worktree_id ON comment_threads
         WHEN OLD.worktree_id <> NEW.worktree_id
         BEGIN UPDATE comment_messages SET worktree_id=NEW.worktree_id WHERE thread_id=NEW.id; END;",
    )?;
    Ok(())
}

pub(super) fn create_indexes_and_triggers_v46(conn: &Connection) -> Result<(), CacheError> {
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS comment_threads_remote
             ON comment_threads(worktree_id,remote_id) WHERE remote_id IS NOT NULL;
         CREATE UNIQUE INDEX IF NOT EXISTS comment_threads_root
             ON comment_threads(worktree_id,root_comment_id) WHERE root_comment_id IS NOT NULL;
         CREATE UNIQUE INDEX IF NOT EXISTS comment_messages_remote
             ON comment_messages(worktree_id,remote_id) WHERE remote_id IS NOT NULL;
         CREATE INDEX IF NOT EXISTS comment_threads_alias
             ON comment_threads(worktree_id,legacy_alias) WHERE legacy_alias IS NOT NULL;
         CREATE INDEX IF NOT EXISTS comment_messages_alias
             ON comment_messages(worktree_id,legacy_alias) WHERE legacy_alias IS NOT NULL;",
    )?;
    create_scope_triggers(conn)
}

pub(super) fn migrate_45_to_46(tx: &Transaction<'_>) -> Result<(), CacheError> {
    tx.execute_batch(
        "DROP INDEX IF EXISTS comment_threads_native;
         DROP INDEX IF EXISTS comment_messages_native;
         DROP INDEX IF EXISTS comment_threads_remote;
         DROP INDEX IF EXISTS comment_threads_root;
         DROP INDEX IF EXISTS comment_messages_remote;
         DROP INDEX IF EXISTS comment_threads_alias;
         DROP INDEX IF EXISTS comment_messages_alias;
         DROP TRIGGER IF EXISTS comment_message_scope_insert;
         DROP TRIGGER IF EXISTS comment_message_scope_default;
         DROP TRIGGER IF EXISTS comment_message_scope_update;
         DROP TRIGGER IF EXISTS comment_thread_scope_move;",
    )?;
    for (table, column, def) in [
        ("comment_threads", "root_comment_id", "TEXT"),
        ("comment_threads", "reply_handle", "TEXT"),
        ("comment_threads", "resolve_handle", "TEXT"),
        (
            "comment_threads",
            "has_remote_state",
            "INTEGER NOT NULL DEFAULT 0",
        ),
        ("comment_threads", "legacy_alias", "TEXT"),
        ("comment_messages", "handle", "TEXT"),
        ("comment_messages", "legacy_alias", "TEXT"),
    ] {
        if !has_column(tx, table, column)? {
            tx.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {def}"),
                [],
            )?;
        }
    }

    let threads_has_github_id = has_column(tx, "comment_threads", "github_id")?;
    let messages_has_github_id = has_column(tx, "comment_messages", "github_id")?;
    let threads_has_node_id = has_column(tx, "comment_threads", "node_id")?;
    let messages_has_node_id = has_column(tx, "comment_messages", "node_id")?;
    let has_github_id = threads_has_github_id && messages_has_github_id;

    if threads_has_github_id
        || messages_has_github_id
        || threads_has_node_id
        || messages_has_node_id
    {
        let msg_gh_col = if messages_has_github_id {
            "github_id"
        } else {
            "NULL"
        };
        let msg_node_col = if messages_has_node_id {
            "node_id"
        } else {
            "NULL"
        };
        let thread_gh_col = if threads_has_github_id {
            "github_id"
        } else {
            "NULL"
        };
        let thread_node_col = if threads_has_node_id {
            "node_id"
        } else {
            "NULL"
        };
        if threads_has_github_id {
            tx.execute_batch(
                "UPDATE comment_threads SET github_id=NULL WHERE trim(github_id) IN ('', '0');",
            )?;
        }
        if messages_has_github_id {
            tx.execute_batch(
                "UPDATE comment_messages SET github_id=NULL WHERE trim(github_id) IN ('', '0');",
            )?;
        }
        if threads_has_node_id {
            tx.execute_batch(
                "UPDATE comment_threads SET node_id=NULL WHERE trim(node_id) IN ('', '0', 'gh:rest:0');",
            )?;
        }
        if messages_has_node_id {
            tx.execute_batch(
                "UPDATE comment_messages SET node_id=NULL WHERE trim(node_id) IN ('', '0', 'gh:rest:0');",
            )?;
        }

        let messages = {
            let mut stmt = tx.prepare(&format!(
                "SELECT id, origin, {msg_gh_col}, {msg_node_col}, remote_id FROM comment_messages"
            ))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        for (id, origin, github_id, node_id, remote_id) in messages {
            let clean = |s: &Option<String>| {
                s.as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
            };
            let gh = clean(&github_id);
            let node = clean(&node_id);
            let old_remote = clean(&remote_id);
            let new_remote = if origin != "github" {
                old_remote.clone()
            } else {
                match old_remote.as_deref() {
                    Some(r) if r.starts_with("gh:rest:") => {
                        let suffix = &r["gh:rest:".len()..];
                        Some(format!("gh:rc:{suffix}"))
                    }
                    Some(r)
                        if r.starts_with("gh:rc:")
                            || r.starts_with("gh:ic:")
                            || r.starts_with("gh:rev:")
                            || r == "gh:body" =>
                    {
                        Some(r.to_owned())
                    }
                    Some(r) if r.contains(':') && !r.starts_with("gh:") => Some(r.to_owned()),
                    Some(_) | None => {
                        if let Some(g) = &gh {
                            Some(format!("gh:rc:{g}"))
                        } else {
                            old_remote.clone().or_else(|| {
                                node.as_deref().map(|n| {
                                    if n.contains(':') {
                                        n.to_owned()
                                    } else {
                                        format!("gh:node:{n}")
                                    }
                                })
                            })
                        }
                    }
                }
            };
            let alias = if gh.is_none() {
                node.clone().or_else(|| {
                    old_remote
                        .as_deref()
                        .and_then(|r| r.strip_prefix("gh:node:"))
                        .map(str::to_owned)
                })
            } else {
                None
            };
            // No handle: a read of the item gives each row the one its forge
            // acts on it by, and the engine reads it before acting on one without.
            tx.execute(
                "UPDATE comment_messages SET remote_id=?2, handle=NULL, legacy_alias=?3 WHERE id=?1",
                params![id, new_remote, alias],
            )?;
        }

        let threads = {
            let mut stmt = tx.prepare(&format!(
                "SELECT id, origin, {thread_gh_col}, {thread_node_col}, remote_id FROM comment_threads"
            ))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        for (id, origin, github_id, node_id, remote_id) in threads {
            let clean = |s: &Option<String>| {
                s.as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
            };
            let gh = clean(&github_id);
            let node = clean(&node_id);
            let old_remote = clean(&remote_id);
            let has_state = origin == "github"
                && (node.is_some()
                    || old_remote
                        .as_deref()
                        .is_some_and(|r| !r.starts_with("gh:rest:")));
            let alias = if gh.is_none() {
                node.clone().or_else(|| {
                    old_remote
                        .as_deref()
                        .and_then(|r| r.strip_prefix("gh:node:"))
                        .map(str::to_owned)
                })
            } else {
                None
            };
            let fallback_remote = if origin != "github" {
                None
            } else {
                match old_remote.as_deref() {
                    Some(r) if r.starts_with("gh:rest:") => {
                        Some(format!("gh:rc:{}", &r["gh:rest:".len()..]))
                    }
                    Some(r) if r.contains(':') && !r.starts_with("gh:") => Some(r.to_owned()),
                    Some(_) | None => gh.as_deref().map(|g| format!("gh:rc:{g}")).or(old_remote),
                }
            };
            tx.execute(
                "UPDATE comment_threads
                 SET reply_handle=NULL, resolve_handle=NULL, has_remote_state=?2, legacy_alias=?3,
                     remote_id=?4
                 WHERE id=?1",
                params![id, has_state as i64, alias, fallback_remote],
            )?;
        }

        // Derive canonical thread `remote_id` and `root_comment_id` via pure SQL join
        // to the matching root message's `remote_id` (falling back to the earliest
        // remote message when migrating a v43 node-only thread without `github_id`).
        if has_github_id {
            tx.execute_batch(
                "UPDATE comment_threads SET remote_id = COALESCE(
                     (SELECT m.remote_id FROM comment_messages m
                      WHERE m.thread_id = comment_threads.id
                        AND m.remote_id IS NOT NULL
                        AND comment_threads.github_id IS NOT NULL
                        AND EXISTS (
                            SELECT 1 FROM comment_messages m2
                            WHERE m2.id = m.id AND m2.github_id = comment_threads.github_id
                        )
                      LIMIT 1),
                     (SELECT m.remote_id FROM comment_messages m
                      WHERE m.thread_id = comment_threads.id
                        AND m.remote_id IS NOT NULL
                        AND comment_threads.github_id IS NULL
                      ORDER BY m.created_at, m.rowid
                      LIMIT 1),
                     remote_id
                 )
                 WHERE origin = 'github';",
            )?;
        } else {
            tx.execute_batch(
                "UPDATE comment_threads SET remote_id = COALESCE(
                     (SELECT m.remote_id FROM comment_messages m
                      WHERE m.thread_id = comment_threads.id
                        AND m.remote_id IS NOT NULL
                      ORDER BY m.created_at, m.rowid
                      LIMIT 1),
                     remote_id
                 )
                 WHERE origin = 'github';",
            )?;
        }
        tx.execute_batch(
            "UPDATE comment_threads SET root_comment_id = remote_id WHERE remote_id IS NOT NULL;",
        )?;

        if has_column(tx, "comment_threads", "github_id")? {
            tx.execute("ALTER TABLE comment_threads DROP COLUMN github_id", [])?;
        }
        if has_column(tx, "comment_threads", "node_id")? {
            tx.execute("ALTER TABLE comment_threads DROP COLUMN node_id", [])?;
        }
        if has_column(tx, "comment_messages", "github_id")? {
            tx.execute("ALTER TABLE comment_messages DROP COLUMN github_id", [])?;
        }
        if has_column(tx, "comment_messages", "node_id")? {
            tx.execute("ALTER TABLE comment_messages DROP COLUMN node_id", [])?;
        }
    }

    create_indexes_and_triggers_v46(tx)?;
    Ok(())
}

/// The key a build before schema 47 kept a remote thread under when its
/// root's `RemoteId` ended in a positive number: its item and that number
/// alone. `None` where that build's key is the one a read gives the row
/// now, the whole `RemoteId`.
///
/// Such a build left a thread its read no longer listed with neither a
/// `RemoteId` nor a root, kept for what Perch put under it. A later read
/// that lists the thread again finds that row by this key alone (see
/// `ingest_review_threads_on`).
pub(super) fn pre_v47_thread_key(item_id: &str, root: &perch_core::RemoteId) -> Option<String> {
    let (_, number) = root.as_str().rsplit_once(':')?;
    let positive = !number.is_empty()
        && !number.starts_with('0')
        && number.bytes().all(|b| b.is_ascii_digit())
        && number.parse::<u64>().is_ok();
    positive.then(|| format!("remote:{}:{item_id}:{number}", item_id.len()))
}

/// The envelope schema 46 wrapped an old row's ids in, as its handle. No
/// forge reads it any more.
const LEGACY_HANDLE_V0: &str = "legacy_v0:";

/// Clear every handle schema 46 made a `legacy_v0:` envelope of, keeping the
/// rows, their `RemoteId`s, roots and legacy aliases, and the drafts,
/// findings and runs on them. A read of the item gives each row the handle
/// its forge acts on it by, and the engine reads the item again before
/// acting on a row without one. Kept discussions and items never held the
/// envelope, but any value carrying it is dropped from them all the same.
/// Then each kept issue's `node_id` becomes its `handle` (see
/// `fold_issue_node_ids`).
pub(super) fn migrate_46_to_47(tx: &Transaction<'_>) -> Result<(), CacheError> {
    let envelope = format!("{LEGACY_HANDLE_V0}*");
    for (table, column) in [
        ("comment_threads", "reply_handle"),
        ("comment_threads", "resolve_handle"),
        ("comment_messages", "handle"),
    ] {
        tx.execute(
            &format!("UPDATE {table} SET {column}=NULL WHERE {column} GLOB ?1"),
            [&envelope],
        )?;
    }
    let anywhere = format!("*{LEGACY_HANDLE_V0}*");
    for (table, key, column) in [
        ("discussions", "item_id", "json"),
        ("items", "id", "subject_json"),
    ] {
        let rows = {
            let mut stmt = tx.prepare(&format!(
                "SELECT {key}, {column} FROM {table} WHERE {column} GLOB ?1"
            ))?;
            let rows = stmt
                .query_map([&anywhere], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        for (id, json) in rows {
            let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&json) else {
                continue;
            };
            if drop_legacy_handles(&mut value) {
                tx.execute(
                    &format!("UPDATE {table} SET {column}=?2 WHERE {key}=?1"),
                    params![id, value.to_string()],
                )?;
            }
        }
    }
    fold_issue_node_ids(tx)
}

/// An issue no longer has a `node_id` of its own: the node GitHub acts on
/// an issue by is its handle, as an older GitLab build's issue id kept
/// there is. Each kept issue, in an item or in the repository history, has
/// the key moved into `handle` where it has none and dropped where it
/// does, so it reads with the handle it was kept with.
fn fold_issue_node_ids(tx: &Transaction<'_>) -> Result<(), CacheError> {
    for (table, key, column) in [
        ("items", "id", "subject_json"),
        ("history_subjects", "id", "subject_json"),
    ] {
        let rows = {
            let mut stmt = tx.prepare(&format!(
                "SELECT {key}, {column} FROM {table}
                 WHERE json_valid({column}) AND json_extract({column}, '$.kind') = 'issue'
                   AND json_type({column}, '$.node_id') IS NOT NULL"
            ))?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        for (id, json) in rows {
            let Ok(serde_json::Value::Object(mut fields)) = serde_json::from_str(&json) else {
                continue;
            };
            let node = fields.remove("node_id");
            let has_handle = fields
                .get("handle")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|h| !h.is_empty());
            if let Some(node) = node.filter(|n| n.as_str().is_some_and(|n| !n.is_empty())) {
                if !has_handle {
                    fields.insert("handle".into(), node);
                }
            }
            tx.execute(
                &format!("UPDATE {table} SET {column}=?2 WHERE {key}=?1"),
                params![id, serde_json::Value::Object(fields).to_string()],
            )?;
        }
    }
    Ok(())
}

/// Take every handle that is a `legacy_v0:` envelope out of `value`, so its
/// row reads as kept without one. Only the fields a handle is kept under,
/// every one of which reads as absent when missing: a comment's text may
/// start the same way. Whether any was.
fn drop_legacy_handles(value: &mut serde_json::Value) -> bool {
    const HANDLE_FIELDS: [&str; 4] = ["handle", "node_id", "reply_handle", "resolve_handle"];
    match value {
        serde_json::Value::Object(fields) => {
            let before = fields.len();
            fields.retain(|key, v| {
                !HANDLE_FIELDS.contains(&key.as_str())
                    || !v.as_str().is_some_and(|s| s.starts_with(LEGACY_HANDLE_V0))
            });
            let mut dropped = fields.len() != before;
            for v in fields.values_mut() {
                dropped |= drop_legacy_handles(v);
            }
            dropped
        }
        serde_json::Value::Array(items) => items
            .iter_mut()
            .fold(false, |dropped, v| drop_legacy_handles(v) | dropped),
        _ => false,
    }
}

fn coalesce_mirrors(tx: &Transaction<'_>, table: &str, key: &str) -> Result<(), CacheError> {
    let mut groups = tx.prepare(&format!(
        "SELECT worktree_id,{key} FROM {table} WHERE {key} IS NOT NULL
         GROUP BY worktree_id,{key} HAVING count(*)>1"
    ))?;
    let groups = groups
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    for (item, remote) in groups {
        let mut stmt = tx.prepare(&format!(
            "SELECT id,coalesce(id != ('gh-' || github_id),1) FROM {table}
             WHERE worktree_id=?1 AND {key}=?2 ORDER BY 2 DESC,rowid"
        ))?;
        let ids = stmt
            .query_map([&item, &remote], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<bool>>(1)?.unwrap_or(true),
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if ids.iter().filter(|(_, local)| *local).count() > 1 {
            return Err(CacheError::Corrupt(format!("item {item} contains multiple locally authored {table} for remote {remote}; resolve the conflicting rows in a copy of the pre-upgrade cache")));
        }
        let primary = &ids[0].0;
        for (alias, _) in &ids[1..] {
            if table == "comment_threads" {
                merge_v43_thread(tx, &item, alias, primary)?;
            } else {
                merge_v43_message(tx, &item, alias, primary)?;
            }
        }
    }
    Ok(())
}

/// Check both rows belong to this item before moving references. A v43 row
/// can know only a numeric REST ID while its mirror already knows the node.
fn merged_handles(
    conn: &Connection,
    table: &str,
    item: &str,
    from: &str,
    to: &str,
) -> Result<(Option<String>, Option<String>), CacheError> {
    let mut get = conn.prepare(&format!(
        "SELECT github_id,remote_id FROM {table} WHERE worktree_id=?1 AND id=?2"
    ))?;
    let get_row = |row: &rusqlite::Row<'_>| {
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<String>>(1)?,
        ))
    };
    let (native, first) = get.query_row([item, to], get_row)?;
    let (other_native, second) = get.query_row([item, from], get_row)?;
    if native
        .as_ref()
        .zip(other_native.as_ref())
        .is_some_and(|(a, b)| a != b)
        || first.as_ref().zip(second.as_ref()).is_some_and(|(a, b)| {
            a != b && !a.starts_with("gh:rest:") && !b.starts_with("gh:rest:")
        })
    {
        return Err(CacheError::Corrupt(format!(
            "conflicting remote identities for {table} rows {to} and {from} on item {item}"
        )));
    }
    let remote = match (&first, &second) {
        (Some(a), Some(_)) if a.starts_with("gh:rest:") => second,
        _ => first.or(second),
    };
    Ok((native.or(other_native), remote))
}

fn merge_v43_message(
    conn: &Connection,
    item: &str,
    from: &str,
    to: &str,
) -> Result<(), CacheError> {
    let (native, remote) = merged_handles(conn, "comment_messages", item, from, to)?;
    let conflicting_runs: bool = conn.query_row(
        "SELECT a.run_id IS NOT NULL AND b.run_id IS NOT NULL AND a.run_id != b.run_id
        FROM comment_messages a JOIN comment_messages b ON b.id=?2 WHERE a.id=?1",
        [from, to],
        |r| r.get(0),
    )?;
    if conflicting_runs {
        return Err(CacheError::Corrupt(format!(
            "comment rows {from} and {to} have different runs on item {item}"
        )));
    }
    conn.execute(
        "UPDATE comment_messages AS dest SET
        run_id=coalesce(dest.run_id,alias.run_id),node_id=coalesce(dest.node_id,alias.node_id),
        html_url=coalesce(dest.html_url,alias.html_url),diff_hunk=coalesce(dest.diff_hunk,alias.diff_hunk),
        reactions_json=coalesce(dest.reactions_json,alias.reactions_json)
        FROM comment_messages alias WHERE dest.id=?2 AND alias.id=?1",
        [from, to],
    )?;
    conn.execute(
        "UPDATE review_observations SET message_id=?2 WHERE message_id=?1",
        [from, to],
    )?;
    conn.execute(
        "UPDATE runs SET owner_request_id=?2 WHERE owner_item_id=?3 AND owner_request_id=?1",
        [from, to, item],
    )?;
    conn.execute(
        "DELETE FROM comment_messages WHERE id=?1 AND worktree_id=?2",
        [from, item],
    )?;
    conn.execute(
        "UPDATE comment_messages SET github_id=?1,remote_id=?2 WHERE id=?3 AND worktree_id=?4",
        params![native, remote, to, item],
    )?;
    Ok(())
}

fn merge_v43_thread(conn: &Connection, item: &str, from: &str, to: &str) -> Result<(), CacheError> {
    let (native, remote) = merged_handles(conn, "comment_threads", item, from, to)?;
    conn.execute(
        "UPDATE comment_threads AS dest SET node_id=alias.node_id,
        outdated=alias.outdated,resolved=alias.resolved,can_resolve=alias.can_resolve
        FROM comment_threads alias WHERE alias.id=?1 AND dest.id=?2 AND alias.node_id IS NOT NULL",
        [from, to],
    )?;
    conn.execute(
        "UPDATE review_findings SET thread_id=?2 WHERE thread_id=?1",
        [from, to],
    )?;
    conn.execute(
        "UPDATE runs SET owner_thread_id=?2 WHERE owner_item_id=?3 AND owner_thread_id=?1",
        [from, to, item],
    )?;
    conn.execute(
        "UPDATE comment_messages SET thread_id=?2 WHERE worktree_id=?3 AND thread_id=?1",
        [from, to, item],
    )?;
    conn.execute(
        "DELETE FROM comment_threads WHERE id=?1 AND worktree_id=?2",
        [from, item],
    )?;
    conn.execute(
        "UPDATE comment_threads SET github_id=?1,remote_id=?2 WHERE id=?3 AND worktree_id=?4",
        params![native, remote, to, item],
    )?;
    Ok(())
}

fn merge_remote_identity(
    conn: &Connection,
    table: &str,
    item: &str,
    from: &str,
    to: &str,
) -> Result<Option<String>, CacheError> {
    let sql = format!("SELECT remote_id FROM {table} WHERE worktree_id=?1 AND id=?2");
    let first: Option<String> = conn.query_row(&sql, [item, to], |r| r.get(0))?;
    let second: Option<String> = conn.query_row(&sql, [item, from], |r| r.get(0))?;
    if first
        .as_ref()
        .zip(second.as_ref())
        .is_some_and(|(a, b)| a != b)
    {
        return Err(CacheError::Corrupt(format!(
            "conflicting remote identities for {table} rows {to} and {from} on item {item}"
        )));
    }
    Ok(first.or(second))
}

pub(super) fn merge_message(
    conn: &Connection,
    item: &str,
    from: &str,
    to: &str,
) -> Result<(), CacheError> {
    let remote = merge_remote_identity(conn, "comment_messages", item, from, to)?;
    let conflicting_runs: bool = conn.query_row(
        "SELECT a.run_id IS NOT NULL AND b.run_id IS NOT NULL AND a.run_id != b.run_id
        FROM comment_messages a JOIN comment_messages b ON b.id=?2 WHERE a.id=?1",
        [from, to],
        |r| r.get(0),
    )?;
    if conflicting_runs {
        return Err(CacheError::Corrupt(format!(
            "comment rows {from} and {to} have different runs on item {item}"
        )));
    }
    conn.execute(
        "UPDATE comment_messages AS dest SET
        run_id=coalesce(dest.run_id,alias.run_id),
        handle=coalesce(dest.handle,alias.handle),
        legacy_alias=NULL,
        html_url=coalesce(dest.html_url,alias.html_url),
        diff_hunk=coalesce(dest.diff_hunk,alias.diff_hunk),
        reactions_json=coalesce(dest.reactions_json,alias.reactions_json)
        FROM comment_messages alias WHERE dest.id=?2 AND alias.id=?1",
        [from, to],
    )?;
    conn.execute(
        "UPDATE review_observations SET message_id=?2 WHERE message_id=?1",
        [from, to],
    )?;
    conn.execute(
        "UPDATE runs SET owner_request_id=?2 WHERE owner_item_id=?3 AND owner_request_id=?1",
        [from, to, item],
    )?;
    conn.execute(
        "DELETE FROM comment_messages WHERE id=?1 AND worktree_id=?2",
        [from, item],
    )?;
    conn.execute(
        "UPDATE comment_messages SET remote_id=?1 WHERE id=?2 AND worktree_id=?3",
        params![remote, to, item],
    )?;
    Ok(())
}

pub(super) fn merge_thread(
    conn: &Connection,
    item: &str,
    from: &str,
    to: &str,
) -> Result<(), CacheError> {
    let remote = merge_remote_identity(conn, "comment_threads", item, from, to)?;
    let root: Option<String> = conn.query_row(
        "SELECT COALESCE(
                (SELECT root_comment_id FROM comment_threads WHERE worktree_id=?1 AND id=?2),
                (SELECT root_comment_id FROM comment_threads WHERE worktree_id=?1 AND id=?3)
            )",
        [item, to, from],
        |r| r.get(0),
    )?;
    conn.execute(
        "UPDATE comment_threads AS dest SET
            reply_handle=coalesce(dest.reply_handle,alias.reply_handle),
            resolve_handle=CASE WHEN alias.has_remote_state != 0 THEN alias.resolve_handle ELSE dest.resolve_handle END,
            has_remote_state=max(dest.has_remote_state,alias.has_remote_state),
            legacy_alias=NULL,
            outdated=CASE WHEN alias.has_remote_state != 0 THEN alias.outdated ELSE dest.outdated END,
            resolved=CASE WHEN alias.has_remote_state != 0 THEN alias.resolved ELSE dest.resolved END,
            can_resolve=CASE WHEN alias.has_remote_state != 0 THEN alias.can_resolve ELSE dest.can_resolve END
        FROM comment_threads alias WHERE alias.id=?1 AND dest.id=?2",
        [from, to],
    )?;
    conn.execute(
        "UPDATE review_findings SET thread_id=?2 WHERE thread_id=?1",
        [from, to],
    )?;
    conn.execute(
        "UPDATE runs SET owner_thread_id=?2 WHERE owner_item_id=?3 AND owner_thread_id=?1",
        [from, to, item],
    )?;
    conn.execute(
        "UPDATE comment_messages SET thread_id=?2 WHERE worktree_id=?3 AND thread_id=?1",
        [from, to, item],
    )?;
    conn.execute(
        "DELETE FROM comment_threads WHERE id=?1 AND worktree_id=?2",
        [from, item],
    )?;
    conn.execute(
        "UPDATE comment_threads SET remote_id=?1, root_comment_id=?2 WHERE id=?3 AND worktree_id=?4",
        params![remote, root.as_ref().or(remote.as_ref()), to, item],
    )?;
    Ok(())
}
