//! GitLab URL, remote, and nested-group project-path encoding helpers.

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use perch_core::{GitProtocol, ItemKind, RemoteId, RepoKey, SubjectKey};
use perch_forge::{ParsedForgeUrl, WebUrlTarget};

/// URL-encode a nested GitLab project path for REST API v4 `/projects/:id/...`
/// (e.g. `org/storage/r2/worker` → `org%2Fstorage%2Fr2%2Fworker`).
pub fn encode_project_path(path: &str) -> String {
    utf8_percent_encode(path.trim_matches('/'), NON_ALPHANUMERIC).to_string()
}

/// URL-encode a repository file path for `/repository/files/:file_path`.
pub fn encode_file_path(path: &str) -> String {
    utf8_percent_encode(path.trim_start_matches('/'), NON_ALPHANUMERIC).to_string()
}

pub fn parse_remote_url(expected_host: &str, url: &str) -> Option<RepoKey> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let (authority, path) = if let Some((_, rest)) = url.split_once("://") {
        rest.split_once('/')?
    } else if url.starts_with('/') || url.starts_with('.') {
        return None;
    } else {
        url.split_once(':')?
    };

    let without_user = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = without_user
        .split_once(':')
        .map_or(without_user, |(h, _)| h);

    if !host.eq_ignore_ascii_case(expected_host) {
        return None;
    }

    RepoKey::new(expected_host, path).ok()
}

pub fn clone_url(host: &str, repo: &RepoKey, protocol: GitProtocol) -> String {
    match protocol {
        GitProtocol::Ssh => format!("git@{host}:{}.git", repo.path()),
        GitProtocol::Https => format!("https://{host}/{}.git", repo.path()),
    }
}

pub fn web_url(host: &str, target: &WebUrlTarget) -> String {
    match target {
        WebUrlTarget::Repo(r) => format!("https://{host}/{}", r.path()),
        WebUrlTarget::Subject(s) => match s.kind {
            ItemKind::PullRequest => {
                format!(
                    "https://{host}/{}/-/merge_requests/{}",
                    s.repo.path(),
                    s.number
                )
            }
            ItemKind::Issue => {
                format!("https://{host}/{}/-/issues/{}", s.repo.path(), s.number)
            }
        },
        WebUrlTarget::Commit { repo, sha } => {
            format!("https://{host}/{}/-/commit/{sha}", repo.path())
        }
        WebUrlTarget::User(login) => format!("https://{host}/{login}"),
        WebUrlTarget::Pipeline { repo, id } => {
            format!("https://{host}/{}/-/pipelines/{id}", repo.path())
        }
    }
}

/// Parse a GitLab browser URL with arbitrary subgroup depth:
/// - `https://<host>/org/sub/repo/-/merge_requests/42#note_99`
/// - `https://<host>/org/sub/repo/-/issues/17`
/// - legacy `https://<host>/org/repo/merge_requests/42`
pub fn parse_web_url(expected_host: &str, raw: &str) -> Option<ParsedForgeUrl> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let host = parsed.host_str()?;
    if !host.eq_ignore_ascii_case(expected_host) {
        return None;
    }
    let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();

    // Find `/-/` separator if present, otherwise locate `merge_requests` or `issues`.
    let (repo_segments, kind_seg, num_seg) =
        if let Some(dash_idx) = segments.iter().position(|s| *s == "-") {
            let repo_segs = &segments[..dash_idx];
            let kind = *segments.get(dash_idx + 1)?;
            let num = *segments.get(dash_idx + 2)?;
            (repo_segs, kind, num)
        } else {
            let kind_idx = segments
                .iter()
                .position(|s| matches!(*s, "merge_requests" | "issues"))?;
            let repo_segs = &segments[..kind_idx];
            let kind = segments[kind_idx];
            let num = *segments.get(kind_idx + 1)?;
            (repo_segs, kind, num)
        };

    let kind = match kind_seg {
        "merge_requests" => ItemKind::PullRequest,
        "issues" => ItemKind::Issue,
        _ => return None,
    };
    let number = num_seg.parse::<u64>().ok().filter(|n| *n > 0)?;
    let repo_path = repo_segments.join("/");
    let repo_key = RepoKey::new(expected_host, &repo_path).ok()?;

    let comment_id = parsed
        .fragment()
        .and_then(|f| f.strip_prefix("note_"))
        .filter(|id| !id.is_empty())
        .map(|id| RemoteId::new(format!("gl:note:{id}")));

    Some(ParsedForgeUrl {
        subject: SubjectKey::new(repo_key, kind, number),
        comment_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_nested_group_paths_for_gitlab_v4() {
        assert_eq!(
            encode_project_path("org/storage/r2/blob-gateway-worker"),
            "org%2Fstorage%2Fr2%2Fblob%2Dgateway%2Dworker"
        );
    }

    #[test]
    fn parses_nested_subgroup_merge_request_and_issue_urls() {
        let parsed = parse_web_url(
            "gitlab.internal.example",
            "https://gitlab.internal.example/org/storage/r2/worker/-/merge_requests/123#note_456",
        )
        .unwrap();
        assert_eq!(parsed.subject.repo.host(), "gitlab.internal.example");
        assert_eq!(parsed.subject.repo.path(), "org/storage/r2/worker");
        assert_eq!(parsed.subject.kind, ItemKind::PullRequest);
        assert_eq!(parsed.subject.number, 123);
        assert_eq!(parsed.comment_id, Some(RemoteId::new("gl:note:456")));

        let issue = parse_web_url(
            "gitlab.internal.example",
            "https://gitlab.internal.example/org/sub/repo/-/issues/17",
        )
        .unwrap();
        assert_eq!(issue.subject.kind, ItemKind::Issue);
        assert_eq!(issue.subject.number, 17);
    }
}
