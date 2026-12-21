//! Pull requests, merge decisions and check summaries.

use crate::Checks;
use crate::RepoKey;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// What Perch needs to check out and describe a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    /// The pull request page. Used for GitHub-hosted operations such as
    /// resolving merge conflicts.
    #[serde(default)]
    pub html_url: String,
    pub author_login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_account: Option<Box<crate::BitbucketAccount>>,
    pub author_avatar_url: String,
    /// Immutable diff coordinates used by forges that require both parent refs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_refs: Option<crate::DiffRefs>,
    pub head_sha: String,
    /// Branch name on the head side, for the header.
    pub head_ref: String,
    pub base_sha: String,
    /// Branch the pull request targets. Fetched so a merge base can be found.
    pub base_ref: String,
    pub draft: bool,
    pub merged: bool,
    pub state: String,
    pub additions: u32,
    pub deletions: u32,
    pub changed_files: u32,
    /// `owner/repo` of the repository the pull request lives in.
    #[serde(alias = "repo_full_name")]
    pub repo: RepoKey,
    /// `owner/repo` of the repository the head branch is on: the same, or
    /// a fork.
    #[serde(default, alias = "head_repo_full_name")]
    pub head_repo: Option<RepoKey>,
    /// When GitHub last saw activity on it.
    #[serde(default)]
    pub updated_at: Option<jiff::Timestamp>,
    /// Whether anyone has been asked to review and nobody has yet.
    #[serde(default)]
    pub review_requested: bool,
    /// The state of the head commit's checks, from the checks API.
    #[serde(default)]
    pub checks: Option<CheckStatus>,
    /// Where the reviews stand, from the reviews list.
    #[serde(default)]
    pub review_decision: Option<ReviewDecision>,
    /// When it was merged, and who pressed the button.
    #[serde(default)]
    pub merged_at: Option<Timestamp>,
    #[serde(default)]
    pub merged_by: Option<String>,
    /// When it was closed. Set on a merged pull request too.
    #[serde(default)]
    pub closed_at: Option<Timestamp>,
    /// Who has been asked to review and has not yet. Teams are not here:
    /// they have no login, and `review_requested` counts them.
    #[serde(default)]
    pub requested_reviewers: Vec<Reviewer>,
    /// The milestone's title.
    #[serde(default)]
    pub milestone: Option<String>,
    /// As on an issue, for the item's summary.
    #[serde(default)]
    pub labels: Vec<crate::items::Label>,
    #[serde(default)]
    pub assignees: Vec<String>,
}

/// Someone asked to review, for the item's summary.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Reviewer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitbucket_account: Option<crate::BitbucketAccount>,
    pub login: String,
    #[serde(default)]
    pub avatar_url: String,
}

impl Reviewer {
    /// Stable identity for reviewer writes. Cloud nicknames need not be unique.
    pub fn reviewer_id(&self) -> &str {
        self.bitbucket_account
            .as_ref()
            .and_then(crate::BitbucketAccount::id)
            .unwrap_or(&self.login)
    }
}

/// The CI chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pending,
    Success,
    Failure,
}

/// The review chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    ReviewRequested,
    ChangesRequested,
    Approved,
}

/// Everything the merge panel needs from one head-fenced GraphQL overview.
/// It is kept separate from [`PullRequest`], whose REST snapshot owns
/// checkout and timeline metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestOverview {
    pub head_sha: String,
    pub mergeable: MergeableState,
    pub merge_state: MergeState,
    pub review_decision: Option<ReviewDecision>,
    /// Whether the viewer may merge past unmet requirements: GitHub's
    /// `viewerCanMergeAsAdmin`, which covers classic branch protection
    /// only, or a bypass on every ruleset with a rule on the base branch.
    pub viewer_can_merge_as_admin: bool,
    /// An explicit per-change merge permission, when the forge supplies one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_can_merge: Option<bool>,
    /// Authoritative permission for changing draft or open/closed state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_can_update_change: Option<bool>,
    pub viewer_permission: Option<RepositoryPermission>,
    pub allowed_merge_methods: MergeMethods,
    /// Whether this repository allows auto-merge on change requests.
    /// `None` when the forge does not expose a per-repository toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_merge_allowed: Option<bool>,
    /// Whether auto-merge is already queued on this change request.
    #[serde(default)]
    pub auto_merge_enabled: bool,
    pub checks: Checks,
    /// The commit message GitHub's merge box would offer for a squash.
    #[serde(default)]
    pub squash_message: CommitMessage,
    /// The commit message GitHub's merge box would offer for a merge commit.
    #[serde(default)]
    pub merge_message: CommitMessage,
    /// Whether the head branch is on a fork, and whether its author lets
    /// the repository's maintainers push to it.
    #[serde(default)]
    pub cross_repository: bool,
    #[serde(default)]
    pub maintainer_can_modify: bool,
}

impl PullRequestOverview {
    /// Whether the repository allows auto-merge, assuming yes when the
    /// forge does not report a per-repository setting.
    pub fn allows_auto_merge(&self) -> bool {
        self.auto_merge_allowed.unwrap_or(true)
    }

    /// Some forges grant permission to merge a protected target branch
    /// independently of the reader's general access to the repository.
    pub fn may_merge(&self) -> bool {
        self.viewer_can_merge.unwrap_or(
            self.viewer_can_merge_as_admin
                || matches!(
                    self.viewer_permission,
                    Some(
                        RepositoryPermission::Admin
                            | RepositoryPermission::Maintain
                            | RepositoryPermission::Write
                    )
                ),
        )
    }

    /// Whether the viewer may push to the head branch, whoever opened it:
    /// write access to the repository and, for a branch on a fork, its
    /// author's leave for maintainers to edit it.
    pub fn viewer_can_push_head(&self) -> bool {
        !self.head_sha.is_empty()
            && matches!(
                self.viewer_permission,
                Some(
                    RepositoryPermission::Write
                        | RepositoryPermission::Maintain
                        | RepositoryPermission::Admin
                )
            )
            && (!self.cross_repository || self.maintainer_can_modify)
    }

    /// The message GitHub would write for `method`; None for a rebase,
    /// which keeps each commit's own.
    pub fn commit_message(&self, method: MergeMethod) -> Option<&CommitMessage> {
        match method {
            MergeMethod::Squash => Some(&self.squash_message),
            MergeMethod::Merge => Some(&self.merge_message),
            MergeMethod::Rebase => None,
        }
    }
}

/// A merge's commit message: its first line and the rest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CommitMessage {
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeableState {
    Mergeable,
    Conflicting,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeState {
    Behind,
    Blocked,
    Clean,
    Dirty,
    Draft,
    HasHooks,
    Unstable,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepositoryPermission {
    Admin,
    Maintain,
    Write,
    Triage,
    Read,
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MergeMethods {
    pub merge: bool,
    pub squash: bool,
    pub rebase: bool,
}

impl MergeMethods {
    pub fn allows(self, method: MergeMethod) -> bool {
        match method {
            MergeMethod::Merge => self.merge,
            MergeMethod::Squash => self.squash,
            MergeMethod::Rebase => self.rebase,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

impl MergeMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            MergeMethod::Merge => "merge",
            MergeMethod::Squash => "squash",
            MergeMethod::Rebase => "rebase",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeResult {
    #[serde(default)]
    pub sha: Option<String>,
    pub merged: bool,
    #[serde(default)]
    pub message: String,
}

impl ReviewDecision {
    pub fn label(self) -> &'static str {
        match self {
            ReviewDecision::ReviewRequested => "review requested",
            ReviewDecision::ChangesRequested => "changes requested",
            ReviewDecision::Approved => "approved",
        }
    }
}

impl PullRequest {
    pub fn is_open(&self) -> bool {
        self.state.eq_ignore_ascii_case("open")
    }

    /// Merged, closed, draft or open, as the sidebar's glyphs draw it.
    pub fn subject_state(&self) -> crate::SubjectState {
        if self.merged {
            crate::SubjectState::PrMerged
        } else if !self.is_open() {
            crate::SubjectState::PrClosed
        } else if self.draft {
            crate::SubjectState::PrDraft
        } else {
            crate::SubjectState::PrOpen
        }
    }
}
