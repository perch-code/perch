//! Qualify legacy repository names without changing physical worktree paths or archive IDs.

use perch_core::RepoKey;
use rusqlite::{params, Transaction};

use super::{Cache, CacheError, GRANT_SCHEMA, ITEM_IDENTITY_INDEXES};

fn canonical_repo(raw: &str) -> Result<String, CacheError> {
    raw.parse::<RepoKey>()
        .map(|key| key.canonical())
        .map_err(|error| CacheError::Corrupt(format!("invalid repository key {raw:?}: {error}")))
}

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<(), CacheError> {
    // Decode each distinct spelling once, even in a large cache. BINARY matters:
    // repo_lsp_trust's source column has a case-insensitive primary key.
    tx.execute_batch(
        "DROP INDEX IF EXISTS items_subject;
         DROP INDEX IF EXISTS items_branch;
         CREATE TEMP TABLE repo_names_v43 (
             spelling TEXT PRIMARY KEY, canonical TEXT NOT NULL
         ) WITHOUT ROWID;
         UPDATE items SET subject_repo = coalesce(
             json_extract(subject_json, '$.repo'), json_extract(subject_json, '$.repo_full_name'))
         WHERE subject_kind IS NOT NULL AND subject_repo IS NULL AND json_valid(subject_json)
             AND coalesce(json_type(subject_json, '$.repo'),
                          json_type(subject_json, '$.repo_full_name')) = 'text';",
    )?;
    {
        let mut names = tx.prepare(
            "SELECT repo_full_name COLLATE BINARY FROM items UNION
             SELECT subject_repo FROM items WHERE subject_repo IS NOT NULL UNION
             SELECT repo FROM work_grants UNION SELECT repo FROM repo_lsp_trust",
        )?;
        let mut insert = tx.prepare("INSERT INTO repo_names_v43 VALUES (?1, ?2)")?;
        for raw in names.query_map([], |r| r.get::<_, String>(0))? {
            let raw = raw?;
            insert.execute(params![raw, canonical_repo(&raw)?])?;
        }
    }
    tx.execute_batch(
        "DROP INDEX IF EXISTS work_grants_key;
         UPDATE items SET
             repo_full_name = (SELECT canonical FROM repo_names_v43 WHERE spelling = items.repo_full_name),
             subject_repo = (SELECT canonical FROM repo_names_v43 WHERE spelling = items.subject_repo);
         UPDATE work_grants SET repo = (SELECT canonical FROM repo_names_v43 WHERE spelling = work_grants.repo);
         DELETE FROM work_grants WHERE id IN (
             SELECT id FROM (SELECT id, row_number() OVER (
                 PARTITION BY repo, key ORDER BY created_at, id) AS n FROM work_grants) WHERE n > 1
         );
         CREATE TEMP TABLE lsp_trust_v43 AS
             SELECT DISTINCT names.canonical AS repo, trust.server FROM repo_lsp_trust trust
             JOIN repo_names_v43 names ON names.spelling = trust.repo;
         DELETE FROM repo_lsp_trust;
         INSERT INTO repo_lsp_trust SELECT repo, server FROM lsp_trust_v43;
         DROP TABLE lsp_trust_v43;
         DROP TABLE repo_names_v43;",
    )?;
    tx.execute_batch(GRANT_SCHEMA)?;

    // Unify aliases of one checkout first, as a branch row can also have a subject.
    for (other, primary) in duplicates(tx, "repo_full_name, branch", "branch IS NOT NULL")? {
        let conflict = tx.query_row(
            "SELECT a.checkout_path IS NOT b.checkout_path OR a.source_path IS NOT b.source_path
                 OR (a.subject_kind IS NOT NULL AND b.subject_kind IS NOT NULL
                     AND (a.subject_repo, a.subject_kind, a.subject_number)
                         IS NOT (b.subject_repo, b.subject_kind, b.subject_number))
             FROM items a, items b WHERE a.id=?1 AND b.id=?2",
            params![other, primary],
            |r| r.get::<_, bool>(0),
        )?;
        if conflict {
            return Err(incompatible(
                &other,
                &primary,
                "checkout paths, source roots or subjects",
            ));
        }
        merge_alias(tx, &other, &primary)?;
    }
    for (other, primary) in duplicates(
        tx,
        "subject_repo, subject_kind, subject_number",
        "subject_repo IS NOT NULL AND subject_kind IS NOT NULL AND subject_number IS NOT NULL",
    )? {
        let has_branch: bool = tx.query_row(
            "SELECT branch IS NOT NULL FROM items WHERE id=?1",
            [&other],
            |r| r.get(0),
        )?;
        if has_branch {
            // Two real, distinct branches of the same PR. Keep both worktrees,
            // their notes and their children under their original IDs.
            tx.execute(
                "UPDATE items SET subject_repo=NULL, subject_kind=NULL, subject_number=NULL, subject_json=NULL
                 WHERE id=?1", [&other],
            )?;
        } else {
            merge_alias(tx, &other, &primary)?;
        }
    }
    tx.execute_batch(ITEM_IDENTITY_INDEXES)?;
    Ok(())
}

fn duplicates(
    tx: &Transaction<'_>,
    partition: &str,
    filter: &str,
) -> Result<Vec<(String, String)>, CacheError> {
    // Preserve a worktree's public ID ahead of the ID of a cached subject.
    let mut stmt = tx.prepare(&format!(
        "SELECT id, primary_id FROM (
            SELECT id, first_value(id) OVER (PARTITION BY {partition}
                ORDER BY (branch IS NOT NULL) DESC, on_disk DESC, julianday(last_opened_at) DESC, id) AS primary_id
            FROM items WHERE {filter}
         ) WHERE id != primary_id ORDER BY primary_id, id"
    ))?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn incompatible(from: &str, to: &str, reason: &str) -> CacheError {
    CacheError::Corrupt(format!(
        "items {from:?} and {to:?} identify the same repository branch or subject but have conflicting {reason}; reconcile them in the previous version and reopen the cache"
    ))
}

fn merge_alias(tx: &Transaction<'_>, from: &str, to: &str) -> Result<(), CacheError> {
    // These fields can hold the reader's own words or provenance. An arbitrary
    // winner would discard information. Leave the v42 database intact in this case.
    let conflict = tx.query_row(
        "SELECT (a.name IS NOT NULL AND b.name IS NOT NULL AND a.name != b.name)
              OR (a.worktree_title IS NOT NULL AND b.worktree_title IS NOT NULL AND a.worktree_title != b.worktree_title)
              OR (a.worktree_description IS NOT NULL AND b.worktree_description IS NOT NULL AND a.worktree_description != b.worktree_description)
              OR (a.from_item_id IS NOT NULL AND b.from_item_id IS NOT NULL
                  AND a.from_item_id NOT IN (?1, ?2) AND b.from_item_id NOT IN (?1, ?2) AND a.from_item_id != b.from_item_id)
         FROM items a, items b WHERE a.id=?1 AND b.id=?2",
        params![from, to], |r| r.get::<_, bool>(0)
    )?;
    if conflict {
        return Err(incompatible(
            from,
            to,
            "local names, descriptions or parent items",
        ));
    }
    let active_reviews: i64 = tx.query_row(
        "SELECT count(*) FROM review_groups WHERE item_id IN (?1, ?2)
         AND status IN ('preparing','reviewing','stopping','reconciling')",
        params![from, to],
        |r| r.get(0),
    )?;
    if active_reviews > 1 {
        return Err(CacheError::ReviewConflict(format!(
            "items {from:?} and {to:?} each have an active review; finish or stop one review in the previous version and reopen the cache"
        )));
    }
    // Replacing an ancestor with its grandchild would make the surviving
    // intervening items each other's ancestors. Direct links between aliases
    // can be folded into their shared parent below.
    let cycle = tx.query_row(
        "WITH RECURSIVE ancestors(start,id) AS (
             SELECT a.id, p.from_item_id FROM items a JOIN items p ON p.id=a.from_item_id
             WHERE a.id IN (?1,?2) AND p.from_item_id IS NOT NULL
             UNION SELECT ancestors.start, p.from_item_id FROM ancestors JOIN items p ON p.id=ancestors.id
             WHERE p.from_item_id IS NOT NULL
         ) SELECT EXISTS(SELECT 1 FROM ancestors WHERE (start=?1 AND id=?2) OR (start=?2 AND id=?1))",
        params![from, to], |r| r.get::<_, bool>(0),
    )?;
    if cycle {
        return Err(incompatible(from, to, "parent ancestry"));
    }
    tx.execute(
        "UPDATE items AS b SET
            name = coalesce(b.name, a.name),
            last_seen_head = coalesce(b.last_seen_head, a.last_seen_head),
            worktree_title = coalesce(b.worktree_title, a.worktree_title),
            worktree_description = coalesce(b.worktree_description, a.worktree_description),
            subject_repo = coalesce(b.subject_repo, a.subject_repo),
            subject_kind = coalesce(b.subject_kind, a.subject_kind),
            subject_number = coalesce(b.subject_number, a.subject_number),
            subject_json = coalesce(b.subject_json, a.subject_json),
            owned = min(b.owned, a.owned), pinned_at = coalesce(b.pinned_at, a.pinned_at),
            archived_at = CASE WHEN a.archived_at IS NULL THEN NULL ELSE b.archived_at END,
            created_at = CASE WHEN julianday(a.created_at) < julianday(b.created_at) THEN a.created_at ELSE b.created_at END,
            last_opened_at = CASE WHEN julianday(a.last_opened_at) > julianday(b.last_opened_at) THEN a.last_opened_at ELSE b.last_opened_at END,
            from_item_id = coalesce(
                CASE WHEN b.from_item_id NOT IN (?1,?2) THEN b.from_item_id END,
                CASE WHEN a.from_item_id NOT IN (?1,?2) THEN a.from_item_id END)
         FROM items a WHERE a.id=?1 AND b.id=?2",
        params![from, to],
    )?;
    // The interactive takeover transfers the subject's snapshots to its branch.
    // During alias convergence the primary item instead keeps its own snapshots.
    for table in ["discussions", "checks", "description_rewrites"] {
        tx.execute(&format!(
            "DELETE FROM {table} WHERE item_id=?1 AND EXISTS(SELECT 1 FROM {table} WHERE item_id=?2)"
        ), params![from, to])?;
    }
    Cache::transfer_item_children(tx, from, to)?;
    tx.execute("DELETE FROM items WHERE id=?1", [from])?;
    Ok(())
}
