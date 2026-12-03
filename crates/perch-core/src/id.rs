//! Canonical forge-neutral identifiers for hosts, repositories, subjects,
//! discussions, comments, and change-request refs.
//!
//! Repository paths support arbitrary nesting (GitHub `owner/repo`, GitLab
//! `group/subgroup/project`, Bitbucket `workspace/repo` or `PROJECT/repo`,
//! and `local/<name>`). Subject keys carry their kind alongside their number
//! because GitLab and Bitbucket number issues and merge/pull requests
//! independently.

use std::fmt;

use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::items::SubjectKind;

/// Host sentinel for repositories that exist only on disk with no remote forge.
pub const LOCAL_HOST: &str = "local";

/// Default public GitHub host.
pub const GITHUB_COM: &str = "github.com";

/// Characters kept literal in filesystem slugs; everything else (including
/// `/`, `_`, `%`, `:`, and whitespace) is percent-encoded so distinct keys
/// never collide on disk.
const SLUG_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.');

/// Stable configuration identifier for a configured forge instance, such as
/// `"github"`, `"work-gitlab"`, or `"bb-cloud"`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ForgeId(pub String);

impl ForgeId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ForgeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which forge protocol a configured instance speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeKind {
    #[serde(rename = "github")]
    GitHub,
    #[serde(rename = "gitlab")]
    GitLab,
    BitbucketCloud,
    BitbucketDataCenter,
    Local,
}

impl ForgeKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::BitbucketCloud | Self::BitbucketDataCenter => "Bitbucket",
            Self::Local => "Local",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::BitbucketCloud => "bitbucket_cloud",
            Self::BitbucketDataCenter => "bitbucket_data_center",
            Self::Local => "local",
        }
    }
}

/// Transport used by `perch-git` when cloning or fetching from a forge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitProtocol {
    #[default]
    Ssh,
    Https,
}

/// Why a canonical repository key was rejected.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RepoKeyError {
    #[error("repository host is empty or invalid: {0:?}")]
    InvalidHost(String),
    #[error("repository path is empty or invalid: {0:?}")]
    InvalidPath(String),
    #[error("canonical repository key must be `<host>/<path>`: {0:?}")]
    MissingHost(String),
}

/// Canonical repository identity: a lowercase host paired with an
/// arbitrary-depth forge path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RepoKey {
    host: String,
    path: String,
}

impl RepoKey {
    /// Construct and validate a repository key from a host and forge path.
    ///
    /// Host is normalized to lowercase. Leading/trailing slashes and a trailing
    /// `.git` suffix on the final segment are stripped. Path traversal segments
    /// (`.` or `..`), empty segments, and control characters are refused.
    pub fn new(host: &str, path: &str) -> Result<Self, RepoKeyError> {
        let host = normalize_host(host)?;
        let path = normalize_path(path, host == LOCAL_HOST)?;
        Ok(Self { host, path })
    }

    /// Parse a canonical `<host>/<path>` string.
    pub fn parse_canonical(raw: &str) -> Result<Self, RepoKeyError> {
        let trimmed = raw.trim();
        let Some((host, path)) = trimmed.split_once('/') else {
            return Err(RepoKeyError::MissingHost(raw.to_string()));
        };
        Self::new(host, path)
    }

    /// Convenience constructor for a repository on `github.com`.
    pub fn github(owner_and_repo: &str) -> Result<Self, RepoKeyError> {
        Self::new(GITHUB_COM, owner_and_repo)
    }

    /// Convenience constructor for a local-only repository.
    pub fn local(name: &str) -> Result<Self, RepoKeyError> {
        Self::new(LOCAL_HOST, name)
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn is_local(&self) -> bool {
        self.host == LOCAL_HOST
    }

    /// Canonical `<host>/<path>` representation used in caches and logs.
    pub fn canonical(&self) -> String {
        format!("{}/{}", self.host, self.path)
    }

    /// Final path segment, e.g. `"blob-gateway-worker"` from
    /// `"org/storage/r2/blob-gateway-worker"`.
    pub fn leaf_name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    /// Everything before the final path segment, or `None` for single-segment
    /// local repository keys.
    pub fn namespace(&self) -> Option<&str> {
        self.path.rsplit_once('/').map(|(ns, _)| ns)
    }

    /// Collision-free, filesystem-safe slug for worktree and home directories.
    pub fn fs_slug(&self) -> String {
        let host = utf8_percent_encode(&self.host, SLUG_ENCODE_SET);
        let path = utf8_percent_encode(&self.path, SLUG_ENCODE_SET);
        format!("{host}__{path}")
    }
}

impl fmt::Display for RepoKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.host, self.path)
    }
}

fn normalize_host(raw: &str) -> Result<String, RepoKeyError> {
    let host = raw.trim().to_ascii_lowercase();
    if host.is_empty()
        || host.contains('/')
        || host.contains('\\')
        || host.contains("..")
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(RepoKeyError::InvalidHost(raw.to_string()));
    }
    Ok(host)
}

fn normalize_path(raw: &str, is_local: bool) -> Result<String, RepoKeyError> {
    let trimmed = raw.trim().trim_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    if trimmed.is_empty() {
        return Err(RepoKeyError::InvalidPath(raw.to_string()));
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    if !is_local && segments.len() < 2 {
        return Err(RepoKeyError::InvalidPath(raw.to_string()));
    }
    for seg in &segments {
        if seg.is_empty()
            || *seg == "."
            || *seg == ".."
            || seg.contains('\\')
            || seg.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(RepoKeyError::InvalidPath(raw.to_string()));
        }
    }
    Ok(segments.join("/"))
}

/// Canonical identifier for a pull/merge request or issue on a forge.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SubjectKey {
    pub repo: RepoKey,
    pub kind: SubjectKind,
    pub number: u64,
}

impl SubjectKey {
    pub fn new(repo: RepoKey, kind: SubjectKind, number: u64) -> Self {
        Self { repo, kind, number }
    }

    /// Stable history key that separates issues and change requests with the
    /// same number (required by GitLab and Bitbucket).
    pub fn history_id(&self) -> String {
        let kind = match self.kind {
            SubjectKind::PullRequest => "pr",
            SubjectKind::Issue => "issue",
        };
        format!("history:{}:{kind}:{}", self.repo.canonical(), self.number)
    }
}

/// Opaque forge-native identifier for a remote comment, discussion, review,
/// or notification. Callers outside a forge crate treat this as an opaque key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RemoteId(pub String);

impl RemoteId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Display for RemoteId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a remote comment lives on its subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentKind {
    Conversation,
    InlineDiff,
    FileComment,
    ReviewSummary,
    Description,
}

/// Forge-neutral handle used to edit, delete, or react to a remote comment.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CommentRef {
    pub subject: SubjectKey,
    pub discussion_id: Option<RemoteId>,
    pub comment_id: RemoteId,
    pub kind: CommentKind,
}

/// Forge-neutral handle used to reply to or resolve a remote discussion thread.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DiscussionRef {
    pub subject: SubjectKey,
    pub discussion_id: RemoteId,
}

/// How `perch-git` fetches a change request's head commit from the base remote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRefSpec {
    /// Forge-advertised remote ref (e.g. `refs/pull/42/head`,
    /// `refs/merge-requests/42/head`, `refs/pull-requests/42/from`), or `None`
    /// when the forge requires fetching `fallback_sha` directly.
    pub primary_ref: Option<String>,
    /// Commit SHA to fetch when `primary_ref` is absent or unpublished.
    pub fallback_sha: String,
}

impl ChangeRefSpec {
    pub fn github(number: u64, head_sha: impl Into<String>) -> Self {
        Self {
            primary_ref: Some(format!("refs/pull/{number}/head")),
            fallback_sha: head_sha.into(),
        }
    }

    pub fn gitlab(iid: u64, head_sha: impl Into<String>) -> Self {
        Self {
            primary_ref: Some(format!("refs/merge-requests/{iid}/head")),
            fallback_sha: head_sha.into(),
        }
    }

    pub fn bitbucket_datacenter(number: u64, head_sha: impl Into<String>) -> Self {
        Self {
            primary_ref: Some(format!("refs/pull-requests/{number}/from")),
            fallback_sha: head_sha.into(),
        }
    }

    pub fn sha_only(head_sha: impl Into<String>) -> Self {
        Self {
            primary_ref: None,
            fallback_sha: head_sha.into(),
        }
    }
}

/// Commit SHAs that anchor a change request's diff for inline comments.
///
/// GitHub requires only `head_sha`, while GitLab's Discussions API requires
/// `base_sha`, `start_sha`, and `head_sha` together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRefs {
    pub base_sha: String,
    pub start_sha: String,
    pub head_sha: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_key_accepts_github_nested_gitlab_bitbucket_and_local_paths() {
        let gh = RepoKey::github("perch-code/perch").unwrap();
        assert_eq!(gh.host(), "github.com");
        assert_eq!(gh.path(), "perch-code/perch");
        assert_eq!(gh.leaf_name(), "perch");
        assert_eq!(gh.namespace(), Some("perch-code"));
        assert_eq!(gh.canonical(), "github.com/perch-code/perch");
        assert!(!gh.is_local());

        let gl = RepoKey::new(
            "GitLab.Internal.Example",
            "/org/storage/r2/blob-gateway-worker.git",
        )
        .unwrap();
        assert_eq!(gl.host(), "gitlab.internal.example");
        assert_eq!(gl.path(), "org/storage/r2/blob-gateway-worker");
        assert_eq!(gl.leaf_name(), "blob-gateway-worker");
        assert_eq!(gl.namespace(), Some("org/storage/r2"));
        assert_eq!(
            gl.canonical(),
            "gitlab.internal.example/org/storage/r2/blob-gateway-worker"
        );

        let bb = RepoKey::parse_canonical("bitbucket.org/my-ws/service").unwrap();
        assert_eq!(bb.host(), "bitbucket.org");
        assert_eq!(bb.path(), "my-ws/service");

        let local = RepoKey::local("scratch").unwrap();
        assert!(local.is_local());
        assert_eq!(local.leaf_name(), "scratch");
        assert_eq!(local.namespace(), None);
    }

    #[test]
    fn repo_key_rejects_traversal_and_malformed_inputs() {
        for (host, path) in [
            ("", "a/b"),
            ("bad/host", "a/b"),
            ("github.com", ""),
            ("github.com", "single-segment"),
            ("github.com", "a//b"),
            ("github.com", "a/../b"),
            ("github.com", "a/./b"),
            ("github.com", "a/b c"),
            ("github.com", "a\\b/c"),
        ] {
            assert!(
                RepoKey::new(host, path).is_err(),
                "expected error for ({host:?}, {path:?})"
            );
        }
        assert!(RepoKey::parse_canonical("no-slash").is_err());
    }

    #[test]
    fn fs_slug_is_collision_free_across_hosts_and_underscores() {
        let a = RepoKey::new("github.com", "a/b_c").unwrap();
        let b = RepoKey::new("github.com", "a_b/c").unwrap();
        let c = RepoKey::new("gitlab.example.com", "a/b_c").unwrap();
        assert_ne!(a.fs_slug(), b.fs_slug());
        assert_ne!(a.fs_slug(), c.fs_slug());
        assert!(!a.fs_slug().contains('/'));
    }

    #[test]
    fn subject_key_separates_issues_and_change_requests_with_the_same_number() {
        let repo = RepoKey::new("gitlab.example.com", "org/team/app").unwrap();
        let mr = SubjectKey::new(repo.clone(), SubjectKind::PullRequest, 42);
        let issue = SubjectKey::new(repo, SubjectKind::Issue, 42);
        assert_ne!(mr, issue);
        assert_ne!(mr.history_id(), issue.history_id());
        assert_eq!(
            mr.history_id(),
            "history:gitlab.example.com/org/team/app:pr:42"
        );
        assert_eq!(
            issue.history_id(),
            "history:gitlab.example.com/org/team/app:issue:42"
        );
    }

    #[test]
    fn change_ref_specs_match_each_forge_convention() {
        assert_eq!(
            ChangeRefSpec::github(7, "abc").primary_ref.as_deref(),
            Some("refs/pull/7/head")
        );
        assert_eq!(
            ChangeRefSpec::gitlab(7, "abc").primary_ref.as_deref(),
            Some("refs/merge-requests/7/head")
        );
        assert_eq!(
            ChangeRefSpec::bitbucket_datacenter(7, "abc")
                .primary_ref
                .as_deref(),
            Some("refs/pull-requests/7/from")
        );
        assert_eq!(ChangeRefSpec::sha_only("abc").primary_ref, None);
    }

    #[test]
    fn canonical_ids_round_trip_through_json() {
        let repo = RepoKey::new("gitlab.example.com", "a/b/c").unwrap();
        let comment = CommentRef {
            subject: SubjectKey::new(repo, SubjectKind::PullRequest, 9),
            discussion_id: Some(RemoteId::new("gl:disc:deadbeef")),
            comment_id: RemoteId::new("gl:note:101"),
            kind: CommentKind::InlineDiff,
        };
        let encoded = serde_json::to_string(&comment).unwrap();
        let decoded: CommentRef = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, comment);
    }
}
