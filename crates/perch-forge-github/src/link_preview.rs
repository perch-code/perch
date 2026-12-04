//! Lightweight previews of GitHub URLs for hover cards: issues, pull
//! requests, commits, discussions, releases, blobs and repositories.
//!
//! One GraphQL query answers for any supported GitHub URL. An `/issues/N`
//! link that actually names a pull request resolves to a pull request in
//! the same round trip via `issueOrPullRequest`.

use jiff::Timestamp;
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};

use crate::items::Label;
use crate::model::SubjectState;

/// Default number of code lines shown in a hover preview snippet.
pub const PREVIEW_CODE_LINES: usize = 10;

/// Maximum length of a preview body excerpt, in characters.
pub const EXCERPT_CHARS: usize = 180;

/// A GitHub URL parsed into the resource it names.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GitHubLink {
    /// An issue or pull request (`owner/repo#number`). GitHub numbers
    /// both in one space, so `/issues/N` may resolve to a pull request.
    Subject { repo: String, number: u64 },
    /// A commit on GitHub (`/commit/<sha>` or `/pull/N/commits/<sha>`).
    Commit { repo: String, sha: String },
    /// A GitHub Discussion (`/discussions/<number>`).
    Discussion { repo: String, number: u64 },
    /// A tagged release (`/releases/tag/<tag>`).
    Release { repo: String, tag: String },
    /// A file blob (`/blob/<rev>/<path>` with optional `#L10` / `#L10-L20`).
    Blob {
        repo: String,
        rev: String,
        path: String,
        line: Option<usize>,
        end_line: Option<usize>,
    },
    /// A repository root (`/owner/repo`).
    Repository { repo: String },
}

impl GitHubLink {
    /// Canonical cache key for this link, case-folded on repository and SHA.
    pub fn cache_key(&self) -> String {
        match self {
            GitHubLink::Subject { repo, number } => {
                format!("subject:{}#{number}", repo.to_ascii_lowercase())
            }
            GitHubLink::Commit { repo, sha } => {
                format!(
                    "commit:{}@{}",
                    repo.to_ascii_lowercase(),
                    sha.to_ascii_lowercase()
                )
            }
            GitHubLink::Discussion { repo, number } => {
                format!("discussion:{}#{number}", repo.to_ascii_lowercase())
            }
            GitHubLink::Release { repo, tag } => {
                format!("release:{}@{tag}", repo.to_ascii_lowercase())
            }
            GitHubLink::Blob {
                repo,
                rev,
                path,
                line,
                end_line,
            } => format!(
                "blob:{}@{rev}:{path}:{:?}:{:?}",
                repo.to_ascii_lowercase(),
                line,
                end_line
            ),
            GitHubLink::Repository { repo } => {
                format!("repo:{}", repo.to_ascii_lowercase())
            }
        }
    }

    /// The `owner/repo` string for this link.
    pub fn repo(&self) -> &str {
        match self {
            GitHubLink::Subject { repo, .. }
            | GitHubLink::Commit { repo, .. }
            | GitHubLink::Discussion { repo, .. }
            | GitHubLink::Release { repo, .. }
            | GitHubLink::Blob { repo, .. }
            | GitHubLink::Repository { repo } => repo,
        }
    }

    /// Short header label shown while loading (e.g. `slatedb/slatedb #2245`).
    pub fn header_label(&self) -> String {
        match self {
            GitHubLink::Subject { repo, number } | GitHubLink::Discussion { repo, number } => {
                format!("{repo} #{number}")
            }
            GitHubLink::Commit { repo, sha } => {
                let short = &sha[..sha.len().min(7)];
                format!("{repo}@{short}")
            }
            GitHubLink::Release { repo, tag } => format!("{repo} · {tag}"),
            GitHubLink::Blob {
                repo,
                path,
                line,
                end_line,
                ..
            } => match (line, end_line) {
                (Some(s), Some(e)) if e > s => format!("{repo} · {path}:{s}-{e}"),
                (Some(s), _) => format!("{repo} · {path}:{s}"),
                (None, _) => format!("{repo} · {path}"),
            },
            GitHubLink::Repository { repo } => repo.clone(),
        }
    }
}

/// What a hover preview card displays for a GitHub link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitHubPreview {
    Issue {
        repo: String,
        number: u64,
        title: String,
        state: SubjectState,
        author_login: String,
        author_avatar_url: String,
        created_at: Option<Timestamp>,
        closed_at: Option<Timestamp>,
        body_excerpt: String,
        labels: Vec<Label>,
        comments: u32,
    },
    PullRequest {
        repo: String,
        number: u64,
        title: String,
        state: SubjectState,
        author_login: String,
        author_avatar_url: String,
        created_at: Option<Timestamp>,
        merged_at: Option<Timestamp>,
        closed_at: Option<Timestamp>,
        body_excerpt: String,
        labels: Vec<Label>,
        additions: u32,
        deletions: u32,
        changed_files: u32,
        comments: u32,
        head_ref: String,
        base_ref: String,
    },
    Commit {
        repo: String,
        sha: String,
        short_sha: String,
        subject: String,
        body_excerpt: String,
        author_login: String,
        author_name: String,
        author_avatar_url: String,
        committed_at: Option<Timestamp>,
        additions: Option<u32>,
        deletions: Option<u32>,
        changed_files: Option<u32>,
    },
    Discussion {
        repo: String,
        number: u64,
        title: String,
        category: String,
        answered: bool,
        author_login: String,
        author_avatar_url: String,
        created_at: Option<Timestamp>,
        body_excerpt: String,
        comments: u32,
    },
    Release {
        repo: String,
        tag: String,
        name: String,
        prerelease: bool,
        draft: bool,
        author_login: String,
        author_avatar_url: String,
        published_at: Option<Timestamp>,
        body_excerpt: String,
    },
    Repository {
        repo: String,
        description: String,
        language: Option<(String, Option<String>)>,
        stars: u32,
        is_private: bool,
        is_archived: bool,
    },
    Blob {
        repo: String,
        rev: String,
        path: String,
        start_line: usize,
        focus_start: Option<usize>,
        focus_end: Option<usize>,
        lines: Vec<String>,
        total_lines: usize,
        binary: bool,
    },
}

impl GitHubPreview {
    /// The author avatar URL to prefetch, if any.
    pub fn avatar_url(&self) -> Option<&str> {
        let url = match self {
            GitHubPreview::Issue {
                author_avatar_url, ..
            }
            | GitHubPreview::PullRequest {
                author_avatar_url, ..
            }
            | GitHubPreview::Commit {
                author_avatar_url, ..
            }
            | GitHubPreview::Discussion {
                author_avatar_url, ..
            }
            | GitHubPreview::Release {
                author_avatar_url, ..
            } => author_avatar_url.as_str(),
            GitHubPreview::Repository { .. } | GitHubPreview::Blob { .. } => return None,
        };
        (!url.is_empty()).then_some(url)
    }
}

/// Top-level GitHub paths that are never repository owners.
fn is_reserved_owner(segment: &str) -> bool {
    matches!(
        segment.to_ascii_lowercase().as_str(),
        "about"
            | "account"
            | "apps"
            | "codespaces"
            | "collections"
            | "contact"
            | "copilot"
            | "customer-stories"
            | "enterprise"
            | "events"
            | "explore"
            | "features"
            | "gist"
            | "issues"
            | "login"
            | "logout"
            | "marketplace"
            | "new"
            | "notifications"
            | "organizations"
            | "orgs"
            | "pricing"
            | "pulls"
            | "readme"
            | "search"
            | "security"
            | "sessions"
            | "settings"
            | "signup"
            | "site"
            | "sponsors"
            | "stars"
            | "team"
            | "topics"
            | "trending"
            | "users"
            | "watching"
    )
}

fn is_sha(text: &str) -> bool {
    (7..=40).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn positive_u64(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|n| *n > 0)
}

fn positive_usize(text: &str) -> Option<usize> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|n| *n > 0)
}

/// Parse a GitHub blob line fragment like `L17`, `L17-L22`, `L17C5-L22C3`.
fn parse_line_fragment(fragment: &str) -> (Option<usize>, Option<usize>) {
    let Some(rest) = fragment.strip_prefix('L') else {
        return (None, None);
    };
    let one = |part: &str| -> Option<usize> {
        let digits = part.split_once('C').map_or(part, |(line, _)| line);
        positive_usize(digits)
    };
    match rest.split_once('-') {
        Some((start, end)) => {
            let Some(s) = one(start) else {
                return (None, None);
            };
            let e = one(end.strip_prefix('L').unwrap_or(end));
            (Some(s), e.filter(|&e| e >= s))
        }
        None => (one(rest), None),
    }
}

/// Parse a URL on `github.com` or any configured enterprise `hosts` into
/// a [`GitHubLink`]. Returns `None` for non-GitHub URLs or unsupported
/// paths (such as `/actions` or `/settings`).
pub fn parse(url: &str, hosts: &[String]) -> Option<GitHubLink> {
    let text = url.trim();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let rest = ["https://", "http://"]
        .iter()
        .find_map(|scheme| lower.starts_with(scheme).then(|| &text[scheme.len()..]))
        .unwrap_or(text);
    let (host, path_and_more) = rest.split_once('/')?;
    let host = perch_core::RepoKey::normalize_host(host).ok()?;
    let host = if host == "www.github.com" {
        "github.com"
    } else {
        host.as_str()
    };
    let known = host == "github.com" || hosts.iter().any(|h| h.eq_ignore_ascii_case(host));
    if !known {
        return None;
    }

    let (without_frag, fragment) = match path_and_more.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (path_and_more, None),
    };
    let path = without_frag.split('?').next().unwrap_or_default();
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let owner = parts[0];
    let name = parts[1];
    if owner.contains(char::is_whitespace) || name.contains(char::is_whitespace) {
        return None;
    }
    let repo = crate::wire::repo_key(host, &format!("{owner}/{name}"))
        .ok()?
        .legacy_full_name();

    match parts.as_slice() {
        [_, _] if !is_reserved_owner(owner) => Some(GitHubLink::Repository { repo }),
        [_, _, "pull" | "pulls", num, "commits", sha, ..]
            if positive_u64(num).is_some() && is_sha(sha) =>
        {
            Some(GitHubLink::Commit {
                repo,
                sha: sha.to_ascii_lowercase(),
            })
        }
        [_, _, "pull" | "pulls" | "issues", num, ..] => {
            let number = positive_u64(num)?;
            Some(GitHubLink::Subject { repo, number })
        }
        [_, _, "commit", sha, ..] if is_sha(sha) => Some(GitHubLink::Commit {
            repo,
            sha: sha.to_ascii_lowercase(),
        }),
        [_, _, "discussions", num, ..] => {
            let number = positive_u64(num)?;
            Some(GitHubLink::Discussion { repo, number })
        }
        [_, _, "releases", "tag", tag_parts @ ..] if !tag_parts.is_empty() => {
            let raw = tag_parts.join("/");
            let tag = percent_decode_str(&raw).decode_utf8_lossy().into_owned();
            Some(GitHubLink::Release { repo, tag })
        }
        [_, _, "blob", rev, file_parts @ ..] if !file_parts.is_empty() => {
            let raw_path = file_parts.join("/");
            let file_path = percent_decode_str(&raw_path)
                .decode_utf8_lossy()
                .into_owned();
            let rev = percent_decode_str(rev).decode_utf8_lossy().into_owned();
            let (line, end_line) = fragment.map_or((None, None), parse_line_fragment);
            Some(GitHubLink::Blob {
                repo,
                rev,
                path: file_path,
                line,
                end_line,
            })
        }
        _ => None,
    }
}

/// Slice a compact window of lines from `text` around `line..=end_line`
/// (1-based), returning `(start_line, focus_start, focus_end, lines, total_lines)`.
pub fn slice_lines(
    text: &str,
    line: Option<usize>,
    end_line: Option<usize>,
    max_lines: usize,
) -> (usize, Option<usize>, Option<usize>, Vec<String>, usize) {
    let all: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    // Ignore a lone trailing empty line from a final newline.
    let total = if all.len() > 1 && all.last() == Some(&"") {
        all.len() - 1
    } else if all.len() == 1 && all[0].is_empty() {
        0
    } else {
        all.len()
    };
    if total == 0 || max_lines == 0 {
        return (1, None, None, Vec::new(), 0);
    }
    let all = &all[..total];
    match line {
        Some(target) => {
            let focus_start = target.clamp(1, total);
            let focus_end = end_line.unwrap_or(focus_start).clamp(focus_start, total);
            let span = focus_end - focus_start + 1;
            let context_before = if span >= max_lines {
                0
            } else if span > 1 {
                1
            } else {
                2
            };
            let start_line = focus_start.saturating_sub(context_before).max(1);
            let end = (start_line + max_lines - 1).min(total);
            // If we hit the bottom of the file, pull start_line up to fill context.
            let start_line = if end == total && end - start_line + 1 < max_lines {
                total.saturating_sub(max_lines - 1).max(1)
            } else {
                start_line
            };
            let lines = all[start_line - 1..end]
                .iter()
                .map(|s| (*s).to_string())
                .collect();
            (start_line, Some(focus_start), Some(focus_end), lines, total)
        }
        None => {
            let end = max_lines.min(total);
            let lines = all[..end].iter().map(|s| (*s).to_string()).collect();
            (1, None, None, lines, total)
        }
    }
}

/// Produce a clean single-paragraph excerpt from plain or markdown text,
/// stripping HTML comments and collapsing whitespace.
pub fn excerpt(text: &str, max_chars: usize) -> String {
    // Strip HTML comments (commonly found in PR templates).
    let mut cleaned = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        cleaned.push_str(&rest[..start]);
        match rest[start + 4..].find("-->") {
            Some(end) => rest = &rest[start + 4 + end + 3..],
            None => {
                rest = "";
                break;
            }
        }
    }
    cleaned.push_str(rest);

    let mut out = String::new();
    let mut prev_space = true;
    let mut chars = 0usize;
    let mut truncated = false;
    for ch in cleaned.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                chars += 1;
                prev_space = true;
            }
        } else {
            if chars >= max_chars {
                truncated = true;
                break;
            }
            out.push(ch);
            chars += 1;
            prev_space = false;
        }
    }
    let trimmed = out.trim_end();
    if !truncated {
        return trimmed.to_string();
    }
    // Back off to the last word boundary only when we stopped mid-word.
    let cut = if prev_space {
        trimmed
    } else {
        match trimmed.rfind(' ') {
            Some(pos) if pos > trimmed.len() / 2 => &trimmed[..pos],
            _ => trimmed,
        }
    };
    let cut = cut.trim_end_matches(['.', ',', ';', ':', '-', ' ']);
    format!("{cut}\u{2026}")
}

// ---------------------------------------------------------------------
// GraphQL queries & response decoding
// ---------------------------------------------------------------------

pub(crate) const SUBJECT_QUERY: &str = r#"
query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    nameWithOwner
    issueOrPullRequest(number: $number) {
      __typename
      ... on Issue {
        number
        title
        state
        stateReason
        bodyText
        createdAt
        closedAt
        author { login avatarUrl }
        labels(first: 6) { nodes { name color } }
        comments { totalCount }
      }
      ... on PullRequest {
        number
        title
        state
        isDraft
        bodyText
        createdAt
        mergedAt
        closedAt
        additions
        deletions
        changedFiles
        headRefName
        baseRefName
        author { login avatarUrl }
        labels(first: 6) { nodes { name color } }
        comments { totalCount }
      }
    }
  }
}
"#;

pub(crate) const COMMIT_QUERY: &str = r#"
query($owner: String!, $name: String!, $expression: String!) {
  repository(owner: $owner, name: $name) {
    nameWithOwner
    object(expression: $expression) {
      ... on Commit {
        oid
        abbreviatedOid
        messageHeadline
        messageBody
        committedDate
        additions
        deletions
        changedFilesIfAvailable
        author {
          name
          user { login avatarUrl }
        }
      }
    }
  }
}
"#;

pub(crate) const DISCUSSION_QUERY: &str = r#"
query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    nameWithOwner
    discussion(number: $number) {
      number
      title
      bodyText
      createdAt
      isAnswered
      category { name }
      author { login avatarUrl }
      comments { totalCount }
    }
  }
}
"#;

pub(crate) const RELEASE_QUERY: &str = r#"
query($owner: String!, $name: String!, $tag: String!) {
  repository(owner: $owner, name: $name) {
    nameWithOwner
    release(tagName: $tag) {
      tagName
      name
      isPrerelease
      isDraft
      publishedAt
      description
      author { login avatarUrl }
    }
  }
}
"#;

pub(crate) const REPOSITORY_QUERY: &str = r#"
query($owner: String!, $name: String!) {
  repository(owner: $owner, name: $name) {
    nameWithOwner
    description
    stargazerCount
    isPrivate
    isArchived
    primaryLanguage { name color }
  }
}
"#;

#[derive(Debug, Deserialize)]
struct ActorNode {
    #[serde(default)]
    login: String,
    #[serde(default, rename = "avatarUrl")]
    avatar_url: String,
}

#[derive(Debug, Deserialize)]
struct LabelNodes {
    #[serde(default)]
    nodes: Vec<Option<Label>>,
}

#[derive(Debug, Deserialize)]
struct CountNode {
    #[serde(default, rename = "totalCount")]
    total_count: u32,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SubjectData {
    repository: Option<SubjectRepository>,
}

#[derive(Debug, Deserialize)]
struct SubjectRepository {
    #[serde(default, rename = "nameWithOwner")]
    name_with_owner: String,
    #[serde(rename = "issueOrPullRequest")]
    item: Option<SubjectItem>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "__typename")]
enum SubjectItem {
    Issue {
        number: u64,
        #[serde(default)]
        title: String,
        #[serde(default)]
        state: String,
        #[serde(default, rename = "stateReason")]
        state_reason: Option<String>,
        #[serde(default, rename = "bodyText")]
        body_text: String,
        #[serde(default, rename = "createdAt")]
        created_at: Option<Timestamp>,
        #[serde(default, rename = "closedAt")]
        closed_at: Option<Timestamp>,
        #[serde(default)]
        author: Option<ActorNode>,
        #[serde(default)]
        labels: Option<LabelNodes>,
        #[serde(default)]
        comments: Option<CountNode>,
    },
    PullRequest {
        number: u64,
        #[serde(default)]
        title: String,
        #[serde(default)]
        state: String,
        #[serde(default, rename = "isDraft")]
        is_draft: bool,
        #[serde(default, rename = "bodyText")]
        body_text: String,
        #[serde(default, rename = "createdAt")]
        created_at: Option<Timestamp>,
        #[serde(default, rename = "mergedAt")]
        merged_at: Option<Timestamp>,
        #[serde(default, rename = "closedAt")]
        closed_at: Option<Timestamp>,
        #[serde(default)]
        additions: u32,
        #[serde(default)]
        deletions: u32,
        #[serde(default, rename = "changedFiles")]
        changed_files: u32,
        #[serde(default, rename = "headRefName")]
        head_ref_name: String,
        #[serde(default, rename = "baseRefName")]
        base_ref_name: String,
        #[serde(default)]
        author: Option<ActorNode>,
        #[serde(default)]
        labels: Option<LabelNodes>,
        #[serde(default)]
        comments: Option<CountNode>,
    },
}

fn preview_repo(requested: &perch_core::RepoKey, returned_path: &str) -> Option<String> {
    if returned_path.is_empty() {
        Some(requested.legacy_full_name())
    } else {
        Some(
            crate::wire::repo_key(requested.host(), returned_path)
                .ok()?
                .legacy_full_name(),
        )
    }
}

impl SubjectData {
    pub(crate) fn into_preview(self, fallback_repo: &perch_core::RepoKey) -> Option<GitHubPreview> {
        let repo_node = self.repository?;
        let repo = preview_repo(fallback_repo, &repo_node.name_with_owner)?;
        match repo_node.item? {
            SubjectItem::Issue {
                number,
                title,
                state,
                state_reason,
                body_text,
                created_at,
                closed_at,
                author,
                labels,
                comments,
            } => {
                let state = if state.eq_ignore_ascii_case("open") {
                    SubjectState::IssueOpen
                } else if state_reason.as_deref().is_some_and(|r| {
                    r.eq_ignore_ascii_case("not_planned") || r.eq_ignore_ascii_case("duplicate")
                }) {
                    SubjectState::IssueNotPlanned
                } else {
                    SubjectState::IssueClosed
                };
                let (author_login, author_avatar_url) =
                    author.map(|a| (a.login, a.avatar_url)).unwrap_or_default();
                let labels = labels
                    .map(|l| l.nodes.into_iter().flatten().collect())
                    .unwrap_or_default();
                Some(GitHubPreview::Issue {
                    repo,
                    number,
                    title,
                    state,
                    author_login,
                    author_avatar_url,
                    created_at,
                    closed_at,
                    body_excerpt: excerpt(&body_text, EXCERPT_CHARS),
                    labels,
                    comments: comments.map_or(0, |c| c.total_count),
                })
            }
            SubjectItem::PullRequest {
                number,
                title,
                state,
                is_draft,
                body_text,
                created_at,
                merged_at,
                closed_at,
                additions,
                deletions,
                changed_files,
                head_ref_name,
                base_ref_name,
                author,
                labels,
                comments,
            } => {
                let state = if state.eq_ignore_ascii_case("merged") || merged_at.is_some() {
                    SubjectState::PrMerged
                } else if state.eq_ignore_ascii_case("closed") {
                    SubjectState::PrClosed
                } else if is_draft {
                    SubjectState::PrDraft
                } else {
                    SubjectState::PrOpen
                };
                let (author_login, author_avatar_url) =
                    author.map(|a| (a.login, a.avatar_url)).unwrap_or_default();
                let labels = labels
                    .map(|l| l.nodes.into_iter().flatten().collect())
                    .unwrap_or_default();
                Some(GitHubPreview::PullRequest {
                    repo,
                    number,
                    title,
                    state,
                    author_login,
                    author_avatar_url,
                    created_at,
                    merged_at,
                    closed_at,
                    body_excerpt: excerpt(&body_text, EXCERPT_CHARS),
                    labels,
                    additions,
                    deletions,
                    changed_files,
                    comments: comments.map_or(0, |c| c.total_count),
                    head_ref: head_ref_name,
                    base_ref: base_ref_name,
                })
            }
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct CommitData {
    repository: Option<CommitRepository>,
}

#[derive(Debug, Deserialize)]
struct CommitRepository {
    #[serde(default, rename = "nameWithOwner")]
    name_with_owner: String,
    object: Option<CommitObject>,
}

#[derive(Debug, Deserialize)]
struct CommitObject {
    #[serde(default)]
    oid: String,
    #[serde(default, rename = "abbreviatedOid")]
    abbreviated_oid: String,
    #[serde(default, rename = "messageHeadline")]
    message_headline: String,
    #[serde(default, rename = "messageBody")]
    message_body: String,
    #[serde(default, rename = "committedDate")]
    committed_date: Option<Timestamp>,
    #[serde(default)]
    additions: Option<u32>,
    #[serde(default)]
    deletions: Option<u32>,
    #[serde(default, rename = "changedFilesIfAvailable")]
    changed_files: Option<u32>,
    #[serde(default)]
    author: Option<CommitAuthor>,
}

#[derive(Debug, Deserialize)]
struct CommitAuthor {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    user: Option<ActorNode>,
}

impl CommitData {
    pub(crate) fn into_preview(self, fallback_repo: &perch_core::RepoKey) -> Option<GitHubPreview> {
        let repo_node = self.repository?;
        let repo = preview_repo(fallback_repo, &repo_node.name_with_owner)?;
        let obj = repo_node.object?;
        if obj.oid.is_empty() {
            return None;
        }
        let short_sha = if obj.abbreviated_oid.is_empty() {
            obj.oid[..obj.oid.len().min(7)].to_string()
        } else {
            obj.abbreviated_oid
        };
        let (author_name, author_login, author_avatar_url) = match obj.author {
            Some(a) => {
                let (login, avatar) = a.user.map(|u| (u.login, u.avatar_url)).unwrap_or_default();
                (a.name.unwrap_or_default(), login, avatar)
            }
            None => (String::new(), String::new(), String::new()),
        };
        Some(GitHubPreview::Commit {
            repo,
            sha: obj.oid,
            short_sha,
            subject: obj.message_headline,
            body_excerpt: excerpt(&obj.message_body, EXCERPT_CHARS),
            author_login,
            author_name,
            author_avatar_url,
            committed_at: obj.committed_date,
            additions: obj.additions,
            deletions: obj.deletions,
            changed_files: obj.changed_files,
        })
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct DiscussionData {
    repository: Option<DiscussionRepository>,
}

#[derive(Debug, Deserialize)]
struct DiscussionRepository {
    #[serde(default, rename = "nameWithOwner")]
    name_with_owner: String,
    discussion: Option<DiscussionNode>,
}

#[derive(Debug, Deserialize)]
struct DiscussionNode {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default, rename = "bodyText")]
    body_text: String,
    #[serde(default, rename = "createdAt")]
    created_at: Option<Timestamp>,
    #[serde(default, rename = "isAnswered")]
    is_answered: bool,
    #[serde(default)]
    category: Option<CategoryNode>,
    #[serde(default)]
    author: Option<ActorNode>,
    #[serde(default)]
    comments: Option<CountNode>,
}

#[derive(Debug, Deserialize)]
struct CategoryNode {
    #[serde(default)]
    name: String,
}

impl DiscussionData {
    pub(crate) fn into_preview(self, fallback_repo: &perch_core::RepoKey) -> Option<GitHubPreview> {
        let repo_node = self.repository?;
        let repo = preview_repo(fallback_repo, &repo_node.name_with_owner)?;
        let d = repo_node.discussion?;
        let (author_login, author_avatar_url) = d
            .author
            .map(|a| (a.login, a.avatar_url))
            .unwrap_or_default();
        Some(GitHubPreview::Discussion {
            repo,
            number: d.number,
            title: d.title,
            category: d.category.map(|c| c.name).unwrap_or_default(),
            answered: d.is_answered,
            author_login,
            author_avatar_url,
            created_at: d.created_at,
            body_excerpt: excerpt(&d.body_text, EXCERPT_CHARS),
            comments: d.comments.map_or(0, |c| c.total_count),
        })
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ReleaseData {
    repository: Option<ReleaseRepository>,
}

#[derive(Debug, Deserialize)]
struct ReleaseRepository {
    #[serde(default, rename = "nameWithOwner")]
    name_with_owner: String,
    release: Option<ReleaseNode>,
}

#[derive(Debug, Deserialize)]
struct ReleaseNode {
    #[serde(default, rename = "tagName")]
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "isPrerelease")]
    is_prerelease: bool,
    #[serde(default, rename = "isDraft")]
    is_draft: bool,
    #[serde(default, rename = "publishedAt")]
    published_at: Option<Timestamp>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    author: Option<ActorNode>,
}

impl ReleaseData {
    pub(crate) fn into_preview(self, fallback_repo: &perch_core::RepoKey) -> Option<GitHubPreview> {
        let repo_node = self.repository?;
        let repo = preview_repo(fallback_repo, &repo_node.name_with_owner)?;
        let r = repo_node.release?;
        let (author_login, author_avatar_url) = r
            .author
            .map(|a| (a.login, a.avatar_url))
            .unwrap_or_default();
        let name = r
            .name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| r.tag_name.clone());
        Some(GitHubPreview::Release {
            repo,
            tag: r.tag_name,
            name,
            prerelease: r.is_prerelease,
            draft: r.is_draft,
            author_login,
            author_avatar_url,
            published_at: r.published_at,
            body_excerpt: excerpt(r.description.as_deref().unwrap_or_default(), EXCERPT_CHARS),
        })
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct RepositoryData {
    repository: Option<RepositoryNode>,
}

#[derive(Debug, Deserialize)]
struct RepositoryNode {
    #[serde(default, rename = "nameWithOwner")]
    name_with_owner: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, rename = "stargazerCount")]
    stargazer_count: u32,
    #[serde(default, rename = "isPrivate")]
    is_private: bool,
    #[serde(default, rename = "isArchived")]
    is_archived: bool,
    #[serde(default, rename = "primaryLanguage")]
    primary_language: Option<LanguageNode>,
}

#[derive(Debug, Deserialize)]
struct LanguageNode {
    name: String,
    #[serde(default)]
    color: Option<String>,
}

impl RepositoryData {
    pub(crate) fn into_preview(self, fallback_repo: &perch_core::RepoKey) -> Option<GitHubPreview> {
        let r = self.repository?;
        let repo = preview_repo(fallback_repo, &r.name_with_owner)?;
        Some(GitHubPreview::Repository {
            repo,
            description: excerpt(r.description.as_deref().unwrap_or_default(), EXCERPT_CHARS),
            language: r.primary_language.map(|l| (l.name, l.color)),
            stars: r.stargazer_count,
            is_private: r.is_private,
            is_archived: r.is_archived,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_issues_prs_commits_discussions_releases_blobs_and_repos() {
        let none: &[String] = &[];
        assert_eq!(
            parse("https://github.com/slatedb/slatedb/issues/2245", none),
            Some(GitHubLink::Subject {
                repo: "slatedb/slatedb".into(),
                number: 2245
            })
        );
        assert_eq!(
            parse("https://github.com/slatedb/slatedb/pull/57/files?w=1", none),
            Some(GitHubLink::Subject {
                repo: "slatedb/slatedb".into(),
                number: 57
            })
        );
        assert_eq!(
            parse(
                "https://github.com/slatedb/slatedb/pull/57/commits/a1b2c3d4e5",
                none
            ),
            Some(GitHubLink::Commit {
                repo: "slatedb/slatedb".into(),
                sha: "a1b2c3d4e5".into()
            })
        );
        assert_eq!(
            parse("https://github.com/slatedb/slatedb/commit/ABCDEF1", none),
            Some(GitHubLink::Commit {
                repo: "slatedb/slatedb".into(),
                sha: "abcdef1".into()
            })
        );
        assert_eq!(
            parse(
                "https://github.com/slatedb/slatedb/discussions/99#discussioncomment-1",
                none
            ),
            Some(GitHubLink::Discussion {
                repo: "slatedb/slatedb".into(),
                number: 99
            })
        );
        assert_eq!(
            parse(
                "https://github.com/slatedb/slatedb/releases/tag/v0.13.0",
                none
            ),
            Some(GitHubLink::Release {
                repo: "slatedb/slatedb".into(),
                tag: "v0.13.0".into()
            })
        );
        assert_eq!(
            parse(
                "https://github.com/slatedb/slatedb/blob/main/slatedb/src/mem_table.rs#L260-L270",
                none
            ),
            Some(GitHubLink::Blob {
                repo: "slatedb/slatedb".into(),
                rev: "main".into(),
                path: "slatedb/src/mem_table.rs".into(),
                line: Some(260),
                end_line: Some(270),
            })
        );
        assert_eq!(
            parse("https://github.com/slatedb/slatedb", none),
            Some(GitHubLink::Repository {
                repo: "slatedb/slatedb".into()
            })
        );
        // Reserved routes and non-GitHub hosts are ignored.
        assert_eq!(parse("https://github.com/settings/tokens", none), None);
        assert_eq!(
            parse("https://github.com/slatedb/slatedb/actions", none),
            None
        );
        assert_eq!(parse("https://example.com/a/b/issues/1", none), None);
        // Enterprise hosts match when configured.
        let hosts = vec!["git.corp.example".to_string()];
        assert_eq!(
            parse("https://git.corp.example/team/app/pull/12", &hosts),
            Some(GitHubLink::Subject {
                repo: "git.corp.example/team/app".into(),
                number: 12
            })
        );
    }

    #[test]
    fn slices_code_lines_around_target_and_clamps_to_file_edges() {
        let text = (1..=20)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (start, fs, fe, lines, total) = slice_lines(&text, Some(10), None, 6);
        assert_eq!((start, fs, fe, total), (8, Some(10), Some(10), 20));
        assert_eq!(
            lines,
            vec!["line 8", "line 9", "line 10", "line 11", "line 12", "line 13"]
        );

        // Near the bottom of the file: pulls start up to show full context.
        let (start, fs, fe, lines, _) = slice_lines(&text, Some(20), None, 6);
        assert_eq!((start, fs, fe), (15, Some(20), Some(20)));
        assert_eq!(lines.len(), 6);
        assert_eq!(lines.last().unwrap(), "line 20");

        // No line number: starts at line 1.
        let (start, fs, fe, lines, _) = slice_lines(&text, None, None, 4);
        assert_eq!((start, fs, fe), (1, None, None));
        assert_eq!(lines, vec!["line 1", "line 2", "line 3", "line 4"]);
    }

    #[test]
    fn excerpt_strips_html_comments_and_truncates_on_word_boundaries() {
        let raw = "<!-- template note -->\nFirst line\n\nSecond   line here.";
        assert_eq!(excerpt(raw, 100), "First line Second line here.");
        assert_eq!(
            excerpt("one two three four five", 14),
            "one two three\u{2026}"
        );
    }

    #[test]
    fn decodes_subject_graphql_as_issue_or_pull_request() {
        let pr_json = r#"{
            "repository": {
                "nameWithOwner": "slatedb/slatedb",
                "issueOrPullRequest": {
                    "__typename": "PullRequest",
                    "number": 2245,
                    "title": "Expose next_sync API",
                    "state": "OPEN",
                    "isDraft": false,
                    "bodyText": "Adds a public next_sync API.",
                    "additions": 42,
                    "deletions": 7,
                    "changedFiles": 3,
                    "headRefName": "feat/next-sync",
                    "baseRefName": "main",
                    "author": { "login": "alice", "avatarUrl": "https://a/1" },
                    "labels": { "nodes": [{ "name": "api", "color": "0e8a16" }] },
                    "comments": { "totalCount": 4 }
                }
            }
        }"#;
        let data: SubjectData = serde_json::from_str(pr_json).unwrap();
        let preview = data
            .into_preview(&perch_core::RepoKey::github("slatedb/slatedb").unwrap())
            .unwrap();
        match preview {
            GitHubPreview::PullRequest {
                number,
                state,
                additions,
                deletions,
                labels,
                ..
            } => {
                assert_eq!(number, 2245);
                assert_eq!(state, SubjectState::PrOpen);
                assert_eq!((additions, deletions), (42, 7));
                assert_eq!(labels.len(), 1);
            }
            other => panic!("expected PullRequest, got {other:?}"),
        }
    }
}
