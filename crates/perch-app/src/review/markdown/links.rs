//! Link destinations for Markdown written in a particular repository.
use perch_core::{ForgeKind, ItemKind, RepoKey, SubjectKey};
use perch_forge::{web, GitRemoteUrls, WebUrlTarget};

use crate::reference::ForgeHosts;
use crate::state::ForgeRouting;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Links {
    pub repo: Option<RepoKey>,
    pub kind: ForgeKind,
    endpoint: Option<GitRemoteUrls>,
    plain_http: bool,
    pub hosts: ForgeHosts,
    routes: Option<ForgeRouting>,
}

impl Links {
    pub(crate) fn new(repo: Option<RepoKey>, routes: Option<ForgeRouting>) -> Self {
        let local = repo.as_ref().is_some_and(RepoKey::is_local);
        let repo = repo.filter(|r| !r.is_local());
        let host = repo
            .as_ref()
            .map_or(web::default_public_host(), RepoKey::host);
        let summary = routes.and_then(|r| r.summary(repo.as_ref()?));
        let hosts = routes.map_or_else(
            || ForgeHosts::configured(&[host.to_owned()], &[]),
            ForgeRouting::hosts,
        );
        let kind = if local {
            ForgeKind::local()
        } else {
            summary
                .as_ref()
                .map(|s| s.kind)
                .or_else(|| hosts.kind_on(host))
                .unwrap_or_else(ForgeKind::local)
        };
        let endpoint = web::dialect(kind).endpoint(
            host,
            summary.as_ref().and_then(|s| s.web_base_path.as_deref()),
            None,
            None,
        );
        Self {
            repo,
            kind,
            endpoint,
            plain_http: summary.is_some_and(|s| s.plain_http),
            hosts,
            routes,
        }
    }

    pub fn target(&self, target: WebUrlTarget) -> Option<String> {
        web::dialect(self.kind).try_web_url(self.endpoint.as_ref()?, self.plain_http, &target)
    }

    pub fn subject(&self, name: &str, sigil: char, number: &str) -> Option<String> {
        let dialect = web::dialect(self.kind);
        if let Some((host, path)) = name.split_once('/') {
            if self.hosts.kind_on(host).is_some() {
                let repo = RepoKey::new(host, path).ok()?;
                let routed = Links::new(Some(repo), self.routes);
                if !web::dialect(routed.kind).allows_nested_repo_paths()
                    && path.split('/').count() != 2
                {
                    return None;
                }
                return routed.subject("", sigil, number);
            }
            let dotted_group = dialect.allows_nested_repo_paths() && !path.contains('/');
            if host.contains(':') || (host.contains('.') && !dotted_group) {
                return None;
            }
        }
        if self.kind.is_local() {
            let public = Links::new(None, self.routes);
            if name.is_empty() || public.kind.is_local() {
                return None;
            }
            return public.subject(name, sigil, number);
        }
        let repo = if name.is_empty() {
            self.repo.clone()?
        } else {
            let named = |s: &str| {
                !s.is_empty()
                    && s != "."
                    && s != ".."
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            };
            let parts: Vec<_> = name.split('/').collect();
            if parts.len() < 2
                || !parts.iter().all(|s| named(s))
                || (!dialect.allows_nested_repo_paths() && parts.len() != 2)
                || (!dialect.allows_dotted_owner()
                    && !parts[0]
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-'))
            {
                return None;
            }
            RepoKey::new(self.endpoint.as_ref()?.host(), name).ok()?
        };
        let kind = dialect.subject_kind_for_sigil(sigil)?;
        self.target(WebUrlTarget::Subject(SubjectKey::new(
            repo,
            kind,
            number.parse().ok()?,
        )))
    }

    pub fn team(&self, org: &str, team: &str) -> Option<String> {
        let base = web::dialect(self.kind).web_base(self.endpoint.as_ref()?, self.plain_http);
        Some(format!("{base}/orgs/{org}/teams/{team}"))
    }

    pub fn address(&self, raw: &str) -> Option<String> {
        let url = web::browser_url(raw)?;
        let (kind, ep) = self.hosts.endpoint(&url)?;
        let dialect = web::dialect(kind);
        let subject = dialect.parse_web_url(ep, &url)?;
        let canonical = dialect.try_web_url(
            ep,
            url.scheme() == "http",
            &WebUrlTarget::Subject(subject.clone()),
        )?;
        if url.path() != url::Url::parse(&canonical).ok()?.path() {
            return None;
        }
        let comment = dialect.is_comment_target(&url)?;
        let project = if self.repo.as_ref() == Some(&subject.repo) {
            ""
        } else {
            subject.repo.display_name()
        };
        let sigil = if subject.kind == ItemKind::Issue {
            "#"
        } else {
            kind.descriptor().change_request_sigil
        };
        Some(format!(
            "{project}{sigil}{}{}",
            subject.number,
            if comment { " (comment)" } else { "" }
        ))
    }

    pub fn is_mention(&self, title: &str, raw: &str) -> bool {
        let Some(login) = title.strip_prefix('@') else {
            return false;
        };
        let Some(url) = web::browser_url(raw) else {
            return false;
        };
        let Some((kind, ep)) = self.hosts.endpoint(&url) else {
            return false;
        };
        let dialect = web::dialect(kind);
        let link = dialect.mention_url(ep, url.scheme() == "http", login);
        link.is_some_and(|s| s.eq_ignore_ascii_case(raw))
    }
}
