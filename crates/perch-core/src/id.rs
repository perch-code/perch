//! Canonical forge-neutral identifiers for hosts, repositories, subjects,
//! discussions, comments, and change-request refs.
//!
//! Repository paths support arbitrary nesting (GitHub `owner/repo`, GitLab
//! `group/subgroup/project`, Bitbucket `workspace/repo` or `PROJECT/repo`,
//! and `local/<name>`). Subject keys carry their kind alongside their number
//! because GitLab and Bitbucket number issues and merge/pull requests
//! independently.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use unicase::Ascii;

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
#[serde(try_from = "String")]
pub struct ForgeId(String);

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid forge identifier {0:?}: expected a letter or digit followed by letters, digits, '.', '_' or '-'")]
pub struct ForgeIdError(String);

impl ForgeId {
    pub fn new(id: impl AsRef<str>) -> Result<Self, ForgeIdError> {
        let id = id.as_ref();
        if !id.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        {
            return Err(ForgeIdError(id.to_owned()));
        }
        Ok(Self(id.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ForgeId {
    type Error = ForgeIdError;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        Self::new(id)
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

/// Static forge capabilities and presentation metadata that vary by protocol
/// rather than configured instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForgeDescriptor {
    pub display_name: &'static str,
    pub branch_slug: &'static str,
    pub change_request_sigil: &'static str,
    pub shared_issue_pr_numbers: bool,
    pub request_changes_requires_body: bool,
}

impl ForgeKind {
    pub const ALL: &'static [Self] = &[
        Self::GitHub,
        Self::GitLab,
        Self::BitbucketCloud,
        Self::BitbucketDataCenter,
        Self::Local,
    ];

    pub const SELECTABLE: &'static [Self] = &[
        Self::GitHub,
        Self::GitLab,
        Self::BitbucketCloud,
        Self::BitbucketDataCenter,
    ];

    pub const fn is_selectable(self) -> bool {
        !matches!(self, Self::Local)
    }

    pub const fn is_local(self) -> bool {
        matches!(self, Self::Local)
    }

    pub const fn descriptor(self) -> ForgeDescriptor {
        match self {
            Self::GitHub => ForgeDescriptor {
                display_name: "GitHub",
                branch_slug: "pr",
                change_request_sigil: "#",
                shared_issue_pr_numbers: true,
                request_changes_requires_body: true,
            },
            Self::GitLab => ForgeDescriptor {
                display_name: "GitLab",
                branch_slug: "mr",
                change_request_sigil: "!",
                shared_issue_pr_numbers: false,
                request_changes_requires_body: false,
            },
            Self::BitbucketCloud => ForgeDescriptor {
                display_name: "Bitbucket",
                branch_slug: "pr",
                change_request_sigil: "#",
                shared_issue_pr_numbers: false,
                request_changes_requires_body: false,
            },
            Self::BitbucketDataCenter => ForgeDescriptor {
                display_name: "Bitbucket",
                branch_slug: "pr",
                change_request_sigil: "#",
                shared_issue_pr_numbers: false,
                request_changes_requires_body: false,
            },
            Self::Local => ForgeDescriptor {
                display_name: "Local",
                branch_slug: "pr",
                change_request_sigil: "#",
                shared_issue_pr_numbers: false,
                request_changes_requires_body: false,
            },
        }
    }

    pub const fn experimental(self) -> bool {
        matches!(self, Self::BitbucketCloud | Self::BitbucketDataCenter)
    }

    pub const fn display_name(self) -> &'static str {
        self.descriptor().display_name
    }

    pub const fn settings_label(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub / Enterprise",
            Self::GitLab => "GitLab",
            Self::BitbucketCloud => "Bitbucket Cloud (Experimental)",
            Self::BitbucketDataCenter => "Bitbucket Data Center (Experimental)",
            Self::Local => "Local",
        }
    }

    pub const fn as_str(self) -> &'static str {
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

/// Host configuration used when parsing user-supplied repository inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSpec {
    pub host: String,
    pub allows_nested_paths: bool,
}

impl HostSpec {
    pub fn new(host: impl Into<String>, allows_nested_paths: bool) -> Self {
        Self {
            host: host.into(),
            allows_nested_paths,
        }
    }

    pub fn from_kind(host: impl Into<String>, kind: ForgeKind) -> Self {
        Self {
            host: host.into(),
            allows_nested_paths: matches!(kind, ForgeKind::GitLab),
        }
    }
}

/// Why user-supplied repository input was rejected.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RepoInputError {
    #[error("repository input must be `<owner>/<repo>` or `<host>/<path>`: {0:?}")]
    MissingPath(String),
    #[error("prefix a configured host before {0:?}")]
    HostRequired(String),
    #[error("repository host {0:?} is not configured")]
    UnconfiguredHost(String),
    #[error("host {host:?} does not allow nested repository paths: {path:?}")]
    NestedPathNotAllowed { host: String, path: String },
    #[error(transparent)]
    InvalidKey(#[from] RepoKeyError),
}

/// Canonical repository identity: a lowercase host paired with an
/// arbitrary-depth forge path.
#[derive(Clone, Deserialize)]
#[serde(try_from = "RawRepoKey")]
pub struct RepoKey(Ascii<String>, usize);

impl std::fmt::Debug for RepoKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("RepoKey").field(&self.as_str()).finish()
    }
}

impl PartialEq for RepoKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for RepoKey {}

impl PartialOrd for RepoKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RepoKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

impl std::hash::Hash for RepoKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl Serialize for RepoKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawRepoKey {
    Identity(String),
    Parts { host: String, path: String },
}

impl TryFrom<RawRepoKey> for RepoKey {
    type Error = RepoKeyError;

    fn try_from(raw: RawRepoKey) -> Result<Self, Self::Error> {
        match raw {
            RawRepoKey::Identity(raw) => Self::parse_identity(&raw),
            RawRepoKey::Parts { host, path } => Self::new(&host, &path),
        }
    }
}

/// Storage/persisted-identity compatibility parser only; user input must use
/// [`parse_user_repo_input`].
impl std::str::FromStr for RepoKey {
    type Err = RepoKeyError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse_identity(raw)
    }
}

impl RepoKey {
    /// Construct a validated key, retaining the path spelling used by the forge.
    pub fn new(host: &str, path: &str) -> Result<Self, RepoKeyError> {
        let host = Self::normalize_host(host)?;
        let path = normalize_path(path, &host)?;
        let slash = host.len();
        Ok(Self(Ascii::new(format!("{host}/{path}")), slash))
    }

    /// Host-qualified identity with the repository's original path spelling.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Normalize a DNS name, IPv4 address, or bracketed IPv6 address and optional port.
    pub fn normalize_host(raw: &str) -> Result<String, RepoKeyError> {
        let invalid = || RepoKeyError::InvalidHost(raw.to_owned());
        let (name, port) = if let Some(bracketed) = raw.strip_prefix('[') {
            let (address, suffix) = bracketed.split_once(']').ok_or_else(invalid)?;
            let address = address.parse::<Ipv6Addr>().map_err(|_| invalid())?;
            let port = if suffix.is_empty() {
                None
            } else {
                Some(suffix.strip_prefix(':').ok_or_else(invalid)?)
            };
            (format!("[{address}]"), port)
        } else {
            let (name, port) = raw
                .split_once(':')
                .map_or((raw, None), |(name, port)| (name, Some(port)));
            let name = name.strip_suffix('.').unwrap_or(name);
            if name.len() > 253 || !name.split('.').all(valid_dns_label) {
                return Err(invalid());
            }
            // URL parsers recognize decimal, octal and hexadecimal IPv4 shorthand.
            // Require a dotted-quad whenever the final label would trigger that interpretation.
            let last = name.rsplit('.').next().unwrap_or_default();
            let hex = last.strip_prefix("0x").or_else(|| last.strip_prefix("0X"));
            let name = if last.bytes().all(|b| b.is_ascii_digit())
                || hex.is_some_and(|digits| digits.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                name.parse::<Ipv4Addr>().map_err(|_| invalid())?.to_string()
            } else {
                name.to_ascii_lowercase()
            };
            (name, port)
        };
        match port {
            None => Ok(name),
            Some(port) => {
                let port = port
                    .parse::<u16>()
                    .ok()
                    .filter(|value| *value > 0 && port.bytes().all(|c| c.is_ascii_digit()))
                    .ok_or_else(invalid)?;
                Ok(format!("{name}:{port}"))
            }
        }
    }

    /// Parse a canonical `<host>/<path>` string.
    pub fn parse_canonical(raw: &str) -> Result<Self, RepoKeyError> {
        let Some((host, path)) = raw.split_once('/') else {
            return Err(RepoKeyError::MissingHost(raw.to_string()));
        };
        if path.starts_with('/') || path.ends_with('/') {
            return Err(RepoKeyError::InvalidPath(path.to_owned()));
        }
        Self::new(host, path)
    }

    /// Read an existing bare GitHub `owner/repo` or a host-qualified identity.
    ///
    /// Compatibility-only helper used by `RepoKey` serde/`FromStr` for
    /// persisted v43 SQLite blobs and legacy tests; new callers must use
    /// [`RepoKey::new`], [`RepoKey::github`], [`RepoKey::local`], or
    /// [`parse_user_repo_input`].
    pub(crate) fn parse_identity(raw: &str) -> Result<Self, RepoKeyError> {
        let (first, rest) = raw
            .split_once('/')
            .ok_or_else(|| RepoKeyError::MissingHost(raw.to_owned()))?;
        if first.eq_ignore_ascii_case(LOCAL_HOST) || rest.contains('/') {
            Self::parse_canonical(raw)
        } else {
            Self::github(raw)
        }
    }

    /// Public GitHub slugs retain their familiar spelling. Other hosts and
    /// the hosted GitHub owner named "local" require their qualifier.
    pub fn display_name(&self) -> &str {
        if self.host() == GITHUB_COM
            && !self
                .namespace()
                .is_some_and(|ns| ns.eq_ignore_ascii_case(LOCAL_HOST))
        {
            self.path()
        } else {
            self.as_str()
        }
    }

    /// Pre-multi-forge knowledge archive directory name (`github` on public
    /// `github.com`, `history` on all other hosts).
    pub fn archive_history_dir(&self) -> &'static str {
        if self.host() == GITHUB_COM {
            "github"
        } else {
            "history"
        }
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
        &self.0[..self.1]
    }

    pub fn path(&self) -> &str {
        &self.0[self.1 + 1..]
    }

    pub fn is_local(&self) -> bool {
        self.host() == LOCAL_HOST
    }

    /// Canonical `<host>/<path>` representation used in caches and logs.
    pub fn canonical(&self) -> String {
        self.as_str().to_ascii_lowercase()
    }

    /// Final path segment, e.g. `"blob-gateway-worker"` from
    /// `"org/storage/r2/blob-gateway-worker"`.
    pub fn leaf_name(&self) -> &str {
        self.path().rsplit('/').next().unwrap_or(self.path())
    }

    /// Everything before the final path segment, or `None` for single-segment
    /// local repository keys.
    pub fn namespace(&self) -> Option<&str> {
        self.path().rsplit_once('/').map(|(ns, _)| ns)
    }

    /// Collision-free, filesystem-safe slug for worktree and home directories.
    pub fn fs_slug(&self) -> String {
        let host = utf8_percent_encode(self.host(), SLUG_ENCODE_SET);
        let folded = self.path().to_ascii_lowercase();
        let path = utf8_percent_encode(&folded, SLUG_ENCODE_SET);
        let slug = format!("{host}__{path}");
        if slug.len() <= 120 {
            return slug;
        }
        // The delimiter is always encoded in an ordinary slug. Keep a readable
        // prefix plus 128 bits of SHA-256 for identities longer than 120 bytes.
        let hash = format!("{:x}", Sha256::digest(slug.as_bytes()));
        format!("{}~{}", &slug[..87], &hash[..32])
    }
}

impl fmt::Display for RepoKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

fn valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Parse user-supplied repository input (`owner/repo`, `<host>/<path>`, or
/// `local/<name>`) against the configured forge `hosts`.
///
/// Unlike `RepoKey::parse_identity`, this function is fail-closed:
/// - An explicit host (appearing in a `>= 3`-segment input or a host-like
///   head containing `.`, `:`, or `[`) MUST match one of `hosts`
///   (case-insensitive after host normalization). It never silently treats
///   `"group/sub/repo"` as `host = "group"`, and a single-label host in `hosts`
///   never shadows a 2-segment `owner/repo` when `github.com` is configured.
/// - When `allows_nested_paths` is `true`, `>= 2` path segments are allowed;
///   when `false`, `RepoKey::new`'s `< 2`-segment guard plus an explicit `> 2`
///   check ensure exact 2-segment paths.
/// - Bare 2-segment `owner/repo` resolves to `github.com` only if `github.com`
///   is configured in `hosts`.
/// - `local/<name>` resolves to a local repository key.
///
/// Note: `ForgeHosts::merge_repo`'s single-GitLab-host `!` shorthand and full
/// clone/web URL parsing in `perch-engine::repos` remain separate until Plan 6c.
pub fn parse_user_repo_input(raw: &str, hosts: &[HostSpec]) -> Result<RepoKey, RepoInputError> {
    let raw = raw.trim();
    let Some((first, rest)) = raw.split_once('/') else {
        return Err(RepoInputError::MissingPath(raw.to_owned()));
    };
    if first.is_empty() {
        return Err(RepoInputError::InvalidKey(RepoKeyError::InvalidHost(
            first.to_owned(),
        )));
    }
    if rest.starts_with('/') || rest.ends_with('/') {
        return Err(RepoInputError::InvalidKey(RepoKeyError::InvalidPath(
            rest.to_owned(),
        )));
    }
    if first.eq_ignore_ascii_case(LOCAL_HOST) {
        return Ok(RepoKey::local(rest)?);
    }

    if rest.contains('/') || first.contains(['.', ':', '[']) {
        if let Ok(norm_first) = RepoKey::normalize_host(first) {
            let mut matched = hosts.iter().filter(|spec| {
                RepoKey::normalize_host(&spec.host).map_or_else(
                    |_| spec.host.eq_ignore_ascii_case(first),
                    |h| h == norm_first,
                )
            });
            if let Some(first_spec) = matched.next() {
                let allows_nested =
                    first_spec.allows_nested_paths || matched.any(|spec| spec.allows_nested_paths);
                if !allows_nested {
                    // Validate path shape independently of the host so >2-segment
                    // rejections report NestedPathNotAllowed accurately.
                    let normalized = normalize_path(rest, "non-github.invalid")?;
                    if normalized.split('/').count() > 2 {
                        return Err(RepoInputError::NestedPathNotAllowed {
                            host: norm_first,
                            path: normalized,
                        });
                    }
                }
                let key = RepoKey::new(&norm_first, rest)?;
                return Ok(key);
            }
        }

        return Err(if first.contains(['.', ':', '[']) {
            RepoInputError::UnconfiguredHost(first.to_owned())
        } else {
            RepoInputError::HostRequired(raw.to_owned())
        });
    }

    let github_configured = hosts.iter().any(|spec| {
        RepoKey::normalize_host(&spec.host).map_or_else(
            |_| spec.host.eq_ignore_ascii_case(GITHUB_COM),
            |h| h == GITHUB_COM,
        )
    });
    if !github_configured {
        return Err(RepoInputError::UnconfiguredHost(GITHUB_COM.to_owned()));
    }
    Ok(RepoKey::github(raw)?)
}

fn normalize_path(raw: &str, host: &str) -> Result<String, RepoKeyError> {
    let invalid = || RepoKeyError::InvalidPath(raw.to_owned());
    // A local identity comes from the checkout's name, not a remote URL.
    // In particular "Notes.git" and "Notes" can be separate local roots.
    if host == LOCAL_HOST {
        if matches!(raw, "" | "." | "..")
            || raw
                .chars()
                .any(|c| matches!(c, '/' | '\\') || c.is_control())
        {
            return Err(invalid());
        }
        return Ok(raw.to_owned());
    }
    let path = raw.trim_matches('/');
    let path = if path
        .get(path.len().saturating_sub(4)..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".git"))
    {
        &path[..path.len() - 4]
    } else {
        path
    };
    // A second suffix would make normalization change again on a serde round trip.
    if path.to_ascii_lowercase().ends_with(".git") {
        return Err(invalid());
    }
    let mut count = 0;
    for segment in path.split('/') {
        if matches!(segment, "" | "." | "..")
            || segment.eq_ignore_ascii_case(".git")
            || segment
                .chars()
                .any(|c| matches!(c, '\\' | '?' | '#') || c.is_whitespace() || c.is_control())
        {
            return Err(invalid());
        }
        count += 1;
    }
    if match host {
        GITHUB_COM => count != 2,
        _ => count < 2,
    } {
        return Err(invalid());
    }
    Ok(path.to_owned())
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

/// Opaque forge-private handle used for remote mutations (edit, delete, react,
/// reply, resolve, subscribe). Never parsed outside the owning forge crate.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RemoteHandle(pub String);

impl RemoteHandle {
    pub fn new(handle: impl Into<String>) -> Self {
        Self(handle.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Display for RemoteHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Prefix for the `legacy_v0` handle envelope synthesized during v45 -> v46
/// SQLite migration strictly from pre-v46 `(github_id, node_id, remote_id)`
/// columns. Forge-neutral storage never interprets its contents; every forge
/// crate's handle decoder accepts it alongside its native format.
pub const LEGACY_HANDLE_V0_PREFIX: &str = "legacy_v0:";

/// Legacy handle fields preserved across the v45 -> v46 SQLite migration for
/// decoding by the owning forge crate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyHandleV0 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<String>,
}

/// Synthesize a `legacy_v0` [`RemoteHandle`] envelope strictly from pre-v46
/// `(github_id, node_id, remote_id)` columns. Returns `None` when all inputs
/// are absent or empty.
pub fn encode_legacy_v0(
    github_id: Option<&str>,
    node_id: Option<&str>,
    remote_id: Option<&str>,
) -> Option<RemoteHandle> {
    let clean = |s: Option<&str>| {
        s.map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let payload = LegacyHandleV0 {
        github_id: clean(github_id),
        node_id: clean(node_id),
        remote_id: clean(remote_id),
    };
    if payload.github_id.is_none() && payload.node_id.is_none() && payload.remote_id.is_none() {
        return None;
    }
    let json = serde_json::to_string(&payload).ok()?;
    Some(RemoteHandle::new(format!(
        "{LEGACY_HANDLE_V0_PREFIX}{json}"
    )))
}

/// Decode a `legacy_v0` [`RemoteHandle`] envelope if `handle` carries one.
pub fn decode_legacy_v0(handle: &RemoteHandle) -> Option<LegacyHandleV0> {
    let raw = handle.as_str().strip_prefix(LEGACY_HANDLE_V0_PREFIX)?;
    serde_json::from_str(raw).ok()
}

/// The same comment locations used by daemon commands and forge implementations.
pub use crate::discussion::CommentPlace as CommentKind;

/// Forge-neutral handle used to edit, delete, or react to a remote comment.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "RawCommentRef")]
pub struct CommentRef {
    pub subject: SubjectKey,
    pub discussion: Option<DiscussionHandle>,
    pub comment_id: RemoteId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<RemoteHandle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_id: Option<u64>,
    #[serde(serialize_with = "serialize_comment_kind")]
    pub kind: CommentKind,
}

// CommentRef predates the unified enum and uses snake case. The daemon's
// command frames use CommentPlace's original PascalCase spelling.
fn serialize_comment_kind<S: serde::Serializer>(
    kind: &CommentKind,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(match kind {
        CommentKind::Conversation => "conversation",
        CommentKind::Line => "inline_diff",
        CommentKind::FileComment => "file_comment",
        CommentKind::Review => "review_summary",
        CommentKind::PullRequestBody | CommentKind::IssueBody => "description",
    })
}

#[derive(Deserialize)]
struct RawCommentRef {
    subject: SubjectKey,
    discussion: Option<DiscussionHandle>,
    native_id: Option<u64>,
    discussion_id: Option<RemoteId>,
    comment_id: RemoteId,
    #[serde(default)]
    handle: Option<RemoteHandle>,
    kind: String,
}

impl TryFrom<RawCommentRef> for CommentRef {
    type Error = String;

    fn try_from(raw: RawCommentRef) -> Result<Self, Self::Error> {
        let kind = match raw.kind.as_str() {
            "conversation" => CommentKind::Conversation,
            "inline_diff" => CommentKind::Line,
            "file_comment" => CommentKind::FileComment,
            "review_summary" => CommentKind::Review,
            "description" => match raw.subject.kind {
                SubjectKind::PullRequest => CommentKind::PullRequestBody,
                SubjectKind::Issue => CommentKind::IssueBody,
            },
            unknown => return Err(format!("invalid comment kind {unknown:?}")),
        };
        let discussion = raw.discussion.or_else(|| {
            raw.discussion_id.map(|id| DiscussionHandle {
                subject: raw.subject.clone(),
                discussion_id: Some(id),
                handle: None,
                root_comment_id: None,
            })
        });
        if discussion
            .as_ref()
            .is_some_and(|d| d.subject != raw.subject)
        {
            return Err("comment and discussion belong to different subjects".into());
        }
        Ok(Self {
            subject: raw.subject,
            discussion,
            native_id: raw.native_id,
            comment_id: raw.comment_id,
            handle: raw.handle,
            kind,
        })
    }
}

/// Forge-neutral handle used to reply to or resolve a remote discussion thread.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DiscussionHandle {
    pub subject: SubjectKey,
    pub discussion_id: Option<RemoteId>,
    /// Opaque forge-private handle used by the owning forge to reply or resolve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<RemoteHandle>,
    /// Some providers address replies by the root comment's numeric database ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_comment_id: Option<u64>,
}

pub type DiscussionRef = DiscussionHandle;

/// How `perch-git` fetches a change request's head commit from the base remote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawChangeRefSpec")]
pub struct ChangeRefSpec {
    primary_ref: Option<String>,
    fallback_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_repo: Option<RepoKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_branch: Option<String>,
}

#[derive(Deserialize)]
struct RawChangeRefSpec {
    primary_ref: Option<String>,
    fallback_sha: String,
    source_repo: Option<RepoKey>,
    source_branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ChangeRefError {
    #[error("invalid change ref {0:?}: expected a full refs/ name")]
    InvalidRef(String),
    #[error("invalid change head SHA: expected a 40- or 64-digit hex object ID")]
    InvalidSha,
    #[error("a local-only repository cannot be the source of a forge change")]
    LocalSource,
    #[error("invalid fork branch {0:?}")]
    InvalidBranch(String),
    #[error("a fork source requires both its repository and branch")]
    IncompleteSource,
    #[error("invalid fork repository: {0}")]
    InvalidSource(#[from] RepoKeyError),
    #[error("fork repository {0} belongs to another forge host")]
    ForeignSource(RepoKey),
}

impl TryFrom<RawChangeRefSpec> for ChangeRefSpec {
    type Error = ChangeRefError;
    fn try_from(raw: RawChangeRefSpec) -> Result<Self, Self::Error> {
        let spec = Self::new(raw.primary_ref, raw.fallback_sha)?;
        match (raw.source_repo, raw.source_branch) {
            (Some(repo), Some(branch)) => spec.with_source(repo, branch),
            (None, None) => Ok(spec),
            _ => Err(ChangeRefError::IncompleteSource),
        }
    }
}

impl ChangeRefSpec {
    pub fn new(
        primary_ref: Option<String>,
        fallback_sha: impl Into<String>,
    ) -> Result<Self, ChangeRefError> {
        if let Some(name) = &primary_ref {
            if !valid_git_ref(name) {
                return Err(ChangeRefError::InvalidRef(name.clone()));
            }
        }
        let fallback_sha = fallback_sha.into();
        if !(fallback_sha.is_empty() && primary_ref.is_some())
            && !(matches!(fallback_sha.len(), 40 | 64)
                && fallback_sha.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(ChangeRefError::InvalidSha);
        }
        Ok(Self {
            primary_ref,
            fallback_sha,
            source_repo: None,
            source_branch: None,
        })
    }

    /// The remote's advertised ref, if it publishes one.
    pub fn primary_ref(&self) -> Option<&str> {
        self.primary_ref.as_deref()
    }
    pub fn fallback_sha(&self) -> &str {
        &self.fallback_sha
    }
    pub fn source_repo(&self) -> Option<&RepoKey> {
        self.source_repo.as_ref()
    }
    pub fn source_branch(&self) -> Option<&str> {
        self.source_branch.as_deref()
    }

    pub fn with_source(
        mut self,
        repo: RepoKey,
        branch: impl Into<String>,
    ) -> Result<Self, ChangeRefError> {
        if repo.is_local() {
            return Err(ChangeRefError::LocalSource);
        }
        let branch = branch.into();
        if branch.starts_with('-') || !valid_git_ref(&format!("refs/heads/{branch}")) {
            return Err(ChangeRefError::InvalidBranch(branch));
        }
        self.source_repo = Some(repo);
        self.source_branch = Some(branch);
        Ok(self)
    }

    pub fn github(number: u64, head_sha: impl Into<String>) -> Result<Self, ChangeRefError> {
        Self::new(Some(format!("refs/pull/{number}/head")), head_sha)
    }

    pub fn gitlab(iid: u64, head_sha: impl Into<String>) -> Result<Self, ChangeRefError> {
        Self::new(Some(format!("refs/merge-requests/{iid}/head")), head_sha)
    }

    pub fn bitbucket_datacenter(
        number: u64,
        head_sha: impl Into<String>,
    ) -> Result<Self, ChangeRefError> {
        Self::new(Some(format!("refs/pull-requests/{number}/from")), head_sha)
    }

    pub fn sha_only(head_sha: impl Into<String>) -> Result<Self, ChangeRefError> {
        Self::new(None, head_sha)
    }
}

fn valid_git_ref(name: &str) -> bool {
    name.starts_with("refs/")
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, ':' | '*' | '?' | '[' | '\\' | '~' | '^')
        })
        && name
            .split('/')
            .all(|s| !s.is_empty() && !s.starts_with('.') && !s.ends_with(".lock"))
}

/// Commit SHAs that anchor a change request's diff for inline comments.
///
/// GitHub requires only `head_sha`, while GitLab's Discussions API requires
/// `base_sha`, `start_sha`, and `head_sha` together.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    fn repository_wire_keys_accept_legacy_names_and_objects_and_write_canonical_strings() {
        let expected = RepoKey::github("Team/Project").unwrap();
        for legacy in [
            serde_json::json!("Team/Project"),
            serde_json::json!("GitHub.Com/Team/Project"),
            serde_json::json!({"host": "github.com", "path": "Team/Project"}),
        ] {
            let decoded: RepoKey = serde_json::from_value(legacy).unwrap();
            assert_eq!(decoded, expected);
            assert_eq!(decoded.as_str(), "github.com/Team/Project");
            assert_eq!(decoded.display_name(), "Team/Project");
            assert_eq!(
                serde_json::to_value(&decoded).unwrap(),
                "github.com/Team/Project"
            );
        }
        let foreign: RepoKey =
            serde_json::from_value(serde_json::json!("ghe.corp/Team/Project")).unwrap();
        assert_ne!(foreign, expected);
        for bad in ["x", "a//b", "ghe.corp/a/../c"] {
            assert!(serde_json::from_value::<RepoKey>(serde_json::json!(bad)).is_err());
        }
    }

    #[test]
    fn local_names_round_trip_without_remote_suffix_or_escape_aliases() {
        let mut keys = std::collections::HashSet::new();
        let mut slugs = std::collections::HashSet::new();
        for name in [
            "My Repo",
            "My Repo.git",
            "My%20Repo",
            "My#Repo",
            "My-Repo",
            ".git",
            "Équipe",
        ] {
            let key = RepoKey::local(name).unwrap();
            assert_eq!(key.path(), name);
            assert_eq!(
                RepoKey::parse_identity(&format!("Local/{name}")).unwrap(),
                key
            );
            let object = serde_json::json!({"host":"local", "path":name});
            assert_eq!(serde_json::from_value::<RepoKey>(object).unwrap(), key);
            let json = serde_json::to_string(&key).unwrap();
            assert_eq!(serde_json::from_str::<RepoKey>(&json).unwrap(), key);
            assert!(slugs.insert(key.fs_slug()));
            assert!(keys.insert(key));
        }
        for invalid in [
            "",
            ".",
            "..",
            "../notes",
            "/notes",
            "two/names",
            "a\\b",
            "a\0b",
        ] {
            assert!(RepoKey::local(invalid).is_err(), "{invalid:?}");
        }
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
        let sha = "a".repeat(40);
        assert_eq!(
            ChangeRefSpec::github(7, "").unwrap().primary_ref(),
            Some("refs/pull/7/head")
        );
        assert_eq!(
            ChangeRefSpec::gitlab(7, &sha).unwrap().primary_ref(),
            Some("refs/merge-requests/7/head")
        );
        assert_eq!(
            ChangeRefSpec::bitbucket_datacenter(7, &sha)
                .unwrap()
                .primary_ref(),
            Some("refs/pull-requests/7/from")
        );
        assert_eq!(ChangeRefSpec::sha_only(&sha).unwrap().primary_ref(), None);
    }

    #[test]
    fn forge_ids_validate_at_construction_and_decode() {
        let id: ForgeId = serde_json::from_value(serde_json::json!("Work-2.Default_Id")).unwrap();
        assert_eq!(id.as_str(), "work-2.default_id");
        assert_eq!(serde_json::to_value(id).unwrap(), "work-2.default_id");
        for raw in [
            "",
            "-no",
            "_work",
            ".dot",
            "with:colon",
            " work",
            "work\n",
            "é",
            "a/b",
        ] {
            assert!(ForgeId::new(raw).is_err(), "{raw:?}");
            assert!(serde_json::from_value::<ForgeId>(serde_json::json!(raw)).is_err());
        }
    }

    #[test]
    fn host_validation_normalizes_authorities_and_refuses_ambiguous_urls() {
        for (raw, expected) in [
            ("GITLAB", "gitlab"),
            ("EXAMPLE.test.:0080", "example.test:80"),
            ("127.0.0.1:42", "127.0.0.1:42"),
            ("[2001:0db8::1]:443", "[2001:db8::1]:443"),
        ] {
            assert_eq!(RepoKey::normalize_host(raw).unwrap(), expected);
        }
        for host in [
            ".",
            "git@corp",
            "https://host",
            "host;/",
            "-leading",
            "ends-",
            "two..dots",
            " host",
            "host ",
            "host:",
            "host:+1",
            "127.1",
            "0x7f000001",
            "999.0.0.1",
            "::1",
            "[::1]extra",
            "[::1]:0",
            "[::1]:65536",
        ] {
            assert!(RepoKey::normalize_host(host).is_err(), "{host:?}");
        }
    }

    #[test]
    fn repository_identity_folds_case_but_retains_display_and_disk_spelling() {
        use std::collections::{BTreeSet, HashSet};
        let key = RepoKey::parse_identity("GitLab/Group.Sub/App.GIT").unwrap();
        let lowercase = RepoKey::parse_canonical("gitlab/group.sub/app").unwrap();
        assert_eq!(key.canonical(), lowercase.canonical());
        assert_eq!(key.fs_slug(), lowercase.fs_slug());
        assert_eq!(key.display_name(), "gitlab/Group.Sub/App");
        assert_eq!(serde_json::to_value(&key).unwrap(), "gitlab/Group.Sub/App");
        assert_eq!(HashSet::from([key.clone(), lowercase.clone()]).len(), 1);
        assert_eq!(BTreeSet::from([key, lowercase]).len(), 1);
        assert_eq!(
            RepoKey::parse_identity("Owner.With.Dots/App")
                .unwrap()
                .display_name(),
            "Owner.With.Dots/App"
        );
        assert!(RepoKey::parse_identity("LOCAL/Notes").unwrap().is_local());
        let hosted = RepoKey::github("Local/Notes").unwrap();
        assert_eq!(
            RepoKey::parse_identity(hosted.display_name()).unwrap(),
            hosted
        );
        for (host, path) in [
            ("local", "a/b"),
            ("github.com", "org/team/repo"),
            ("forge", "a/b?"),
            ("forge", "a/#fragment"),
            ("forge", "a/.git"),
            ("forge", "a/.git/repo"),
            ("forge", "a/.."),
            ("bad:65536", "a/b"),
        ] {
            assert!(
                serde_json::from_value::<RepoKey>(serde_json::json!({"host": host, "path": path}))
                    .is_err(),
                "{host}/{path}"
            );
        }
    }

    #[test]
    fn long_slugs_are_bounded_and_distinguish_a_different_tail() {
        let long = format!("team/{}", "Nested_".repeat(100));
        let a = RepoKey::new("forge", &long).unwrap().fs_slug();
        let b = RepoKey::new("forge", &format!("{long}2"))
            .unwrap()
            .fs_slug();
        assert!(a.len() <= 120);
        assert_ne!(a, b);
        assert_eq!(
            a,
            RepoKey::new("FORGE", &long.to_ascii_lowercase())
                .unwrap()
                .fs_slug()
        );
    }

    #[test]
    fn refspec_validation_covers_git_names_sha_only_fetches_and_forks() {
        let sha = "AA".repeat(32);
        let repo = RepoKey::github("Fork/Project").unwrap();
        let valid = ChangeRefSpec::sha_only(&sha)
            .unwrap()
            .with_source(repo.clone(), "feature/topic")
            .unwrap();
        assert_eq!(valid.source_repo(), Some(&repo));
        assert_eq!(valid.source_branch(), Some("feature/topic"));
        assert_eq!(
            serde_json::from_value::<ChangeRefSpec>(serde_json::to_value(&valid).unwrap()).unwrap(),
            valid
        );
        for raw in ["", "abc", "-options", &"g".repeat(40)] {
            assert!(ChangeRefSpec::sha_only(raw).is_err(), "{raw:?}");
        }
        for raw in [
            "-refs/x",
            "main",
            "refs/",
            "refs/a:b",
            "refs/foo..bar",
            "refs/x.lock",
            "refs/a*b",
            "refs/heads/a b",
            "refs/a//b",
            "refs/x@{2}",
            "refs/.hidden",
        ] {
            assert!(
                serde_json::from_value::<ChangeRefSpec>(
                    serde_json::json!({"primary_ref": raw, "fallback_sha": sha})
                )
                .is_err(),
                "{raw:?}"
            );
        }
        assert!(ChangeRefSpec::sha_only(&sha)
            .unwrap()
            .with_source(repo, "-force")
            .is_err());
        assert_eq!(
            ChangeRefSpec::sha_only(&sha)
                .unwrap()
                .with_source(RepoKey::local("notes").unwrap(), "main"),
            Err(ChangeRefError::LocalSource)
        );
        assert!(serde_json::from_value::<ChangeRefSpec>(serde_json::json!({"fallback_sha": sha, "source_repo": {"host":"local", "path":"notes"}, "source_branch":"main"})).is_err());
        assert!(serde_json::from_value::<ChangeRefSpec>(
            serde_json::json!({"primary_ref": null, "fallback_sha":sha, "source_branch":"main"})
        )
        .is_err());
    }

    #[test]
    fn old_comment_reference_acquires_its_subject_and_new_threads_cannot_cross_subjects() {
        let subject = SubjectKey::new(
            RepoKey::github("octo/perch").unwrap(),
            SubjectKind::PullRequest,
            9,
        );
        let value = serde_json::json!({"subject":subject,"discussion_id":"opaque:disc:12","comment_id":"opaque:comment:15","kind":"inline_diff"});
        let decoded: CommentRef = serde_json::from_value(value).unwrap();
        let thread = decoded.discussion.as_ref().unwrap();
        assert_eq!(thread.subject, subject);
        assert_eq!(
            thread.discussion_id.as_ref().unwrap().as_str(),
            "opaque:disc:12"
        );
        assert_eq!(decoded.native_id, None);
        let mut encoded = serde_json::to_value(decoded).unwrap();
        encoded["discussion"]["subject"]["number"] = 10.into();
        assert!(serde_json::from_value::<CommentRef>(encoded).is_err());
    }

    #[test]
    fn canonical_ids_round_trip_through_json() {
        let repo = RepoKey::new("gitlab.example.com", "a/b/c").unwrap();
        let subject = SubjectKey::new(repo, SubjectKind::PullRequest, 9);
        let comment = CommentRef {
            subject: subject.clone(),
            discussion: Some(DiscussionHandle {
                subject: subject.clone(),
                discussion_id: Some(RemoteId::new("opaque:disc:deadbeef")),
                handle: Some(RemoteHandle::new("opaque:disc:deadbeef")),
                root_comment_id: None,
            }),
            native_id: Some(101),
            comment_id: RemoteId::new("opaque:note:101"),
            handle: Some(RemoteHandle::new("opaque:note:101")),
            kind: CommentKind::Line,
        };
        let encoded = serde_json::to_string(&comment).unwrap();
        assert_eq!(
            serde_json::to_value(&comment).unwrap()["kind"],
            "inline_diff"
        );
        let decoded: CommentRef = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, comment);
    }

    #[test]
    fn legacy_v0_handle_envelope_round_trips() {
        assert_eq!(encode_legacy_v0(None, Some("  "), None), None);
        let handle = encode_legacy_v0(Some("42"), Some("NODE_42"), Some("opaque:42")).unwrap();
        assert!(handle.as_str().starts_with(LEGACY_HANDLE_V0_PREFIX));
        let decoded = decode_legacy_v0(&handle).unwrap();
        assert_eq!(decoded.github_id.as_deref(), Some("42"));
        assert_eq!(decoded.node_id.as_deref(), Some("NODE_42"));
        assert_eq!(decoded.remote_id.as_deref(), Some("opaque:42"));
        assert_eq!(decode_legacy_v0(&RemoteHandle::new("raw-handle")), None);
    }

    #[test]
    fn mixed_case_repo_key_round_trips_preserving_path_casing_and_case_insensitive_eq() {
        use std::collections::HashSet;

        let mixed = RepoKey::new("GitLab.Example.COM", "Org/SubGroup/MyRepo").unwrap();
        let lower = RepoKey::new("gitlab.example.com", "org/subgroup/myrepo").unwrap();

        assert_eq!(
            format!("{mixed:?}"),
            r#"RepoKey("gitlab.example.com/Org/SubGroup/MyRepo")"#
        );

        let json = serde_json::to_string(&mixed).unwrap();
        assert_eq!(json, r#""gitlab.example.com/Org/SubGroup/MyRepo""#);

        let decoded: RepoKey = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.as_str(), "gitlab.example.com/Org/SubGroup/MyRepo");
        assert_eq!(decoded.host(), "gitlab.example.com");
        assert_eq!(decoded.path(), "Org/SubGroup/MyRepo");
        assert_eq!(
            decoded.canonical(),
            "gitlab.example.com/org/subgroup/myrepo"
        );

        assert_eq!(decoded, mixed);
        assert_eq!(decoded, lower);
        assert_eq!(HashSet::from([mixed, decoded, lower]).len(), 1);

        // Stored slash offset slicing on ported, IPv6, local, and Parts-deserialized keys.
        let ported = RepoKey::parse_identity("Lab.Example:8443/Team/Sub/Widget").unwrap();
        assert_eq!(ported.host(), "lab.example:8443");
        assert_eq!(ported.path(), "Team/Sub/Widget");

        let from_parts: RepoKey = serde_json::from_value(serde_json::json!({
            "host": "Lab.Example:8443",
            "path": "Team/Sub/Widget"
        }))
        .unwrap();
        assert_eq!(from_parts, ported);
        assert_eq!(from_parts.host(), "lab.example:8443");
        assert_eq!(from_parts.path(), "Team/Sub/Widget");

        let ipv6 = RepoKey::new("[::1]:8080", "Owner/App").unwrap();
        assert_eq!(ipv6.host(), "[::1]:8080");
        assert_eq!(ipv6.path(), "Owner/App");

        let local = RepoKey::local("Notes").unwrap();
        assert_eq!(local.host(), "local");
        assert_eq!(local.path(), "Notes");
    }

    #[test]
    fn parse_user_repo_input_is_fail_closed_and_respects_host_nesting() {
        let hosts = vec![
            HostSpec::from_kind(GITHUB_COM, ForgeKind::GitHub),
            HostSpec::from_kind("ghe.example", ForgeKind::GitHub),
            HostSpec::from_kind("gitlab.example.com", ForgeKind::GitLab),
            HostSpec::from_kind("gitlab", ForgeKind::GitLab),
            HostSpec::from_kind("lab.example:8443", ForgeKind::GitLab),
            HostSpec::from_kind("bitbucket.org", ForgeKind::BitbucketCloud),
        ];

        // GitHub 2-segment shorthand and explicit host, preserving mixed case.
        let gh_short = parse_user_repo_input("  Owner/Repo.git  ", &hosts).unwrap();
        assert_eq!(gh_short.as_str(), "github.com/Owner/Repo");
        assert_eq!(gh_short.display_name(), "Owner/Repo");

        // Single-label configured host (`gitlab`) must not shadow bare `gitlab/app`.
        let gh_named_gitlab = parse_user_repo_input("gitlab/App", &hosts).unwrap();
        assert_eq!(gh_named_gitlab.as_str(), "github.com/gitlab/App");
        let single_label_nested = parse_user_repo_input("gitlab/team/App", &hosts).unwrap();
        assert_eq!(single_label_nested.as_str(), "gitlab/team/App");

        let gh_explicit = parse_user_repo_input("GitHub.Com/Owner/Repo", &hosts).unwrap();
        assert_eq!(gh_explicit, gh_short);
        assert_eq!(gh_explicit.as_str(), "github.com/Owner/Repo");

        // GitLab nested subgroups, ported host, and 2-segment project paths.
        let gl_nested = parse_user_repo_input("GitLab.Example.Com/Group/Sub/Repo", &hosts).unwrap();
        assert_eq!(gl_nested.as_str(), "gitlab.example.com/Group/Sub/Repo");
        assert_eq!(gl_nested.host(), "gitlab.example.com");
        assert_eq!(gl_nested.path(), "Group/Sub/Repo");

        let gl_ported = parse_user_repo_input("Lab.Example:8443/Team/Sub/Widget", &hosts).unwrap();
        assert_eq!(gl_ported.host(), "lab.example:8443");
        assert_eq!(gl_ported.path(), "Team/Sub/Widget");

        let gl_two = parse_user_repo_input("gitlab.example.com/Group/Repo", &hosts).unwrap();
        assert_eq!(gl_two.as_str(), "gitlab.example.com/Group/Repo");

        // GHE and Bitbucket allow 2 segments, reject >= 3 segments.
        let ghe = parse_user_repo_input("GHE.Example/Team/App", &hosts).unwrap();
        assert_eq!(ghe.as_str(), "ghe.example/Team/App");
        assert!(matches!(
            parse_user_repo_input("ghe.example/Team/Sub/App", &hosts),
            Err(RepoInputError::NestedPathNotAllowed { ref host, .. }) if host == "ghe.example"
        ));
        assert!(matches!(
            parse_user_repo_input("bitbucket.org/ws/sub/repo", &hosts),
            Err(RepoInputError::NestedPathNotAllowed { ref host, .. }) if host == "bitbucket.org"
        ));
        assert!(matches!(
            parse_user_repo_input("github.com/owner/sub/repo", &hosts),
            Err(RepoInputError::NestedPathNotAllowed { ref host, .. }) if host == "github.com"
        ));

        // Local repositories.
        let local = parse_user_repo_input("Local/Notes", &hosts).unwrap();
        assert!(local.is_local());
        assert_eq!(local.path(), "Notes");
        assert!(parse_user_repo_input("local/a/b", &hosts).is_err());

        // Fail-closed: never treat an unconfigured 3-segment prefix as a host!
        assert_eq!(
            parse_user_repo_input("group/sub/repo", &hosts),
            Err(RepoInputError::HostRequired("group/sub/repo".into()))
        );
        assert_eq!(
            parse_user_repo_input("unknown.example/owner/repo", &hosts),
            Err(RepoInputError::UnconfiguredHost("unknown.example".into()))
        );
        assert_eq!(
            parse_user_repo_input("unknown.example/repo", &hosts),
            Err(RepoInputError::UnconfiguredHost("unknown.example".into()))
        );
        assert_eq!(
            parse_user_repo_input("[::1]:8080/owner/repo", &hosts),
            Err(RepoInputError::UnconfiguredHost("[::1]:8080".into()))
        );

        // Bare owner/repo fails closed when github.com is not configured.
        let gitlab_only = vec![HostSpec::from_kind("gitlab.example.com", ForgeKind::GitLab)];
        assert_eq!(
            parse_user_repo_input("owner/repo", &gitlab_only),
            Err(RepoInputError::UnconfiguredHost(GITHUB_COM.into()))
        );
        assert_eq!(
            parse_user_repo_input("owner/repo", &[]),
            Err(RepoInputError::UnconfiguredHost(GITHUB_COM.into()))
        );

        // Invalid paths / missing segments.
        for bad in [
            "",
            "   ",
            "just-one-segment",
            "/leading/slash",
            "github.com/",
            "github.com/only-owner",
            "github.com/Owner/Repo/",
            "github.com//Owner/Repo",
            "gitlab.example.com/only-group",
            "gitlab.example.com/a/../b",
            "gitlab.example.com/a/.git/b",
            "Owner/Bad Repo",
        ] {
            assert!(parse_user_repo_input(bad, &hosts).is_err(), "{bad:?}");
        }

        let selectable: Vec<_> = ForgeKind::ALL
            .iter()
            .copied()
            .filter(|k| k.is_selectable())
            .collect();
        assert_eq!(selectable, ForgeKind::SELECTABLE);
    }
}
