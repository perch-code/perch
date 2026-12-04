//! Repository search results.

use crate::items::SubjectKind;
use crate::model::SubjectState;
use crate::RepoKey;
use jiff::Timestamp;
/// One pull request or issue a search found, as a Browse row shows it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SearchHit {
    pub kind: SubjectKind,
    #[serde(alias = "repo_full_name")]
    pub repo: RepoKey,
    pub number: u64,
    pub title: String,
    /// `open` or `closed`.
    pub state: String,
    pub state_reason: Option<String>,
    pub draft: bool,
    pub merged: bool,
    pub author_login: String,
    pub author_avatar_url: String,
    #[serde(default)]
    pub created_at: Option<Timestamp>,
    pub updated_at: Timestamp,
    pub html_url: String,
}

impl SearchHit {
    pub fn is_open(&self) -> bool {
        self.state == "open"
    }

    /// The state glyph the row draws, as an item's would be.
    pub fn subject_state(&self) -> SubjectState {
        match (self.kind, self.is_open()) {
            (SubjectKind::PullRequest, true) if self.draft => SubjectState::PrDraft,
            (SubjectKind::PullRequest, true) => SubjectState::PrOpen,
            (SubjectKind::PullRequest, false) if self.merged => SubjectState::PrMerged,
            (SubjectKind::PullRequest, false) => SubjectState::PrClosed,
            (SubjectKind::Issue, true) => SubjectState::IssueOpen,
            (SubjectKind::Issue, false)
                if matches!(
                    self.state_reason.as_deref(),
                    Some("not_planned" | "duplicate")
                ) =>
            {
                SubjectState::IssueNotPlanned
            }
            (SubjectKind::Issue, false) => SubjectState::IssueClosed,
        }
    }
}

/// One page of a search.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    /// Whether a next page has anything on it.
    pub more: bool,
}
