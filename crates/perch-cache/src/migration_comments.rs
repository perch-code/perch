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
             ON comment_messages(worktree_id,github_id) WHERE github_id IS NOT NULL;

         CREATE TRIGGER IF NOT EXISTS comment_message_scope_insert BEFORE INSERT ON comment_messages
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
         BEGIN UPDATE comment_messages SET worktree_id=NEW.worktree_id WHERE thread_id=NEW.id; END;"
    )?;
    Ok(())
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
                merge_thread(tx, &item, alias, primary)?;
            } else {
                merge_message(tx, &item, alias, primary)?;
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

pub(super) fn merge_message(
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
    conn.execute("UPDATE comment_messages AS dest SET
        run_id=coalesce(dest.run_id,alias.run_id),node_id=coalesce(dest.node_id,alias.node_id),
        html_url=coalesce(dest.html_url,alias.html_url),diff_hunk=coalesce(dest.diff_hunk,alias.diff_hunk),
        reactions_json=coalesce(dest.reactions_json,alias.reactions_json)
        FROM comment_messages alias WHERE dest.id=?2 AND alias.id=?1", [from,to])?;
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

pub(super) fn merge_thread(
    conn: &Connection,
    item: &str,
    from: &str,
    to: &str,
) -> Result<(), CacheError> {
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
