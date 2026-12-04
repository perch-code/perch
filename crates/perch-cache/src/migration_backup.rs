//! Standalone, atomically published SQLite snapshots for schema upgrades.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::{backup::Backup, backup::StepResult, Connection, OpenFlags};
use tempfile::NamedTempFile;

use super::CacheError;

fn backup_path(db: &Path, version: u32) -> PathBuf {
    let mut path = db.as_os_str().to_owned();
    path.push(format!(".v{version}.bak"));
    PathBuf::from(path)
}

fn directory(db: &Path) -> &Path {
    db.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn backup_sidecar(base: &Path) -> io::Result<Option<PathBuf>> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = base.as_os_str().to_owned();
        name.push(suffix);
        match fs::symlink_metadata(&name) {
            Ok(_) => return Ok(Some(PathBuf::from(name))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// The caller holds SQLite's write reservation for the source. Use a separate
/// read handle because SQLite forbids backing up from a write transaction.
pub(super) fn save(db: &Path, version: u32) -> Result<(), CacheError> {
    let target = backup_path(db, version);
    match fs::symlink_metadata(&target) {
        Ok(meta) if !meta.is_file() => {
            return Err(io::Error::other(format!(
                "migration backup {} is not a regular file",
                target.display()
            ))
            .into());
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    // Another process may have opened or modified an older backup. Replacing
    // only its main file could replay an unrelated journal into the new copy.
    if let Some(sidecar) = backup_sidecar(&target)? {
        return Err(io::Error::other(format!(
            "migration backup has a SQLite sidecar at {}",
            sidecar.display()
        ))
        .into());
    }
    let dir = directory(db);
    let temporary = NamedTempFile::new_in(dir)?;
    {
        let source = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut dest =
            Connection::open_with_flags(temporary.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let step = Backup::new(&source, &mut dest)?.step(-1)?;
        if !matches!(step, StepResult::Done) {
            return Err(io::Error::other("could not finish SQLite migration backup").into());
        }
        // Ensure the published file is self-contained even for a WAL source.
        dest.pragma_update(None, "journal_mode", "DELETE")?;
        dest.close().map_err(|(_, error)| error)?;
    }
    temporary.as_file().sync_all()?;
    temporary.persist(target).map_err(|e| e.error)?;
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

/// Keep the snapshot for this upgrade and the most recent prior snapshot
/// of the same database. Sibling files and symlinks belong to the user.
pub(super) fn prune(db: &Path, current: u32) -> io::Result<()> {
    let name = db
        .file_name()
        .ok_or_else(|| io::Error::other("missing database name"))?;
    let mut previous = Vec::new();
    for entry in fs::read_dir(directory(db))? {
        let entry = entry?;
        let file = entry.file_name();
        let Some(suffix) = file
            .as_encoded_bytes()
            .strip_prefix(name.as_encoded_bytes())
            .and_then(|suffix| suffix.strip_prefix(b".v"))
            .and_then(|suffix| suffix.strip_suffix(b".bak"))
            .and_then(|digits| std::str::from_utf8(digits).ok())
        else {
            continue;
        };
        let Ok(version) = suffix.parse::<u32>() else {
            continue;
        };
        if version == current || suffix != version.to_string() {
            continue;
        }
        let metadata = match fs::symlink_metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.is_file() && backup_sidecar(&entry.path())?.is_none() {
            previous.push((metadata.modified()?, version, entry.path()));
        }
    }
    previous.sort_unstable_by(|a, b| b.cmp(a));
    for (_, _, path) in previous.into_iter().skip(1) {
        if backup_sidecar(&path)?.is_none() {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{initialize_schema, Cache, CacheOpen, SCHEMA_VERSION};
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, SystemTime};

    fn v41(db: &Path) -> Connection {
        drop(Cache::open(db, None).unwrap());
        let conn = Connection::open(db).unwrap();
        conn.execute_batch(
            "UPDATE meta SET value='41' WHERE key='schema_version';
             DROP TABLE threads; CREATE TABLE threads(position INTEGER NOT NULL UNIQUE, id TEXT PRIMARY KEY, updated_at TEXT NOT NULL, json TEXT NOT NULL);",
        )
        .unwrap();
        conn
    }

    #[test]
    fn backup_includes_pinned_wal_and_retains_two_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("perch.db");
        let mut conn = v41(&db);
        let reader = Connection::open(&db).unwrap();
        reader.execute_batch("BEGIN; SELECT * FROM meta;").unwrap();
        conn.execute_batch("INSERT INTO meta VALUES ('marker', 'in the WAL')")
            .unwrap();
        conn.busy_timeout(Duration::from_millis(10)).unwrap();
        for version in [39, 40] {
            let prior = fs::File::create(backup_path(&db, version)).unwrap();
            prior
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(version.into()))
                .unwrap();
        }
        let unrelated = dir.path().join("perch.db.v040.bak");
        fs::write(&unrelated, "user data").unwrap();

        assert_eq!(
            initialize_schema(&mut conn, Some(&db)).unwrap(),
            CacheOpen::Migrated {
                from: 41,
                to: SCHEMA_VERSION
            }
        );
        assert!(!backup_path(&db, 39).exists());
        assert!(backup_path(&db, 40).is_file());
        assert_eq!(fs::read_to_string(unrelated).unwrap(), "user data");
        // Restore using just the backup file to prove no sidecars are needed.
        let restored = dir.path().join("restored.db");
        fs::copy(backup_path(&db, 41), &restored).unwrap();
        let old = Connection::open(&restored).unwrap();
        assert_eq!(super::super::schema_version(&old).unwrap(), Some(41));
        assert_eq!(
            old.query_row("SELECT value FROM meta WHERE key='marker'", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "in the WAL"
        );
        assert!(!old
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('threads') WHERE name='forge_id')",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
    }

    #[test]
    fn concurrent_openers_migrate_exactly_once_and_leave_a_v41_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("perch.db");
        drop(v41(&db));
        let start = Arc::new(Barrier::new(2));
        let open = || {
            let db = db.clone();
            let start = start.clone();
            std::thread::spawn(move || {
                start.wait();
                Cache::open_with_outcome(&db, None).unwrap().1
            })
        };
        let opens = [open(), open()].map(|t| t.join().unwrap());
        assert!(opens.contains(&CacheOpen::Migrated {
            from: 41,
            to: SCHEMA_VERSION
        }));
        assert!(opens.contains(&CacheOpen::Current));
        assert_eq!(
            Cache::peek_meta(&backup_path(&db, 41), "schema_version").as_deref(),
            Some("41")
        );
    }

    #[test]
    fn fresh_and_current_databases_skip_backups_and_failed_migrations_keep_them() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("perch.db");
        for outcome in [CacheOpen::Created, CacheOpen::Current] {
            assert_eq!(Cache::open_with_outcome(&db, None).unwrap().1, outcome);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
        let conn = v41(&db);
        conn.execute_batch("DROP TABLE threads").unwrap();
        drop(conn);
        for version in [39, 40] {
            fs::write(backup_path(&db, version), "prior").unwrap();
        }
        assert!(Cache::open_with_outcome(&db, None).is_err());
        for version in [39, 40] {
            assert_eq!(
                fs::read_to_string(backup_path(&db, version)).unwrap(),
                "prior"
            );
        }
        for path in [db.clone(), backup_path(&db, 41)] {
            assert_eq!(
                Cache::peek_meta(&path, "schema_version").as_deref(),
                Some("41")
            );
        }
    }

    #[test]
    fn pruning_preserves_old_backups_with_sqlite_sidecars() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("perch.db");
        for (version, suffix) in [(35, "-wal"), (36, "-shm"), (37, "-journal")] {
            let path = backup_path(&db, version);
            fs::write(&path, "backup").unwrap();
            fs::write(
                dir.path().join(format!("perch.db.v{version}.bak{suffix}")),
                "sidecar",
            )
            .unwrap();
        }
        for version in 38..=41 {
            fs::write(backup_path(&db, version), "backup").unwrap();
        }
        prune(&db, 41).unwrap();
        for version in [35, 36, 37, 40, 41] {
            assert!(backup_path(&db, version).exists());
        }
        for version in [38, 39] {
            assert!(!backup_path(&db, version).exists());
        }
    }

    #[test]
    fn a_backup_with_a_journal_is_left_intact() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("perch.db");
        drop(v41(&db));
        let target = backup_path(&db, 41);
        fs::write(&target, "prior").unwrap();
        fs::write(dir.path().join("perch.db.v41.bak-journal"), "journal").unwrap();
        assert!(Cache::open(&db, None).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "prior");
        assert_eq!(
            Cache::peek_meta(&db, "schema_version").as_deref(),
            Some("41")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_at_the_backup_path_stops_the_migration() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("perch.db");
        drop(v41(&db));
        let untouched = dir.path().join("untouched");
        fs::write(&untouched, "original").unwrap();
        std::os::unix::fs::symlink(&untouched, backup_path(&db, 41)).unwrap();
        assert!(Cache::open(&db, None).is_err());
        assert_eq!(fs::read_to_string(&untouched).unwrap(), "original");
        assert_eq!(
            Cache::peek_meta(&db, "schema_version").as_deref(),
            Some("41")
        );
    }
}
