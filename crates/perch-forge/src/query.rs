//! Forge-neutral browse queries and conditional fetch envelopes.

use perch_core::{ItemKind, RepoKey, SearchHit};
use serde::{Deserialize, Serialize};

/// Filter on open/closed/merged state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterState {
    Open,
    Closed,
    /// Both closed issues and closed or merged change requests, as in the Browse menu.
    ClosedOrMerged,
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
    UpdatedAsc,
    CreatedAsc,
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
    pub limit: Option<u32>,
}

/// Result of a conditional fetch (`If-None-Match` / `ETag` or cursor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conditional<T> {
    /// The previous validator still describes the current value.
    Unchanged,
    /// Fresh payload and optional validator/cursor to send next time.
    Changed { value: T, validator: Option<String> },
}

impl<T: Serialize> Conditional<T> {
    /// Compare the entire assembled representation, including every page and
    /// enrichment, when no single server ETag covers it.
    pub fn from_snapshot(value: T, previous: Option<&str>) -> Result<Self, crate::ForgeError> {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        serde_json::to_writer(&mut digest, &value)
            .map_err(|e| crate::ForgeError::Decode(e.to_string()))?;
        let tag = format!("sha256:{:x}", digest.finalize());
        Ok(if previous == Some(&tag) {
            Self::Unchanged
        } else {
            Self::Changed {
                value,
                validator: Some(tag),
            }
        })
    }
}

/// Paginated browse response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowsePage {
    /// Repository discovery reached the provider's fan-out limit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discovery_limited: bool,
    pub hits: Vec<SearchHit>,
    pub next_cursor: Option<String>,
}

impl BrowseQuery {
    pub fn page_size(&self) -> Result<u32, crate::ForgeError> {
        match self.limit {
            Some(0) => Err(crate::ForgeError::InvalidRequest(
                "browse limit must be positive".into(),
            )),
            limit => Ok(limit.unwrap_or(30).min(100)),
        }
    }
}

impl BrowseSort {
    pub fn compare(self, a: &SearchHit, b: &SearchHit) -> std::cmp::Ordering {
        let time = |hit: &SearchHit| match self {
            Self::CreatedAsc | Self::CreatedDesc => hit.created_at.unwrap_or(hit.updated_at),
            _ => hit.updated_at,
        };
        let order = time(a).cmp(&time(b));
        (match self {
            Self::CreatedDesc | Self::UpdatedDesc => order.reverse(),
            _ => order,
        })
        .then_with(|| a.repo.cmp(&b.repo))
        .then_with(|| a.number.cmp(&b.number))
        .then_with(|| (a.kind == ItemKind::Issue).cmp(&(b.kind == ItemKind::Issue)))
    }
}
