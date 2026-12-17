//! Repository history fetched for the Markdown archive.

use rusqlite::{params, OptionalExtension};

use super::{Cache, CacheError};
use perch_core::discussion::Discussion;
use perch_core::history::HistorySubject;
use perch_core::items::{Subject, SubjectKind};
use perch_core::RepoKey;

/// A complete archived subject and its address on the owning forge.
pub struct HistoryEntry {
    pub subject: Subject,
    pub discussion: Discussion,
    pub web_url: Option<String>,
}

pub(super) const HISTORY_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS history_subjects (
    id              TEXT PRIMARY KEY NOT NULL,
    repo            TEXT NOT NULL,
    number          INTEGER NOT NULL,
    kind            TEXT NOT NULL CHECK (kind IN ('issue', 'pr')),
    subject_json    TEXT NOT NULL,
    discussion_json TEXT NOT NULL,
    web_url         TEXT
);
"#;

/// Distinguishes repository history from interactive worktree IDs.
pub const HISTORY_SUBJECT_ID_PREFIX: &str = "history:";

/// Compatibility lookup key for old GitHub exports without a kind.
pub fn history_subject_id(repo: &str, number: u64) -> String {
    format!("github-history:{}:{number}", repo.to_ascii_lowercase())
}

pub fn history_subject_id_for_kind(repo: &str, kind: SubjectKind, number: u64) -> String {
    let canonical = repo
        .parse::<RepoKey>()
        .map(|key| key.canonical())
        .unwrap_or_else(|_| repo.to_ascii_lowercase());
    format!(
        "{HISTORY_SUBJECT_ID_PREFIX}{canonical}:{}:{number}",
        kind.column()
    )
}

pub(super) fn migrate(tx: &rusqlite::Transaction<'_>) -> Result<(), CacheError> {
    if !super::has_column(tx, "history_subjects", "web_url")? {
        tx.execute("ALTER TABLE history_subjects ADD COLUMN web_url TEXT", [])?;
    }
    let mut stmt =
        tx.prepare("SELECT id,repo,kind,number,subject_json FROM history_subjects ORDER BY rowid")?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, u64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    let mut winners = std::collections::HashMap::new();
    for (old, repo, kind, n, json) in rows {
        let repo = repo
            .parse::<RepoKey>()
            .map_err(|e| CacheError::Corrupt(format!("invalid history repository {repo}: {e}")))?;
        let kind = if kind == "issue" {
            SubjectKind::Issue
        } else {
            SubjectKind::PullRequest
        };
        let id = history_subject_id_for_kind(repo.as_str(), kind, n);
        let stamp = serde_json::from_str::<Subject>(&json)
            .ok()
            .and_then(|s| s.updated_at());
        if let Some((prev, _, prevstamp)) = winners.get(&id) {
            if *prevstamp > stamp {
                tx.execute("DELETE FROM history_subjects WHERE id=?1", [old])?;
                continue;
            }
            tx.execute("DELETE FROM history_subjects WHERE id=?1", [prev])?;
        }
        winners.insert(id, (old, repo.canonical(), stamp));
    }
    for (next, (old, repo, _)) in winners {
        tx.execute(
            "UPDATE history_subjects SET id=?1,repo=?2 WHERE id=?3",
            params![next, repo, old],
        )?;
    }
    Ok(())
}

impl Cache {
    pub fn history_transaction<T, E>(
        &self,
        current: impl Fn() -> bool,
        run: impl FnOnce(&Cache) -> Result<T, E>,
    ) -> Result<Option<T>, E>
    where
        E: From<CacheError>,
    {
        if !current() {
            return Ok(None);
        }
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(CacheError::from)?;
        let value = run(self)?;
        if !current() {
            return Ok(None);
        }
        tx.commit().map_err(CacheError::from)?;
        Ok(Some(value))
    }

    pub fn clear_history_meta(&self, key: &str) -> Result<(), CacheError> {
        self.conn.execute("DELETE FROM meta WHERE key=?1", [key])?;
        Ok(())
    }
    pub fn store_history_subject(
        &self,
        subject: &Subject,
        discussion: &Discussion,
    ) -> Result<(), CacheError> {
        self.store_history_subject_with_url(subject, discussion, None)
    }

    pub fn store_history_subject_with_url(
        &self,
        subject: &Subject,
        discussion: &Discussion,
        web_url: Option<&str>,
    ) -> Result<(), CacheError> {
        let id =
            perch_core::SubjectKey::new(subject.repo().clone(), subject.kind(), subject.number())
                .history_id();
        self.conn.execute(
            "INSERT INTO history_subjects(id,repo,number,kind,subject_json,discussion_json,web_url)
             VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(id) DO UPDATE SET
             subject_json=excluded.subject_json,discussion_json=excluded.discussion_json,
             web_url=COALESCE(excluded.web_url, history_subjects.web_url)
             WHERE history_subjects.subject_json!=excluded.subject_json OR history_subjects.discussion_json!=excluded.discussion_json
             OR (excluded.web_url IS NOT NULL AND excluded.web_url IS NOT history_subjects.web_url)",
            params![id,subject.repo().canonical(),subject.number(),subject.kind().column(),serde_json::to_string(subject)?,serde_json::to_string(discussion)?,web_url],
        )?;
        Ok(())
    }

    fn resolve_history_id(&self, id: &str) -> Result<Option<String>, CacheError> {
        let Some(legacy) = id.strip_prefix("github-history:") else {
            return Ok(Some(id.to_owned()));
        };
        let Some((name, number)) = legacy.rsplit_once(':') else {
            return Ok(None);
        };
        let (Ok(repo), Ok(number)) = (name.parse::<RepoKey>(), number.parse::<u64>()) else {
            return Ok(None);
        };
        // A legacy ID has no kind. It cannot designate one of two same-number subjects.
        Ok(self
            .conn
            .prepare_cached(
                "SELECT MIN(id) FROM history_subjects WHERE repo=?1 AND number=?2 HAVING count(*)=1",
            )?
            .query_row(params![repo.canonical(), number], |r| r.get(0))
            .optional()?)
    }

    pub fn delete_history_subject(&self, id: &str) -> Result<(), CacheError> {
        if let Some(id) = self.resolve_history_id(id)? {
            self.conn
                .execute("DELETE FROM history_subjects WHERE id=?1", [id])?;
        }
        Ok(())
    }

    pub fn load_history_subject(
        &self,
        id: &str,
    ) -> Result<Option<(Subject, Discussion)>, CacheError> {
        Ok(self
            .load_history_entry(id)?
            .map(|entry| (entry.subject, entry.discussion)))
    }

    pub fn load_history_entry(&self, id: &str) -> Result<Option<HistoryEntry>, CacheError> {
        let Some(id) = self.resolve_history_id(id)? else {
            return Ok(None);
        };
        let Some((subject, discussion, web_url)) = self
            .conn
            .prepare_cached(
                "SELECT subject_json,discussion_json,web_url FROM history_subjects WHERE id=?1",
            )?
            .query_row([&id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?))
            })
            .optional()?
        else {
            return Ok(None);
        };
        Ok(read_snapshot_json(&id, &subject)
            .zip(read_snapshot_json(&id, &discussion))
            .map(|(subject, discussion)| HistoryEntry {
                subject,
                discussion,
                web_url,
            }))
    }

    /// Locate archived subjects without reading their descriptions or conversations.
    pub fn load_history_locations(&self) -> Result<Vec<(String, HistorySubject)>, CacheError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT repo, number, kind = 'pr' FROM history_subjects")?;
        let rows = stmt.query_map([], |row| {
            let kind = if row.get::<_, bool>(2)? {
                SubjectKind::PullRequest
            } else {
                SubjectKind::Issue
            };
            Ok((
                row.get(0)?,
                HistorySubject {
                    number: row.get(1)?,
                    kind,
                },
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn history_subjects_for_repo(
        &self,
        repo: &RepoKey,
    ) -> Result<Vec<HistorySubject>, CacheError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT number, kind = 'pr' FROM history_subjects WHERE repo = ?1")?;
        let rows = stmt.query_map([repo.canonical()], |r| {
            Ok(HistorySubject {
                number: r.get(0)?,
                kind: if r.get::<_, bool>(1)? {
                    SubjectKind::PullRequest
                } else {
                    SubjectKind::Issue
                },
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn load_history_ids(&self) -> Result<Vec<String>, CacheError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id FROM history_subjects")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

fn read_snapshot_json<T: serde::de::DeserializeOwned>(id: &str, json: &str) -> Option<T> {
    match serde_json::from_str(json) {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(id, %error, "skipping unreadable repository history snapshot");
            None
        }
    }
}
