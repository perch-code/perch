//! Schema v41 → v42 migration checks for multi-forge cache support.

use perch_cache::{
    history_subject_id_for_kind, notifications_cursor_key, Cache, CacheOpen, SCHEMA_VERSION,
};
use perch_core::ItemKind;
use rusqlite::{params, Connection};

#[test]
fn fresh_schema_initializes_all_core_tables_and_records_version() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("cache.db");

    let cache = Cache::open(&db_path, None).unwrap();
    drop(cache);

    let conn = Connection::open(&db_path).unwrap();
    let version: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION.to_string());

    // Verify kind-separated history IDs never collide on GitLab/Bitbucket.
    assert_ne!(
        history_subject_id_for_kind("gitlab.example/org/sub/app", ItemKind::Issue, 12),
        history_subject_id_for_kind("gitlab.example/org/sub/app", ItemKind::PullRequest, 12)
    );
}

#[test]
fn v41_forge_columns_are_backfilled_without_losing_data_on_upgrade() {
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

            DROP INDEX IF EXISTS comment_threads_native;
            DROP INDEX IF EXISTS comment_messages_native;
            DROP INDEX IF EXISTS comment_threads_remote;
            DROP INDEX IF EXISTS comment_threads_root;
            DROP INDEX IF EXISTS comment_messages_remote;
            DROP INDEX IF EXISTS comment_threads_alias;
            DROP INDEX IF EXISTS comment_messages_alias;
            DROP TRIGGER comment_message_scope_default;
            DROP TRIGGER comment_message_scope_insert;
            DROP TRIGGER comment_message_scope_update;
            DROP TRIGGER comment_thread_scope_move;
            ALTER TABLE comment_threads DROP COLUMN root_comment_id;
            ALTER TABLE comment_threads DROP COLUMN reply_handle;
            ALTER TABLE comment_threads DROP COLUMN resolve_handle;
            ALTER TABLE comment_threads DROP COLUMN has_remote_state;
            ALTER TABLE comment_threads DROP COLUMN legacy_alias;
            ALTER TABLE comment_messages DROP COLUMN handle;
            ALTER TABLE comment_messages DROP COLUMN legacy_alias;
            ALTER TABLE comment_messages DROP COLUMN worktree_id;
            ALTER TABLE comment_threads DROP COLUMN remote_id;
            ALTER TABLE comment_messages DROP COLUMN remote_id;
            ALTER TABLE comment_threads ADD COLUMN github_id TEXT;
            ALTER TABLE comment_threads ADD COLUMN node_id TEXT;
            ALTER TABLE comment_messages ADD COLUMN github_id TEXT;
            ALTER TABLE comment_messages ADD COLUMN node_id TEXT;

            INSERT INTO comment_threads (id, worktree_id, origin, github_id, created_at)
            VALUES ('ct-1', 'item-1', 'github', '1001', '2026-01-01T00:00:00Z');
            INSERT INTO comment_messages (id, thread_id, origin, github_id, author_kind, body, created_at)
            VALUES ('cm-1', 'ct-1', 'github', '2002', 'github', 'hi', '2026-01-01T00:00:00Z');
            ",
        )
        .unwrap();
    }

    let (cache, outcome) = Cache::open_with_outcome(&db_path, None).unwrap();
    assert_eq!(
        outcome,
        CacheOpen::Migrated {
            from: 41,
            to: SCHEMA_VERSION
        }
    );
    drop(cache);

    let conn = Connection::open(&db_path).unwrap();
    let fresh = dir.path().join("fresh.db");
    drop(Cache::open(&fresh, None).unwrap());
    conn.execute("ATTACH DATABASE ?1 AS fresh", [fresh.to_str().unwrap()])
        .unwrap();
    for table in [
        "threads",
        "notification_dismissals",
        "comment_threads",
        "comment_messages",
    ] {
        let columns = |schema: &str| {
            let mut statement = conn
                .prepare(
                    "SELECT name, type, [notnull], dflt_value, pk
                 FROM pragma_table_info(?1, ?2) ORDER BY name",
                )
                .unwrap();
            statement
                .query_map([table, schema], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        assert_eq!(columns("fresh"), columns("main"), "{table}");
    }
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
    assert_eq!(thread_remote_id.as_deref(), Some("gh:rc:1001"));

    let msg_remote_id: Option<String> = conn
        .query_row(
            "SELECT remote_id FROM comment_messages WHERE id = 'cm-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(msg_remote_id.as_deref(), Some("gh:rc:2002"));

    let cursor: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![notifications_cursor_key("github")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cursor, "\"etag-v41\"");

    let cache = Cache::open_read_only(&db_path).unwrap();
    assert_eq!(
        cache.notifications_last_modified().unwrap().as_deref(),
        Some("\"etag-v41\"")
    );
}
