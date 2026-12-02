//! Schema v41 → v42 migration checks for multi-forge cache support.

use perch_core::cache::{
    history_subject_id_for_kind, notifications_cursor_key, Cache, CacheOpen,
    NOTIFICATIONS_LAST_MODIFIED_KEY, SCHEMA_VERSION,
};
use perch_core::ItemKind;
use rusqlite::{params, Connection};

#[test]
fn schema_v42_initializes_all_core_tables_and_records_version() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("cache.db");

    let cache = Cache::open(&db_path, None).unwrap();
    assert_eq!(SCHEMA_VERSION, 42);
    drop(cache);

    let conn = Connection::open(&db_path).unwrap();
    let version: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(version, "42");

    // Verify kind-separated history IDs never collide on GitLab/Bitbucket.
    assert_ne!(
        history_subject_id_for_kind("gitlab.example/org/sub/app", ItemKind::Issue, 12),
        history_subject_id_for_kind("gitlab.example/org/sub/app", ItemKind::PullRequest, 12)
    );
}

#[test]
fn schema_v41_migrates_in_place_to_v42_preserving_data_and_backfilling_forge_columns() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("v41.db");

    // Start from a fresh DB, then downgrade its tables to the exact v41 shape
    // and seed representative v41 rows.
    let cache = Cache::open(&db_path, None).unwrap();
    drop(cache);

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "
            UPDATE meta SET value = '41' WHERE key = 'schema_version';
            INSERT INTO meta (key, value) VALUES ('notifications_last_modified', '\"etag-v41\"');

            DROP TABLE threads;
            CREATE TABLE threads (
                position    INTEGER NOT NULL UNIQUE,
                id          TEXT PRIMARY KEY,
                updated_at  TEXT NOT NULL,
                json        TEXT NOT NULL
            );
            INSERT INTO threads (position, id, updated_at, json)
            VALUES (0, 't-1', '2026-01-01T00:00:00Z', '{}');

            DROP TABLE notification_dismissals;
            CREATE TABLE notification_dismissals (
                thread_id     TEXT PRIMARY KEY,
                updated_at    TEXT NOT NULL,
                json          TEXT,
                snoozed_until TEXT
            );
            INSERT INTO notification_dismissals (thread_id, updated_at)
            VALUES ('t-old', '2026-01-01T00:00:00Z');

            ALTER TABLE comment_threads DROP COLUMN remote_id;
            ALTER TABLE comment_messages DROP COLUMN remote_id;

            INSERT INTO comment_threads (id, worktree_id, origin, github_id, created_at)
            VALUES ('ct-1', 'item-1', 'github', '1001', '2026-01-01T00:00:00Z');
            INSERT INTO comment_messages (id, thread_id, origin, github_id, author_kind, body, created_at)
            VALUES ('cm-1', 'ct-1', 'github', '2002', 'github', 'hi', '2026-01-01T00:00:00Z');
            ",
        )
        .unwrap();
    }

    let (cache, outcome) = Cache::open_with_outcome(&db_path, None).unwrap();
    assert_eq!(outcome, CacheOpen::Migrated { from: 41, to: 42 });
    drop(cache);

    let conn = Connection::open(&db_path).unwrap();
    let forge_id: String = conn
        .query_row("SELECT forge_id FROM threads WHERE id = 't-1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(forge_id, "github");

    let dismissed_forge: String = conn
        .query_row(
            "SELECT forge_id FROM notification_dismissals WHERE thread_id = 't-old'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dismissed_forge, "github");

    let thread_remote_id: Option<String> = conn
        .query_row(
            "SELECT remote_id FROM comment_threads WHERE id = 'ct-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(thread_remote_id.as_deref(), Some("1001"));

    let msg_remote_id: Option<String> = conn
        .query_row(
            "SELECT remote_id FROM comment_messages WHERE id = 'cm-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(msg_remote_id.as_deref(), Some("2002"));

    let cursor: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![notifications_cursor_key("github")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cursor, "\"etag-v41\"");

    // Legacy key stays readable for backward compatibility.
    let legacy: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![NOTIFICATIONS_LAST_MODIFIED_KEY],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(legacy, "\"etag-v41\"");
}
