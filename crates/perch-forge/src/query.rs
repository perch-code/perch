//! Forge-neutral browse queries and conditional fetch envelopes.

use perch_core::{ItemKind, RepoKey, SearchPage};
use serde::{Deserialize, Serialize};

/// Filter on open/closed/merged state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterState {
    Open,
    Closed,
    Merged,
    All,
}

/// Viewer's relationship to matching subjects.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Involvement {
    #[default]
    Any,
    AuthoredByMe,
    ReviewRequestedFromMe,
    AssignedToMe,
    MentioningMe,
}

/// Sort order for browse results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowseSort {
    #[default]
    UpdatedDesc,
    CreatedDesc,
}

/// Structured query compiled by each forge into its native search or list API.
///
/// Replaces literal GitHub search query strings (`is:pr review-requested:@me`)
/// so GitLab (`/merge_requests`), Bitbucket Cloud (`/pullrequests?q=...`), and
/// Bitbucket Data Center (`/dashboard/pull-requests`) all execute cleanly.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowseQuery {
    /// Restrict results to these repositories; empty searches across the forge.
    pub repos: Vec<RepoKey>,
    /// Change requests, issues, or both when `None`.
    pub kind: Option<ItemKind>,
    pub state: Option<FilterState>,
    pub involvement: Involvement,
    pub text: Option<String>,
    pub sort: BrowseSort,
    pub limit: u32,
}

/// Result of a conditional fetch (`If-None-Match` / `ETag` or cursor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conditional<T> {
    /// Server reported 304 Not Modified; cached state still holds.
    Unchanged,
    /// Fresh payload and optional validator/cursor to send next time.
    Changed { value: T, validator: Option<String> },
}

/// Paginated browse response.
pub type BrowsePage = SearchPage;
