//! Repository history fetched for the Markdown archive.

use rusqlite::{params, OptionalExtension};

use super::{Cache, CacheError};
use perch_core::discussion::Discussion;
use perch_core::history::HistorySubject;
use perch_core::items::{Subject, SubjectKind};
use perch_core::RepoKey;

pub(super) const HISTORY_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS history_subjects (
    id              TEXT PRIMARY KEY NOT NULL,
    repo            TEXT NOT NULL,
    number          INTEGER NOT NULL,
    kind            TEXT NOT NULL CHECK (kind IN ('issue', 'pr')),
    subject_json    TEXT NOT NULL,
    discussion_json TEXT NOT NULL
);
"#;

/// Distinguishes archived GitHub subject keys from interactive item IDs.
pub const HISTORY_SUBJECT_ID_PREFIX: &str = "github-history:";

/// Stable archive change key for an imported issue or pull request.
/// GitHub numbers issues and pull requests in a single sequence.
pub fn history_subject_id(repo: &str, number: u64) -> String {
    // Preserve keys written before repository names acquired a host. Both
    // public GitHub spellings must still open the same archive snapshot.
    let parsed = RepoKey::parse_identity(repo).ok();
    let repo = parsed.as_ref().map_or(repo, RepoKey::display_name);
    format!(
        "{HISTORY_SUBJECT_ID_PREFIX}{}:{number}",
        repo.to_ascii_lowercase()
    )
}

/// An older build could archive a public GitHub repository under either
/// spelling. Keep both IDs usable until the archive itself is migrated.
fn history_alias(id: &str) -> Option<String> {
    let (name, number) = id
        .strip_prefix(HISTORY_SUBJECT_ID_PREFIX)?
        .rsplit_once(':')?;
    let key = RepoKey::parse_identity(name).ok()?;
    if key.display_name() == key.as_str() {
        return None;
    }
    let alias = if name.eq_ignore_ascii_case(key.display_name()) {
        key.as_str()
    } else {
        key.display_name()
    };
    Some(format!(
        "{HISTORY_SUBJECT_ID_PREFIX}{}:{number}",
        alias.to_ascii_lowercase()
    ))
}

/// Forge-neutral archive key that separates issues and change requests with
/// the same number (required by GitLab and Bitbucket).
pub fn history_subject_id_for_kind(repo: &str, kind: SubjectKind, number: u64) -> String {
    format!(
        "history:{}:{}:{number}",
        repo.to_ascii_lowercase(),
        kind.column()
    )
}

impl Cache {
    /// Keep the GitHub conversation and subject together. Imported
    /// history has no item lifecycle, checkout, or local comment threads.
    pub fn store_history_subject(
        &self,
        subject: &Subject,
        discussion: &Discussion,
    ) -> Result<(), CacheError> {
        let id = history_subject_id(subject.repo().display_name(), subject.number());
        self.conn.execute(
            "WITH existing(id) AS (SELECT id FROM history_subjects WHERE id IN (?1, ?7)),
                  targets(id) AS (SELECT id FROM existing UNION ALL SELECT ?1 WHERE NOT EXISTS (SELECT 1 FROM existing))
             INSERT INTO history_subjects (id, repo, number, kind, subject_json, discussion_json)
             SELECT id, ?2, ?3, ?4, ?5, ?6 FROM targets WHERE true
             ON CONFLICT(id) DO UPDATE SET
                 repo = excluded.repo,
                 kind = excluded.kind,
                 subject_json = excluded.subject_json,
                 discussion_json = excluded.discussion_json
             WHERE history_subjects.subject_json != excluded.subject_json
                OR history_subjects.discussion_json != excluded.discussion_json",
            params![
                id,
                subject.repo().display_name(),
                subject.number(),
                subject.kind().column(),
                serde_json::to_string(subject)?,
                serde_json::to_string(discussion)?,
                history_alias(&id),
            ],
        )?;
        Ok(())
    }

    /// Remove an imported snapshot for a GitHub item that has gone.
    pub fn delete_history_subject(&self, id: &str) -> Result<(), CacheError> {
        self.conn.execute(
            "DELETE FROM history_subjects WHERE id IN (?1, ?2)",
            params![id, history_alias(id)],
        )?;
        Ok(())
    }

    pub fn load_history_subject(
        &self,
        id: &str,
    ) -> Result<Option<(Subject, Discussion)>, CacheError> {
        let row: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT subject_json, discussion_json FROM history_subjects WHERE id IN (?1, ?2) ORDER BY id=?1 DESC LIMIT 1",
                params![id, history_alias(id)],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((subject, discussion)) = row else {
            return Ok(None);
        };
        let subject = read_snapshot_json(id, &subject);
        let discussion = read_snapshot_json(id, &discussion);
        Ok(subject.zip(discussion))
    }

    /// Locate archived subjects without reading their descriptions or conversations.
    pub fn load_history_locations(&self) -> Result<Vec<(String, HistorySubject)>, CacheError> {
        let mut stmt = self
            .conn
            .prepare("SELECT repo, number, kind = 'pr' FROM history_subjects")?;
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

    pub fn load_history_ids(&self) -> Result<Vec<String>, CacheError> {
        let mut stmt = self.conn.prepare("SELECT id FROM history_subjects")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

fn read_snapshot_json<T: serde::de::DeserializeOwned>(id: &str, json: &str) -> Option<T> {
    match serde_json::from_str(json) {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(id, %error, "skipping unreadable GitHub history snapshot");
            None
        }
    }
}
