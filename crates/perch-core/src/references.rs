//! Issue and pull request references.

use crate::{RepoKey, SubjectState};

/// An issue or a pull request a `#` can name, as the suggestion list
/// shows it: the state glyph, the title, and the number.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct IssueReference {
    pub number: u64,
    pub title: String,
    pub state: SubjectState,
}

/// An issue or pull request reference tagged with its repository,
/// returned by Open…'s palette search.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ScopedReference {
    pub repo: RepoKey,
    pub reference: IssueReference,
}
