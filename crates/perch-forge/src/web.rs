//! Subject and repository routes shared by the adapters and window UI.
use crate::{decode_url_path, GitRemoteUrls, ParsedForgeUrl};
use perch_core::{ForgeKind, ItemKind, RemoteId, RepoKey, SubjectKey};
use url::Url;

/// A browser address, including a pasted authority without its scheme.
pub fn browser_url(raw: &str) -> Option<Url> {
    let raw = raw.trim();
    let mut url = if raw.contains("://") {
        Url::parse(raw).ok()?
    } else {
        Url::parse(&format!("https://{raw}")).ok()?
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || raw.contains('\\')
    {
        return None;
    }
    if url.host_str() == Some("www.github.com") {
        url.set_host(Some("github.com")).ok()?;
    }
    Some(url)
}

/// Clone URLs copied from Bitbucket can contain an account name. Accept it as
/// part of the input, then use the configured provider's credentials on clone.
pub fn repository_url(raw: &str) -> Option<Url> {
    if let Some(url) = browser_url(raw) {
        return Some(url);
    }
    let mut url = Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.password().is_some() || raw.contains('\\') {
        return None;
    }
    url.set_username("").ok()?;
    browser_url(url.as_str())
}

/// Parse a subject within this endpoint's own web mount and dialect.
pub fn subject(endpoint: &GitRemoteUrls, kind: ForgeKind, url: &Url) -> Option<ParsedForgeUrl> {
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    if kind == ForgeKind::GitLab {
        return crate::preview::gitlab_on_endpoint(endpoint, url);
    }
    let parts: Vec<_> = endpoint.web_path(url)?.split('/').collect();
    let (owner, repo, item_kind, number) = match (kind, parts.as_slice()) {
        (ForgeKind::GitHub, [owner, repo, "pull" | "pulls", number, ..])
        | (ForgeKind::BitbucketCloud, [owner, repo, "pull-requests", number, ..])
        | (
            ForgeKind::BitbucketDataCenter,
            ["projects", owner, "repos", repo, "pull-requests", number, ..],
        ) => (*owner, *repo, ItemKind::PullRequest, *number),
        (ForgeKind::GitHub, [owner, repo, "issues", number, ..]) => {
            (*owner, *repo, ItemKind::Issue, *number)
        }
        _ => return None,
    };
    if owner.is_empty() || repo.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let repo = RepoKey::new(
        endpoint.host(),
        &decode_url_path(&format!("{owner}/{repo}"))?,
    )
    .ok()?;
    let number = number.parse::<u64>().ok().filter(|n| *n > 0)?;
    let comment_id = if kind == ForgeKind::GitHub {
        url.fragment()
            .and_then(|f| {
                f.strip_prefix("issuecomment-")
                    .or_else(|| f.strip_prefix("discussion_r"))
            })
            .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            .map(|id| RemoteId::new(format!("gh:rest:{id}")))
    } else {
        None
    };
    Some(ParsedForgeUrl {
        subject: SubjectKey::new(repo, item_kind, number),
        comment_id,
    })
}

/// Repository home pages and HTTPS clone URLs. GitLab's nested project paths
/// end before its reserved /-/ routes; Bitbucket Data Center has distinct web
/// and clone paths.
pub fn repository(endpoint: &GitRemoteUrls, kind: ForgeKind, url: &Url) -> Option<RepoKey> {
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let path = endpoint.web_path(url)?.trim_end_matches('/');
    let key = match kind {
        ForgeKind::GitLab => {
            let path = decode_url_path(path)?;
            crate::preview::is_gitlab_project_path(&path).then_some(path)?
        }
        ForgeKind::GitHub | ForgeKind::BitbucketCloud => {
            let (owner, repo) = path.split_once('/')?;
            if owner.is_empty() || repo.is_empty() || repo.contains('/') {
                return None;
            }
            decode_url_path(path)?
        }
        ForgeKind::BitbucketDataCenter => {
            let parts: Vec<_> = path.split('/').collect();
            let (owner, repo) = match parts.as_slice() {
                ["projects", owner, "repos", repo]
                | ["projects", owner, "repos", repo, "browse"]
                | ["scm", owner, repo] => (owner, repo),
                _ => return None,
            };
            decode_url_path(&format!("{owner}/{repo}"))?
        }
        _ => return None,
    };
    RepoKey::new(endpoint.host(), &key).ok()
}
