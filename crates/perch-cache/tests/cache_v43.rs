//! V42 stored both bare GitHub names and qualified keys, sometimes for the same item.

use std::path::Path;

use perch_cache::{Cache, CacheOpen, SCHEMA_VERSION};
use perch_core::ItemKind;
use rusqlite::{params, Connection};

const TIME: &str = "2026-10-01T00:00:00Z";

fn v42(db: &Path) -> Connection {
    drop(Cache::open(db, None).unwrap());
    let conn = Connection::open(db).unwrap();
    conn.execute_batch(
        "UPDATE meta SET value='42' WHERE key='schema_version';
         DROP INDEX items_subject;
         CREATE UNIQUE INDEX items_subject ON items(subject_repo, subject_kind, subject_number)
             WHERE subject_kind IS NOT NULL;
         DROP INDEX items_branch;
         CREATE UNIQUE INDEX items_branch ON items(repo_full_name, branch) WHERE branch IS NOT NULL;",
    ).unwrap();
    conn
}

fn item(
    conn: &Connection,
    id: &str,
    repo: &str,
    branch: Option<(&str, &str)>,
    subject: Option<&str>,
) {
    let snapshot = subject.map(|name| {
        serde_json::json!({
            "kind": "issue", "number": 17, "repo_full_name": name,
            "title": "Sort widgets", "state":"open", "updated_at": TIME,
        })
        .to_string()
    });
    conn.execute(
        "INSERT INTO items (id, repo_full_name, subject_kind, subject_number, subject_json, subject_repo,
                            branch, checkout_path, created_at, last_opened_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
        params![id, repo, subject.map(|_| "issue"), subject.map(|_| 17), snapshot, subject,
                branch.map(|b| b.0), branch.map(|b| b.1), TIME],
    ).unwrap();
}

#[test]
fn v43_unifies_aliases_and_preserves_local_content_foreign_keys_and_host_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("perch.db");
    let conn = v42(&db);
    item(&conn, "archived-subject", "Org/App", None, Some("Org/App"));
    item(
        &conn,
        "branch",
        "github.com/ORG/App",
        Some(("Main", "/old/Mixed/Case")),
        Some("github.com/Org/App"),
    );
    item(
        &conn,
        "other-branch",
        "Org/APP",
        Some(("main", "/old/main")),
        None,
    );
    item(
        &conn,
        "fork-branch",
        "git.corp/sub/deep/project",
        Some(("topic", "/gitlab/topic")),
        Some("git.corp/upstream/project"),
    );
    item(
        &conn,
        "enterprise",
        "GHE.Corp/Org/App",
        Some(("Main", "/ghe/branch")),
        Some("GHE.Corp/Org/App"),
    );
    conn.execute_batch(
        "UPDATE items SET name='my notes', pinned_at='2026-09-01T00:00:00Z' WHERE id='archived-subject';
         UPDATE items SET from_item_id='archived-subject' WHERE id='other-branch';
         INSERT INTO comment_threads(id,worktree_id,origin,created_at) VALUES ('thread','archived-subject','local','2026-01-01T00:00:00Z');
         INSERT INTO comment_messages(id,thread_id,origin,author_kind,body,created_at)
             VALUES ('msg','thread','local','user','a local draft','2026-01-01T00:00:00Z');
         INSERT INTO review_snapshots(id,item_id,repository,requested_base_ref,base_tip_sha,merge_base_sha,
             head_sha,retention_key,created_at) VALUES ('snap','archived-subject','Org/App','main','a','b','c','k','2026-01-01T00:00:00Z');
         INSERT INTO review_groups(id,item_id,snapshot_id,number,status,created_at)
             VALUES ('review','archived-subject','snap',1,'completed','2026-01-01T00:00:00Z');
         INSERT INTO work_grants VALUES ('first','Org/App','commit','original label','2026-01-01T00:00:00Z'),
             ('second','github.com/ORG/App','commit','later label','2026-02-01T00:00:00Z'),
             ('enterprise','ghe.corp/Org/App','commit','Enterprise label','2026-02-01T00:00:00Z');
         INSERT INTO repo_lsp_trust VALUES ('Org/App','rust-analyzer'),('github.com/Org/App','rust-analyzer'),
             ('github.com/ORG/APP','jdtls'),('GHE.Corp/Org/App','jdtls');"
    ).unwrap();
    drop(conn);
    let (cache, outcome) = Cache::open_with_outcome(&db, None).unwrap();
    assert_eq!(
        outcome,
        CacheOpen::Migrated {
            from: 42,
            to: SCHEMA_VERSION
        }
    );
    let primary = cache
        .find_item_by_subject(&"Org/App".parse().unwrap(), ItemKind::Issue, 17)
        .unwrap()
        .unwrap();
    assert_eq!(primary.id, "branch");
    assert_eq!(primary.repo.as_str(), "github.com/org/app");
    assert_eq!(primary.name.as_deref(), Some("my notes"));
    assert!(primary.pinned_at.is_some());
    assert_eq!(primary.checkout.unwrap().path, Path::new("/old/Mixed/Case"));
    let lower_branch = cache
        .find_item_by_branch(&"github.COM/ORG/app".parse().unwrap(), "main")
        .unwrap()
        .unwrap();
    assert_eq!(lower_branch.id, "other-branch");
    assert_eq!(lower_branch.from_item_id.as_deref(), Some("branch"));
    assert_eq!(
        cache
            .find_item_by_branch(&"Org/APP".parse().unwrap(), "Main")
            .unwrap()
            .unwrap()
            .id,
        "branch"
    );
    assert_eq!(
        cache
            .find_item_by_subject(&"ghe.corp/org/App".parse().unwrap(), ItemKind::Issue, 17)
            .unwrap()
            .unwrap()
            .id,
        "enterprise"
    );
    assert_eq!(
        cache
            .find_item_by_subject(
                &"git.corp/upstream/project".parse().unwrap(),
                ItemKind::Issue,
                17
            )
            .unwrap()
            .unwrap()
            .repo
            .as_str(),
        "git.corp/sub/deep/project"
    );
    let grants = cache.grants_for(&"Org/App".parse().unwrap()).unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].repo, "github.com/org/app");
    assert_eq!(grants[0].id, "first");
    assert_eq!(
        cache
            .grants_for(&"ghe.corp/ORG/APP".parse().unwrap())
            .unwrap()[0]
            .id,
        "enterprise"
    );
    assert!(cache
        .repo_server_trusted(&"Github.Com/Org/App".parse().unwrap(), "rust-analyzer")
        .unwrap());
    assert!(!cache
        .repo_server_trusted(&"ghe.corp/org/app".parse().unwrap(), "rust-analyzer")
        .unwrap());
    let trusts = cache.repo_server_trust().unwrap();
    assert_eq!(trusts.len(), 3);
    assert!(trusts.contains(&("github.com/org/app".parse().unwrap(), "jdtls".into())));
    assert_eq!(
        cache
            .delete_grants(&"GITHUB.COM/ORG/App".parse().unwrap())
            .unwrap(),
        1
    );
    cache
        .set_repo_server_trust(&"Org/App".parse().unwrap(), "jdtls", false)
        .unwrap();
    assert!(!cache
        .repo_server_trusted(&"github.com/org/app".parse().unwrap(), "jdtls")
        .unwrap());
    let conn = Connection::open(&db).unwrap();
    let count: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(count, 0);
    let (note, review): (String,String) = conn.query_row(
        "SELECT m.body,g.item_id FROM comment_threads t JOIN comment_messages m ON m.thread_id=t.id
         JOIN review_groups g ON g.item_id=t.worktree_id WHERE t.worktree_id='branch'", [], |r| Ok((r.get(0)?,r.get(1)?)),
    ).unwrap();
    assert_eq!(
        (note.as_str(), review.as_str()),
        ("a local draft", "branch")
    );
    assert!(conn.execute(
        "INSERT INTO items(id,repo_full_name,branch,created_at,last_opened_at) VALUES ('dup','GITHUB.COM/Org/App','Main',?1,?1)", [TIME]
    ).is_err());
    assert!(conn.execute(
        "INSERT INTO items(id,repo_full_name,subject_repo,subject_kind,subject_number,created_at,last_opened_at)
         VALUES ('dup','github.com/fork/app','GITHUB.COM/Org/App','issue',17,?1,?1)", [TIME]
    ).is_err());
    assert_eq!(
        Cache::peek_meta(&dir.path().join("perch.db.v42.bak"), "schema_version").as_deref(),
        Some("42")
    );
    assert_eq!(
        Cache::open_with_outcome(&db, None).unwrap().1,
        CacheOpen::Current
    );
}

#[test]
fn v43_keeps_two_different_branches_of_the_same_subject() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("perch.db");
    let conn = v42(&db);
    item(
        &conn,
        "a",
        "Org/App",
        Some(("one", "/one")),
        Some("org/app"),
    );
    item(
        &conn,
        "b",
        "github.com/org/app",
        Some(("two", "/two")),
        Some("github.com/org/app"),
    );
    drop(conn);
    let cache = Cache::open(&db, None).unwrap();
    assert_eq!(cache.load_items().unwrap().len(), 2);
    assert_eq!(
        cache
            .find_item_by_subject(&"org/app".parse().unwrap(), ItemKind::Issue, 17)
            .unwrap()
            .unwrap()
            .id,
        "a"
    );
    let b = cache
        .find_item_by_branch(&"Org/App".parse().unwrap(), "two")
        .unwrap()
        .unwrap();
    assert!(b.subject.is_none());
    assert_eq!(b.checkout.unwrap().path, Path::new("/two"));
}

#[test]
fn conflicting_local_checkouts_leave_v42_and_both_paths_in_backup() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("perch.db");
    let conn = v42(&db);
    item(&conn, "one", "Org/App", Some(("topic", "/first")), None);
    item(
        &conn,
        "two",
        "github.com/org/app",
        Some(("topic", "/second")),
        None,
    );
    drop(conn);
    let error = Cache::open(&db, None).err().unwrap().to_string();
    assert!(
        error.contains("one") && error.contains("two") && error.contains("checkout"),
        "{error}"
    );
    for path in [db, dir.path().join("perch.db.v42.bak")] {
        let conn = Connection::open(path).unwrap();
        let unchanged: bool = conn.query_row(
            "SELECT (SELECT value='42' FROM meta WHERE key='schema_version') AND
             EXISTS(SELECT 1 FROM items WHERE repo_full_name='Org/App' AND checkout_path='/first') AND
             EXISTS(SELECT 1 FROM items WHERE repo_full_name='github.com/org/app' AND checkout_path='/second')", [], |r| r.get(0),
        ).unwrap();
        assert!(unchanged);
    }
}

#[test]
fn v43_merges_aliases_of_one_physical_checkout_and_recovers_an_unindexed_legacy_subject() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("perch.db");
    let conn = v42(&db);
    item(
        &conn,
        "old",
        "Owner/App",
        Some(("topic", "/checkout")),
        Some("upstream/App"),
    );
    item(
        &conn,
        "new",
        "github.com/Owner/App",
        Some(("topic", "/checkout")),
        None,
    );
    item(
        &conn,
        "snapshot",
        "upstream/App",
        None,
        Some("github.com/UPSTREAM/App"),
    );
    conn.execute_batch(
        "UPDATE items SET name='saved name', subject_repo=NULL, last_seen_head='seen-sha' WHERE id='old';
         INSERT INTO discussions VALUES ('old','2026-01-01','old discussion'),('new','2026-02-01','primary discussion');
         INSERT INTO checks VALUES ('old','a','2026-01-01','old checks'),('new','b','2026-02-01','primary checks');
         INSERT INTO description_rewrites VALUES ('old','k','m','l','old rewrite','2026-01-01'),('new','k','m','l','primary rewrite','2026-02-01');
         UPDATE items SET worktree_description='local body', from_item_id='old' WHERE id='new';
         UPDATE items SET last_opened_at='2026-11-01T00:00:00Z' WHERE id='new';",
    )
    .unwrap();
    drop(conn);
    let cache = Cache::open(&db, None).unwrap();
    let items = cache.load_items().unwrap();
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item.id, "new");
    assert_eq!(
        item.checkout.as_ref().unwrap().last_seen_head.as_deref(),
        Some("seen-sha")
    );
    let raw = Connection::open(&db).unwrap();
    for (table, column, value) in [
        ("discussions", "json", "primary discussion"),
        ("checks", "json", "primary checks"),
        ("description_rewrites", "rewritten", "primary rewrite"),
    ] {
        let stored: String = raw
            .query_row(
                &format!("SELECT {column} FROM {table} WHERE item_id='new'"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, value);
    }

    assert_eq!(item.from_item_id, None);
    assert_eq!(item.name.as_deref(), Some("saved name"));
    assert_eq!(item.worktree_description.as_deref(), Some("local body"));
    let subject = cache
        .find_item_by_subject(
            &"github.com/UPSTREAM/App".parse().unwrap(),
            ItemKind::Issue,
            17,
        )
        .unwrap()
        .unwrap();
    assert_eq!(subject.id, "new");
    assert_eq!(
        subject.subject.unwrap().repo().canonical(),
        "github.com/upstream/app"
    );
}

#[test]
fn v43_reports_both_active_reviews_before_merging_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("perch.db");
    let raw = v42(&db);
    for (id, repo) in [("one", "Owner/App"), ("two", "github.com/owner/app")] {
        item(&raw, id, repo, None, Some(repo));
        raw.execute(
            "INSERT INTO review_snapshots(id,item_id,repository,requested_base_ref,base_tip_sha,merge_base_sha,
             head_sha,retention_key,created_at) VALUES (?1,?1,?2,'main','a','b','c','k',?3)", params![id,repo,TIME],
        ).unwrap();
        raw.execute(
            "INSERT INTO review_groups(id,item_id,snapshot_id,number,status,created_at)
                     VALUES (?1,?1,?1,1,'reviewing',?2)",
            params![id, TIME],
        )
        .unwrap();
    }
    drop(raw);
    let error = Cache::open(&db, None).err().unwrap().to_string();
    assert!(
        error.contains("one") && error.contains("two") && error.contains("finish or stop"),
        "{error}"
    );
    assert_eq!(
        Cache::peek_meta(&db, "schema_version").as_deref(),
        Some("42")
    );
    let raw = Connection::open(&db).unwrap();
    assert_eq!(
        raw.query_row(
            "SELECT count(*) FROM review_groups WHERE status='reviewing'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
}

#[test]
fn v43_keeps_literal_local_names_separate_from_their_unsuffixed_neighbors() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("perch.db");
    let raw = v42(&db);
    for (id, repo) in [("suffix", "local/My Repo.git"), ("plain", "local/My Repo")] {
        item(&raw, id, repo, Some(("main", id)), None);
        raw.execute(
            "INSERT INTO work_grants VALUES (?1,?2,'commit',?1,?3)",
            params![id, repo, TIME],
        )
        .unwrap();
    }
    raw.execute(
        "INSERT INTO repo_lsp_trust VALUES ('local/My Repo.git','rust-analyzer')",
        [],
    )
    .unwrap();
    drop(raw);
    let cache = Cache::open(&db, None).unwrap();
    for (name, id) in [("LOCAL/my REPO.git", "suffix"), ("local/MY REPO", "plain")] {
        let key = name.parse().unwrap();
        assert_eq!(
            cache.find_item_by_branch(&key, "main").unwrap().unwrap().id,
            id
        );
        assert_eq!(cache.grants_for(&key).unwrap()[0].id, id);
        assert_eq!(
            cache.repo_server_trusted(&key, "rust-analyzer").unwrap(),
            id == "suffix"
        );
    }
}
