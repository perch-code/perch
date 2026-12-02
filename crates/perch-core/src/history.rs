//! Types for repository-wide history synchronization.

use serde::{Deserialize, Serialize};

use crate::items::SubjectKind;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryStream {
    /// The issues endpoint lists both issues and pull requests.
    Items,
    /// Conversation comments on issues and pull requests.
    IssueComments,
    /// Inline comments on pull requests.
    ReviewComments,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct HistorySubject {
    pub kind: SubjectKind,
    pub number: u64,
}

#[derive(Debug)]
pub struct HistoryPage {
    pub subjects: Vec<HistorySubject>,
    pub next_path: Option<String>,
}
