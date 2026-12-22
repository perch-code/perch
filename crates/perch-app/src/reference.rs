//! What Open… and the Browse search box take: a pull request's or an
//! issue's URL, `owner/repo#57`, or a bare `#57`.
//!
//! Pure, so the box, the search row and the launch hooks read a reference
//! the same way.

use perch_core::{ForgeKind, HostSpec, ItemKind, RepoInputError, RepoKey, SubjectKey};
use perch_forge::{preview::Target, ForgeCapabilities, ForgeSummary, GitRemoteUrls};

/// The web dialect and mount belonging to each configured account. Older
/// engines only report GitHub hostnames, which imply an unmounted GitHub site.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ForgeHosts {
    sites: Vec<(ForgeKind, GitRemoteUrls, bool)>,
    public_gitlab_has_auth: bool,
}

impl ForgeHosts {
    pub fn configured(github: &[String], forges: &[ForgeSummary]) -> Self {
        let mut sites = Self {
            public_gitlab_has_auth: forges.iter().any(|f| {
                f.host == perch_core::GITLAB_COM
                    && f.kind == ForgeKind::GitLab
                    && !matches!(f.auth_status, perch_forge::ForgeAuthStatus::Unconfigured)
            }),
            ..Self::default()
        };
        for forge in forges {
            let allows_nested = forge
                .capabilities
                .contains(ForgeCapabilities::NESTED_REPO_PATHS)
                || perch_forge::web::dialect(forge.kind).allows_nested_repo_paths();
            sites.add_site(
                forge.kind,
                &forge.host,
                forge.web_base_path.as_deref(),
                allows_nested,
            );
        }
        for host in perch_forge::web::UNCONFIGURED_PUBLIC_HOSTS
            .iter()
            .copied()
            .chain(github.iter().map(String::as_str))
        {
            if !sites
                .sites
                .iter()
                .any(|(_, endpoint, _)| endpoint.host().eq_ignore_ascii_case(host))
            {
                let kind =
                    perch_forge::web::unconfigured_public_kind(host).unwrap_or(ForgeKind::GitHub);
                sites.add_site(
                    kind,
                    host,
                    None,
                    perch_forge::web::dialect(kind).allows_nested_repo_paths(),
                );
            }
        }
        sites
    }

    #[cfg(test)]
    fn add(&mut self, kind: ForgeKind, host: &str, mount: Option<&str>) {
        self.add_site(
            kind,
            host,
            mount,
            perch_forge::web::dialect(kind).allows_nested_repo_paths(),
        );
    }

    fn add_site(
        &mut self,
        kind: ForgeKind,
        host: &str,
        mount: Option<&str>,
        allows_nested_paths: bool,
    ) {
        if let Some(endpoint) = GitRemoteUrls::new(host, mount, None, None) {
            self.sites.push((kind, endpoint, allows_nested_paths));
        }
    }

    pub(crate) fn kind_on(&self, host: &str) -> Option<ForgeKind> {
        let mut matches = self
            .sites
            .iter()
            .filter(|(_, ep, _)| ep.host().eq_ignore_ascii_case(host));
        let first = matches.next()?.0;
        matches.all(|(kind, _, _)| *kind == first).then_some(first)
    }

    /// Configured hosts and whether each accepts nested repository paths.
    pub fn host_specs(&self) -> Vec<HostSpec> {
        let mut specs: Vec<HostSpec> = Vec::new();
        for (_, endpoint, allows_nested) in &self.sites {
            if let Some(existing) = specs
                .iter_mut()
                .find(|spec| spec.host.eq_ignore_ascii_case(endpoint.host()))
            {
                existing.allows_nested_paths |= *allows_nested;
            } else {
                specs.push(HostSpec::new(endpoint.host(), *allows_nested));
            }
        }
        specs
    }

    /// Match the most specific mount first, including unsupported URLs under it.
    /// Distinct dialects or canonical authorities tied at that mount are ambiguous.
    pub(crate) fn endpoint(&self, url: &url::Url) -> Option<(ForgeKind, &GitRemoteUrls)> {
        let matches = || {
            self.sites.iter().filter_map(|(kind, endpoint, _)| {
                Some((*kind, endpoint, endpoint.web_path(url)?.len()))
            })
        };
        let (kind, endpoint, length) = matches().min_by_key(|(_, _, len)| *len)?;
        matches()
            .all(|(other_kind, other_endpoint, len)| {
                len != length || (other_kind == kind && other_endpoint.host() == endpoint.host())
            })
            .then_some((kind, endpoint))
    }

    /// A project!N reference can omit its host when one merge-request forge is configured.
    pub(crate) fn merge_repo(&self, path: &str) -> Option<RepoKey> {
        let path = path.trim();
        let lab_hosts: Vec<HostSpec> = self
            .host_specs()
            .into_iter()
            .filter(|spec| {
                self.sites.iter().any(|(kind, endpoint, _)| {
                    kind.descriptor().change_request_sigil == "!"
                        && endpoint.host().eq_ignore_ascii_case(&spec.host)
                })
            })
            .collect();
        if lab_hosts.is_empty() {
            return None;
        }
        match perch_core::parse_user_repo_input(path, &lab_hosts) {
            Ok(key) => Some(key),
            Err(err) => {
                // A signed-out built-in gitlab.com still accepts qualified links.
                // Keep hostless references on a sole self-managed instance.
                let mut candidates = lab_hosts.iter().filter(|spec| {
                    lab_hosts.len() == 1
                        || spec.host != perch_core::GITLAB_COM
                        || self.public_gitlab_has_auth
                });
                let host = &candidates.next()?.host;
                if candidates.next().is_some() {
                    return None;
                }
                let (first, rest) = path.split_once('/')?;
                let hostless = self.kind_on(first).is_none()
                    && !first.contains([':', '['])
                    && (!first.contains('.') || !rest.contains('/'))
                    && matches!(
                        err,
                        RepoInputError::HostRequired(_) | RepoInputError::UnconfiguredHost(_)
                    );
                hostless.then(|| RepoKey::new(host, path).ok()).flatten()
            }
        }
    }

    pub fn subject(&self, text: &str) -> Option<(ForgeKind, SubjectKey)> {
        let url = perch_forge::web::browser_url(text)?;
        let (kind, endpoint) = self.endpoint(&url)?;
        Some((kind, perch_forge::web::subject(endpoint, kind, &url)?))
    }

    pub fn preview(&self, text: &str) -> Option<Target> {
        let url = perch_forge::web::browser_url(text)?;
        let (kind, endpoint) = self.endpoint(&url)?;
        perch_forge::web::dialect(kind).parse_preview_target(endpoint, &url)
    }

    pub fn work_ref(&self, url: &url::Url) -> Option<Vec<String>> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let (kind, endpoint) = self.endpoint(url)?;
        perch_forge::web::dialect(kind).parse_work_ref(endpoint, url)
    }
}

/// A pull request or an issue, as named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    /// `owner/repo`, or `None` for a bare number, which takes its
    /// repository from where the reader is.
    pub repo: Option<RepoKey>,
    pub number: u64,
    /// Known from a URL. A reference doesn't say, and GitHub is asked.
    pub kind: Option<ItemKind>,
}

/// Read a pasted browser URL, a host-qualified or legacy repository reference,
/// or a number whose repository comes from the current view.
pub fn parse(text: &str, hosts: &ForgeHosts) -> Option<Reference> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Some((forge, subject)) = hosts.subject(text) {
        return Some(Reference {
            repo: Some(subject.repo),
            number: subject.number,
            kind: (forge != ForgeKind::GitHub || subject.kind != ItemKind::Issue)
                .then_some(subject.kind),
        });
    }
    if let Some((repo, number)) = text.split_once('!') {
        let repo = repo.trim();
        let number = positive(number)?;
        return Some(Reference {
            repo: if repo.is_empty() {
                None
            } else {
                Some(hosts.merge_repo(repo)?)
            },
            number,
            kind: Some(ItemKind::PullRequest),
        });
    }
    if let Some((repo, number)) = text.split_once('#') {
        let number = positive(number)?;
        let repo = repo.trim();
        if repo.is_empty() {
            return Some(Reference {
                repo: None,
                number,
                kind: None,
            });
        }
        return Some(Reference {
            repo: Some(perch_core::parse_user_repo_input(repo, &hosts.host_specs()).ok()?),
            number,
            kind: None,
        });
    }
    positive(text).map(|number| Reference {
        repo: None,
        number,
        kind: None,
    })
}

/// A named reference for a development launch hook. Bare numbers require UI context.
pub fn launch_hook(spec: &str, hosts: &ForgeHosts) -> Option<(RepoKey, u64)> {
    let reference = parse(spec, hosts)?;
    Some((reference.repo?, reference.number))
}

fn positive(digits: &str) -> Option<u64> {
    let digits = digits.trim();
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|n| *n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(repo: &str, number: u64, kind: Option<ItemKind>) -> Option<Reference> {
        Some(Reference {
            repo: Some(repo.parse().unwrap()),
            number,
            kind,
        })
    }

    fn bare(number: u64) -> Option<Reference> {
        Some(Reference {
            repo: None,
            number,
            kind: None,
        })
    }

    #[test]
    fn urls_on_github_say_what_they_are() {
        let none = &ForgeHosts::configured(&[], &[]);
        assert_eq!(
            parse("https://github.com/slatedb/slatedb/pull/57", none),
            named("slatedb/slatedb", 57, Some(ItemKind::PullRequest))
        );
        assert_eq!(
            parse("https://github.com/slatedb/slatedb/issues/9", none),
            named("slatedb/slatedb", 9, None)
        );
        assert_eq!(
            parse("  github.com/slatedb/slatedb/pull/57/files  ", none),
            named("slatedb/slatedb", 57, Some(ItemKind::PullRequest)),
            "no scheme, a trailing path"
        );
        assert_eq!(
            parse("https://www.github.com/a/b/issues/3#issuecomment-12", none),
            named("a/b", 3, None),
            "a fragment"
        );
        assert_eq!(
            parse("https://github.com/a/b/pull/4?w=1", none),
            named("a/b", 4, Some(ItemKind::PullRequest)),
            "a query"
        );
        assert_eq!(parse("https://github.com/a/b/commit/4", none), None);
        assert_eq!(parse("https://github.com/a/b", none), None);
        assert_eq!(parse("https://github.com/a/b/pull/x", none), None);
    }

    #[test]
    fn a_configured_host_counts_and_others_do_not() {
        let hosts = ForgeHosts::configured(&["git.corp.example".to_owned()], &[]);
        assert_eq!(
            parse("https://git.corp.example/team/app/pull/12", &hosts),
            named("git.corp.example/team/app", 12, Some(ItemKind::PullRequest))
        );
        assert_eq!(parse("https://gitlab.com/team/app/pull/12", &hosts), None);
    }

    #[test]
    fn references_and_bare_numbers() {
        let none = &ForgeHosts::configured(&[], &[]);
        assert_eq!(
            parse("slatedb/slatedb#57", none),
            named("slatedb/slatedb", 57, None)
        );
        assert_eq!(parse("#57", none), bare(57));
        assert_eq!(parse("57", none), bare(57));
        assert_eq!(parse(" # 57 ", none), bare(57));
        assert_eq!(parse("#0", none), None);
        assert_eq!(parse("slatedb#57", none), None, "not owner/repo");
        assert_eq!(parse("a/b/c#57", none), None);
        assert_eq!(
            parse("group/project!42", none),
            named("gitlab.com/group/project", 42, Some(ItemKind::PullRequest))
        );
        assert_eq!(
            parse("org/sub/repo!42", none),
            named("gitlab.com/org/sub/repo", 42, Some(ItemKind::PullRequest))
        );
        let mut with_lab = ForgeHosts::configured(&[], &[]);
        with_lab.add(ForgeKind::GitLab, "gitlab.example", None);
        assert_eq!(
            parse("gitlab.example/a/b/c#57", &with_lab),
            named("gitlab.example/a/b/c", 57, None)
        );
        assert_eq!(
            parse("group/project!42", &with_lab),
            named(
                "gitlab.example/group/project",
                42,
                Some(ItemKind::PullRequest)
            )
        );
        assert_eq!(
            parse("gitlab.example/group/project!42", &with_lab),
            named(
                "gitlab.example/group/project",
                42,
                Some(ItemKind::PullRequest)
            )
        );
        assert_eq!(
            parse("org/sub/repo!42", &with_lab),
            named(
                "gitlab.example/org/sub/repo",
                42,
                Some(ItemKind::PullRequest)
            )
        );
        assert_eq!(
            parse("my.group/project!42", &with_lab),
            named(
                "gitlab.example/my.group/project",
                42,
                Some(ItemKind::PullRequest)
            )
        );
        assert_eq!(
            parse("unconfigured.example/team/project!42", &with_lab),
            None
        );
        assert_eq!(parse("github.com/project!42", &with_lab), None);
        with_lab.public_gitlab_has_auth = true;
        assert_eq!(parse("group/project!42", &with_lab), None);
        let mut two_labs = ForgeHosts::configured(&[], &[]);
        two_labs.add(ForgeKind::GitLab, "gitlab.example", None);
        two_labs.add(ForgeKind::GitLab, "lab2.example", None);
        assert_eq!(parse("group/project!42", &two_labs), None);
        assert_eq!(
            parse("lab2.example/group/project!42", &two_labs),
            named(
                "lab2.example/group/project",
                42,
                Some(ItemKind::PullRequest)
            )
        );
        assert_eq!(parse("a b/c#57", none), None);
        assert_eq!(parse("fence", none), None);
        assert_eq!(parse("", none), None);
    }

    #[test]
    fn mounted_port_qualified_links_agree_in_open_launch_and_preview() {
        let mut hosts = ForgeHosts::configured(&[], &[]);
        hosts.add(ForgeKind::GitLab, "code.example:8443", Some("/apps/lab"));
        hosts.add(ForgeKind::GitHub, "code.example:8443", Some("/apps/ghe"));
        hosts.add(ForgeKind::GitHub, "ghe.example", None);
        hosts.add(
            ForgeKind::BitbucketDataCenter,
            "code.example:8443",
            Some("/projects/bb"),
        );
        assert_eq!(
            parse("Org/Sub/Project!42", &hosts),
            named(
                "code.example:8443/Org/Sub/Project",
                42,
                Some(ItemKind::PullRequest)
            )
        );
        assert_eq!(
            parse("!42", &hosts),
            Some(Reference {
                repo: None,
                number: 42,
                kind: Some(ItemKind::PullRequest)
            })
        );
        for (input, identity, kind) in [
            (
                "https://CODE.example:08443/apps/lab/Org/issues/Sub/Project/merge_requests/42/diffs",
                "code.example:8443/Org/issues/Sub/Project",
                ItemKind::PullRequest,
            ),
            (
                "code.example:8443/apps/lab/Org/Sub/Project/-/issues/42#note_3",
                "code.example:8443/Org/Sub/Project",
                ItemKind::Issue,
            ),
            (
                "https://ghe.example:443/Or%67/Repo/pull/42",
                "ghe.example/Org/Repo",
                ItemKind::PullRequest,
            ),
            (
                "https://code.example:8443/apps/ghe/Org/Project/issues/42",
                "code.example:8443/Org/Project",
                ItemKind::Issue,
            ),
            (
                "https://code.example:8443/projects/bb/projects/PROJ/repos/Tool/pull-requests/42/overview",
                "code.example:8443/PROJ/Tool",
                ItemKind::PullRequest,
            ),
        ] {
            let key = RepoKey::parse_canonical(identity).unwrap();
            assert_eq!(parse(input, &hosts), named(identity, 42, (!input.contains("/apps/ghe/") || kind != ItemKind::Issue).then_some(kind)), "{input}");
            assert_eq!(launch_hook(input, &hosts), Some((key.clone(), 42)));
            assert_eq!(hosts.preview(input).unwrap().repo(), &key);
        }
        assert!(parse("other.example/Team/Project!42", &hosts).is_none());
        for url in [
            "https://code.example:8444/apps/lab/Org/Sub/Project/-/issues/42",
            "https://code.example:8443/sibling/Org/Sub/Project/-/issues/42",
            "https://code.example:8443/apps/ghe/Org/Project/-/merge_requests/42",
            "https://code.example:8443/apps/lab/Org/Project/pull/42",
            "https://code.example:8443/projects/bb/workspace/project/pull-requests/42",
            "https://unrelated@code.example:8443/apps/ghe/Org/Project/issues/42",
        ] {
            assert!(parse(url, &hosts).is_none(), "{url}");
            assert!(hosts.preview(url).is_none(), "{url}");
        }
    }

    #[test]
    fn urls_on_gitlab_and_bitbucket_parse_with_host_and_nested_groups() {
        let mut hosts = ForgeHosts::configured(&[], &[]);
        hosts.add(ForgeKind::GitLab, "gitlab.internal.example", None);
        hosts.add(ForgeKind::BitbucketCloud, "bitbucket.org", None);
        hosts.add(ForgeKind::BitbucketDataCenter, "bb.internal.example", None);
        assert_eq!(
            parse(
                "https://gitlab.internal.example/org/storage/r2/worker/-/merge_requests/42#note_9",
                &hosts
            ),
            named(
                "gitlab.internal.example/org/storage/r2/worker",
                42,
                Some(ItemKind::PullRequest)
            )
        );
        assert_eq!(
            parse(
                "https://gitlab.internal.example/org/sub/repo/-/issues/17",
                &hosts
            ),
            named(
                "gitlab.internal.example/org/sub/repo",
                17,
                Some(ItemKind::Issue)
            )
        );
        assert_eq!(
            parse("https://bitbucket.org/my-ws/api/pull-requests/5", &hosts),
            named("bitbucket.org/my-ws/api", 5, Some(ItemKind::PullRequest))
        );
        assert_eq!(
            parse(
                "https://bb.internal.example/projects/PROJ/repos/api/pull-requests/9",
                &hosts
            ),
            named(
                "bb.internal.example/PROJ/api",
                9,
                Some(ItemKind::PullRequest)
            )
        );
    }
}
