//! Resources and presentation data shared by forge link previews.
use jiff::Timestamp;
use perch_core::{Label, SubjectState};
use serde::{Deserialize, Serialize};
/// Default number of code lines shown in a hover preview snippet.
pub const PREVIEW_CODE_LINES: usize = 10;

/// Maximum length of a preview body excerpt, in characters.
pub const EXCERPT_CHARS: usize = 180;

/// The remote resource a hover card requests.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Target {
    /// An issue or pull request (`owner/repo#number`). GitHub numbers
    /// both in one space, so `/issues/N` may resolve to a pull request.
    Subject {
        repo: perch_core::RepoKey,
        number: u64,
    },
    /// A change request on a forge with separate issue and change request numbers.
    ChangeRequest {
        repo: perch_core::RepoKey,
        number: u64,
    },
    /// A commit on GitHub (`/commit/<sha>` or `/pull/N/commits/<sha>`).
    Commit {
        repo: perch_core::RepoKey,
        sha: String,
    },
    /// A GitHub Discussion (`/discussions/<number>`).
    Discussion {
        repo: perch_core::RepoKey,
        number: u64,
    },
    /// A tagged release (`/releases/tag/<tag>`).
    Release {
        repo: perch_core::RepoKey,
        tag: String,
    },
    /// A file blob (`/blob/<rev>/<path>` with optional `#L10` / `#L10-L20`).
    Blob {
        repo: perch_core::RepoKey,
        rev: String,
        path: String,
        line: Option<usize>,
        end_line: Option<usize>,
    },
    /// A repository root (`/owner/repo`).
    Repository { repo: perch_core::RepoKey },
}

impl Target {
    /// Canonical cache key for this link, case-folded on repository and SHA.
    pub fn cache_key(&self) -> String {
        match self {
            Target::Subject { repo, number } => {
                format!("subject:{}#{number}", repo.canonical())
            }
            Target::ChangeRequest { repo, number } => {
                format!("change:{}!{number}", repo.canonical())
            }
            Target::Commit { repo, sha } => {
                format!("commit:{}@{}", repo.canonical(), sha.to_ascii_lowercase())
            }
            Target::Discussion { repo, number } => {
                format!("discussion:{}#{number}", repo.canonical())
            }
            Target::Release { repo, tag } => {
                format!("release:{}@{tag}", repo.canonical())
            }
            Target::Blob {
                repo,
                rev,
                path,
                line,
                end_line,
            } => format!(
                "blob:{}@{rev}:{path}:{:?}:{:?}",
                repo.canonical(),
                line,
                end_line
            ),
            Target::Repository { repo } => {
                format!("repo:{}", repo.canonical())
            }
        }
    }

    /// The canonical repository key for this link.
    pub fn repo(&self) -> &perch_core::RepoKey {
        match self {
            Target::ChangeRequest { repo, .. }
            | Target::Subject { repo, .. }
            | Target::Commit { repo, .. }
            | Target::Discussion { repo, .. }
            | Target::Release { repo, .. }
            | Target::Blob { repo, .. }
            | Target::Repository { repo } => repo,
        }
    }

    /// Short header label shown while loading (e.g. `slatedb/slatedb #2245`).
    pub fn header_label(&self, forge: Option<perch_core::ForgeKind>) -> String {
        let repo = self.repo().display_name();
        match self {
            Target::ChangeRequest { number, .. } => format!(
                "{repo} {}",
                perch_core::ItemKind::PullRequest.reference(forge, *number)
            ),
            Target::Subject { number, .. } | Target::Discussion { number, .. } => {
                format!("{repo} #{number}")
            }
            Target::Commit { sha, .. } => {
                let short: String = sha.chars().take(7).collect();
                format!("{repo}@{short}")
            }
            Target::Release { tag, .. } => format!("{repo} · {tag}"),
            Target::Blob {
                path,
                line,
                end_line,
                ..
            } => match (line, end_line) {
                (Some(s), Some(e)) if e > s => format!("{repo} · {path}:{s}-{e}"),
                (Some(s), _) => format!("{repo} · {path}:{s}"),
                (None, _) => format!("{repo} · {path}"),
            },
            Target::Repository { .. } => repo.to_owned(),
        }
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

pub(crate) fn is_sha(text: &str) -> bool {
    (7..=40).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn positive_u64(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|n| *n > 0)
}

pub(crate) fn positive_usize(text: &str) -> Option<usize> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|n| *n > 0)
}

/// Parse a GitHub blob line fragment like `L17`, `L17-L22`, `L17C5-L22C3`.
pub(crate) fn parse_line_fragment(fragment: &str) -> (Option<usize>, Option<usize>) {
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
/// a [`Target`]. Returns `None` for non-GitHub URLs or unsupported
/// paths (such as `/actions` or `/settings`).
pub fn parse_github(url: &str, hosts: &[String]) -> Option<Target> {
    let url = crate::web::browser_url(url)?;
    let endpoint = hosts
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(perch_core::GITHUB_COM))
        .filter_map(|host| crate::GitRemoteUrls::new(host, None, None, None))
        .find(|endpoint| endpoint.web_path(&url).is_some())?;
    github_on_endpoint(&endpoint, &url)
}

/// Parse a GitHub preview relative to its configured web mount.
pub fn github_on_endpoint(endpoint: &crate::GitRemoteUrls, url: &url::Url) -> Option<Target> {
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = endpoint.host();
    let path = endpoint.web_path(url)?;
    let fragment = url.fragment();
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let owner = parts[0];
    let name = parts[1];
    if owner.contains(char::is_whitespace) || name.contains(char::is_whitespace) {
        return None;
    }
    let path = crate::decode_url_path(&format!("{owner}/{name}"))?;
    let repo = perch_core::RepoKey::new(host, &path).ok()?;

    match parts.as_slice() {
        [_, _] if !is_reserved_owner(owner) => Some(Target::Repository { repo }),
        [_, _, "pull" | "pulls", num, "commits", sha, ..]
            if positive_u64(num).is_some() && is_sha(sha) =>
        {
            Some(Target::Commit {
                repo,
                sha: sha.to_ascii_lowercase(),
            })
        }
        [_, _, "pull" | "pulls" | "issues", num, ..] => {
            let number = positive_u64(num)?;
            Some(Target::Subject { repo, number })
        }
        [_, _, "commit", sha, ..] if is_sha(sha) => Some(Target::Commit {
            repo,
            sha: sha.to_ascii_lowercase(),
        }),
        [_, _, "discussions", num, ..] => {
            let number = positive_u64(num)?;
            Some(Target::Discussion { repo, number })
        }
        [_, _, "releases", "tag", tag_parts @ ..] if !tag_parts.is_empty() => {
            let raw = tag_parts.join("/");
            let tag = percent_encoding::percent_decode_str(&raw)
                .decode_utf8_lossy()
                .into_owned();
            Some(Target::Release { repo, tag })
        }
        [_, _, "blob", rev, file_parts @ ..] if !file_parts.is_empty() => {
            let raw_path = file_parts.join("/");
            let file_path = percent_encoding::percent_decode_str(&raw_path)
                .decode_utf8_lossy()
                .into_owned();
            let rev = percent_encoding::percent_decode_str(rev)
                .decode_utf8_lossy()
                .into_owned();
            let (line, end_line) = fragment.map_or((None, None), parse_line_fragment);
            Some(Target::Blob {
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

/// GitLab used both `project/-/issues/N` and `project/issues/N`. Work from
/// the right so a subgroup named `issues` remains part of the project.
pub(crate) fn gitlab_subject_path(path: &str) -> Option<(&str, perch_core::ItemKind, u64)> {
    use perch_core::ItemKind;
    let subject = |repo, route: &str| {
        let (kind, tail) = route.split_once('/')?;
        let kind = match kind {
            "merge_requests" => ItemKind::PullRequest,
            "issues" | "work_items" => ItemKind::Issue,
            _ => return None,
        };
        Some((repo, kind, positive_u64(tail.split('/').next()?)?))
    };
    if let Some((repo, route)) = path.split_once("/-/") {
        return subject(repo, route);
    }
    path.rmatch_indices('/').find_map(|(index, _)| {
        let repo = &path[..index];
        if !repo.contains('/') {
            return None;
        }
        subject(repo, &path[index + 1..])
    })
}

/// A GitLab project path supplied as a name or decoded from a web/clone URL.
pub fn is_gitlab_project_path(path: &str) -> bool {
    perch_core::config::is_repo_path(path)
        && !path.split('/').any(|segment| segment == "-")
        && gitlab_subject_path(path).is_none()
}

pub(crate) fn gitlab_on_endpoint(
    urls: &crate::GitRemoteUrls,
    url: &url::Url,
) -> Option<perch_core::SubjectKey> {
    use crate::decode_url_path;
    use perch_core::{RepoKey, SubjectKey};
    let path = urls.web_path(url)?;
    let (repo, kind, number) = gitlab_subject_path(path)?;
    let repo = RepoKey::new(urls.host(), &decode_url_path(repo)?).ok()?;
    Some(SubjectKey::new(repo, kind, number))
}

/// The information displayed by a remote hover card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Preview {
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
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
        binary: bool,
    },
}

impl Preview {
    pub fn pull_request(
        pull: perch_core::PullRequest,
        description: &str,
        created_at: Option<Timestamp>,
        comments: u32,
    ) -> Self {
        Self::PullRequest {
            repo: pull.repo.to_string(),
            number: pull.number,
            state: pull.subject_state(),
            title: pull.title,
            author_login: pull.author_login,
            author_avatar_url: pull.author_avatar_url,
            created_at,
            merged_at: pull.merged_at,
            closed_at: pull.closed_at,
            body_excerpt: excerpt(description, EXCERPT_CHARS),
            labels: pull.labels,
            additions: pull.additions,
            deletions: pull.deletions,
            changed_files: pull.changed_files,
            comments,
            head_ref: pull.head_ref,
            base_ref: pull.base_ref,
        }
    }

    /// The author avatar URL to prefetch, if any.
    pub fn avatar_url(&self) -> Option<&str> {
        let url = match self {
            Preview::Issue {
                author_avatar_url, ..
            }
            | Preview::PullRequest {
                author_avatar_url, ..
            }
            | Preview::Commit {
                author_avatar_url, ..
            }
            | Preview::Discussion {
                author_avatar_url, ..
            }
            | Preview::Release {
                author_avatar_url, ..
            } => author_avatar_url.as_str(),
            Preview::Repository { .. } | Preview::Blob { .. } => return None,
        };
        (!url.is_empty()).then_some(url)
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
    slice_line_refs(&all, line, end_line, max_lines)
}

/// Slice a compact window of lines from already-split line references around
/// `line..=end_line` (1-based), returning
/// `(start_line, focus_start, focus_end, lines, total_lines)`.
pub fn slice_line_refs(
    all: &[&str],
    line: Option<usize>,
    end_line: Option<usize>,
    max_lines: usize,
) -> (usize, Option<usize>, Option<usize>, Vec<String>, usize) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::RepoKey;

    #[test]
    fn target_uses_canonical_cache_key_and_display_name_header() {
        let gh = Target::Subject {
            repo: RepoKey::github("SlateDB/SlateDB").unwrap(),
            number: 2245,
        };
        assert_eq!(gh.cache_key(), "subject:github.com/slatedb/slatedb#2245");
        assert_eq!(
            gh.header_label(Some(perch_core::ForgeKind::GitHub)),
            "SlateDB/SlateDB #2245"
        );

        let gl = Target::ChangeRequest {
            repo: RepoKey::new("GitLab.Example.Com", "Org/Sub/App").unwrap(),
            number: 42,
        };
        assert_eq!(gl.cache_key(), "change:gitlab.example.com/org/sub/app!42");
        assert_eq!(
            gl.header_label(Some(perch_core::ForgeKind::GitLab)),
            "gitlab.example.com/Org/Sub/App !42"
        );

        for kind in [
            perch_core::ForgeKind::BitbucketCloud,
            perch_core::ForgeKind::BitbucketDataCenter,
        ] {
            assert!(gl.header_label(Some(kind)).ends_with(" #42"));
        }

        let repo_root = Target::Repository {
            repo: RepoKey::github("Octo/Perch").unwrap(),
        };
        assert_eq!(repo_root.cache_key(), "repo:github.com/octo/perch");
        assert_eq!(repo_root.header_label(None), "Octo/Perch");

        let encoded = serde_json::to_string(&gh).unwrap();
        assert_eq!(serde_json::from_str::<Target>(&encoded).unwrap(), gh);
        // Legacy bare owner/repo strings still deserialize into Target.
        let legacy = r#"{"Subject":{"repo":"SlateDB/SlateDB","number":2245}}"#;
        assert_eq!(serde_json::from_str::<Target>(legacy).unwrap(), gh);
    }
}
