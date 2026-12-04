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

const SEGMENT: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

fn encoded_path(path: &str) -> String {
    path.split('/')
        .map(|part| utf8_percent_encode(part, SEGMENT).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

fn decode_path(path: &str) -> Option<String> {
    path.split('/')
        .map(|part| {
            let decoded = percent_encoding::percent_decode_str(part)
                .decode_utf8()
                .ok()?;
            (!decoded.contains('/')).then(|| decoded.into_owned())
        })
        .collect::<Option<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

pub(super) struct GitLabUrls {
    pub host: String,
    hostname: String,
    web_port: Option<u16>,
    web_path: String,
    ssh_user: String,
    ssh_port: Option<u16>,
}

impl GitLabUrls {
    pub fn new(
        host: &str,
        web_path: Option<&str>,
        ssh_user: Option<&str>,
        ssh_port: Option<u16>,
    ) -> Option<Self> {
        perch_core::config::validate_forge_paths(web_path, ssh_user, ssh_port).ok()?;
        let host = RepoKey::normalize_host(host).ok()?;
        let authority = url::Url::parse(&format!("ssh://{host}")).ok()?;
        Some(Self {
            hostname: authority.host_str()?.to_owned(),
            web_port: authority.port(),
            host,
            web_path: web_path
                .unwrap_or_default()
                .trim_end_matches('/')
                .to_owned(),
            ssh_user: ssh_user.unwrap_or("git").to_owned(),
            ssh_port,
        })
    }

    pub fn web_base(&self) -> String {
        format!("https://{}{}", self.host, self.web_path)
    }

    fn web_path<'a>(&self, url: &'a url::Url) -> Option<&'a str> {
        let default = match url.scheme() {
            "https" => 443,
            "http" => 80,
            _ => return None,
        };
        if !self.hostname.eq_ignore_ascii_case(url.host_str()?)
            || url.port_or_known_default()? != self.web_port.unwrap_or(default)
        {
            return None;
        }
        url.path().strip_prefix(&self.web_path)?.strip_prefix('/')
    }

    pub fn parse_remote_url(&self, raw: &str) -> Option<RepoKey> {
        let raw = raw.trim();
        if raw.contains("://") {
            let url = url::Url::parse(raw).ok()?;
            if url.query().is_some() || url.fragment().is_some() {
                return None;
            }
            let path = if url.scheme() == "ssh" {
                if !self.hostname.eq_ignore_ascii_case(url.host_str()?)
                    || url.port().unwrap_or(22) != self.ssh_port.unwrap_or(22)
                {
                    return None;
                }
                url.path().strip_prefix('/')?
            } else {
                self.web_path(&url)?
            };
            return RepoKey::new(&self.host, &decode_path(path)?).ok();
        }
        // In scp syntax the separator follows the closing bracket of an IPv6 host.
        let address = match raw.split_once('@') {
            Some((user, host_path)) if !user.contains([':', '/']) => host_path,
            _ => raw,
        };
        let (host, path) = if address.starts_with('[') {
            let (host, path) = address.split_once("]:")?;
            (format!("{host}]"), path)
        } else {
            let (host, path) = address.split_once(':')?;
            (host.to_owned(), path)
        };
        if RepoKey::normalize_host(&host).ok()?.as_str() != self.hostname {
            return None;
        }
        if let Some((port, repo)) = path
            .split_once(':')
            .filter(|(p, _)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        {
            // Older Perch clones put the web authority's port in their SCP URL.
            return (self.web_port == Some(port.parse().ok()?))
                .then(|| RepoKey::new(&self.host, repo).ok())
                .flatten();
        }
        if self.ssh_port.is_some_and(|p| p != 22) {
            return None;
        }
        RepoKey::new(&self.host, path).ok()
    }

    pub fn clone_url(&self, repo: &RepoKey, protocol: GitProtocol) -> String {
        match protocol {
            GitProtocol::Ssh => match self.ssh_port {
                Some(port) => format!(
                    "ssh://{}@{}:{port}/{}.git",
                    self.ssh_user,
                    self.hostname,
                    encoded_path(repo.path())
                ),
                None => format!("{}@{}:{}.git", self.ssh_user, self.hostname, repo.path()),
            },
            GitProtocol::Https => format!("{}/{}.git", self.web_base(), encoded_path(repo.path())),
        }
    }

    pub fn web_url(&self, target: &WebUrlTarget) -> String {
        let base = self.web_base();
        match target {
            WebUrlTarget::Repo(repo) => format!("{base}/{}", encoded_path(repo.path())),
            WebUrlTarget::Subject(s) => {
                let segment = match s.kind {
                    ItemKind::PullRequest => "merge_requests",
                    ItemKind::Issue => "issues",
                };
                format!(
                    "{base}/{}/-/{segment}/{}",
                    encoded_path(s.repo.path()),
                    s.number
                )
            }
            WebUrlTarget::FileLines {
                repo,
                commit,
                path,
                start_line,
                line,
            } => {
                let anchor = if start_line == line {
                    format!("L{line}")
                } else {
                    format!("L{start_line}-{line}")
                };
                format!(
                    "{base}/{}/-/blob/{}/{}#{anchor}",
                    encoded_path(repo.path()),
                    utf8_percent_encode(commit, SEGMENT),
                    encoded_path(path)
                )
            }
            WebUrlTarget::Commit { repo, sha } => format!(
                "{base}/{}/-/commit/{}",
                encoded_path(repo.path()),
                utf8_percent_encode(sha, SEGMENT)
            ),
            WebUrlTarget::User(login) => format!("{base}/{}", utf8_percent_encode(login, SEGMENT)),
            WebUrlTarget::Pipeline { repo, id } => format!(
                "{base}/{}/-/pipelines/{}",
                encoded_path(repo.path()),
                utf8_percent_encode(id, SEGMENT)
            ),
        }
    }

    pub fn parse_web_url(&self, raw: &str) -> Option<ParsedForgeUrl> {
        let url = url::Url::parse(raw.trim()).ok()?;
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let path = self.web_path(&url)?;
        fn subject(route: &str) -> Option<(ItemKind, u64)> {
            let (kind, tail) = route.split_once('/')?;
            let kind = match kind {
                "merge_requests" => ItemKind::PullRequest,
                "issues" => ItemKind::Issue,
                _ => return None,
            };
            let number = tail
                .split('/')
                .next()?
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0)?;
            Some((kind, number))
        }
        let (repo, (kind, number)) = if let Some((repo, route)) = path.split_once("/-/") {
            (repo, subject(route)?)
        } else {
            // Old GitLab links omitted /-/. Take the last numbered subject
            // route so a subgroup named "issues" remains part of the project.
            path.rmatch_indices('/')
                .find_map(|(index, _)| Some((&path[..index], subject(&path[index + 1..])?)))?
        };
        let repo = RepoKey::new(&self.host, &decode_path(repo)?).ok()?;
        let comment_id = url
            .fragment()
            .and_then(|f| f.strip_prefix("note_"))
            .and_then(|id| id.parse::<u64>().ok())
            .filter(|id| *id > 0)
            .map(|id| RemoteId::new(format!("gl:note:{id}")));
        Some(ParsedForgeUrl {
            subject: SubjectKey::new(repo, kind, number),
            comment_id,
        })
    }
}

pub fn parse_remote_url(host: &str, raw: &str) -> Option<RepoKey> {
    GitLabUrls::new(host, None, None, None)?.parse_remote_url(raw)
}

pub fn parse_web_url(host: &str, raw: &str) -> Option<ParsedForgeUrl> {
    GitLabUrls::new(host, None, None, None)?.parse_web_url(raw)
}

pub fn web_url(host: &str, target: &WebUrlTarget) -> String {
    GitLabUrls::new(host, None, None, None)
        .map(|urls| urls.web_url(target))
        .unwrap_or_default()
}

pub fn clone_url(host: &str, repo: &RepoKey, protocol: GitProtocol) -> String {
    GitLabUrls::new(host, None, None, None)
        .map(|urls| urls.clone_url(repo, protocol))
        .unwrap_or_default()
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
    #[test]
    fn a_subpath_installation_distinguishes_its_web_and_ssh_ports() {
        let urls =
            GitLabUrls::new("[::1]:8443", Some("/tools/git"), Some("vcs"), Some(2200)).unwrap();
        let repo = RepoKey::new("[::1]:8443", "Org/issues/merge_requests/App+").unwrap();
        let subject = SubjectKey::new(repo.clone(), ItemKind::PullRequest, 17);
        let web = urls.web_url(&WebUrlTarget::Subject(subject.clone()));
        assert_eq!(
            web,
            "https://[::1]:8443/tools/git/Org/issues/merge_requests/App%2B/-/merge_requests/17"
        );
        for raw in [
            web.clone(),
            web.replace("/-/", "/"),
            format!("{}/diffs", web.replace("/-/", "/")),
        ] {
            assert_eq!(urls.parse_web_url(&raw).unwrap().subject, subject);
        }
        for raw in [
            web.replace(":8443", ":8444"),
            web.replace("/tools/git", "/tools/github"),
            web.replace("/tools/git", ""),
        ] {
            assert!(urls.parse_web_url(&raw).is_none(), "{raw}");
        }
        for (protocol, expected) in [
            (
                GitProtocol::Https,
                "https://[::1]:8443/tools/git/Org/issues/merge_requests/App%2B.git",
            ),
            (
                GitProtocol::Ssh,
                "ssh://vcs@[::1]:2200/Org/issues/merge_requests/App%2B.git",
            ),
        ] {
            assert_eq!(urls.clone_url(&repo, protocol), expected);
            assert_eq!(urls.parse_remote_url(expected), Some(repo.clone()));
        }
        assert!(urls
            .parse_remote_url("ssh://vcs@[::1]:8443/Org/App.git")
            .is_none());
        assert!(urls
            .parse_remote_url("https://[::1]:8443/Org/App.git")
            .is_none());
        assert!(urls
            .parse_remote_url("https://[::1]:8443/tools/git/Org%2fSub/App.git")
            .is_none());
        assert!(urls
            .parse_remote_url("/work/tmp@gitlab.internal.example:Org/App.git")
            .is_none());
        let normal = GitLabUrls::new("[::1]:8443", Some("/tools/git"), None, None).unwrap();
        assert_eq!(
            normal
                .parse_remote_url(&normal.clone_url(&repo, GitProtocol::Ssh))
                .unwrap(),
            repo
        );
    }
    #[test]
    fn direct_url_configuration_rejects_invalid_mounts_and_ssh_parameters() {
        for path in [
            "//elsewhere",
            "/../proxy",
            "/@host:123",
            "/git%2f..",
            "relative",
        ] {
            assert!(
                GitLabUrls::new("gitlab.example", Some(path), None, None).is_none(),
                "{path}"
            );
        }
        assert!(GitLabUrls::new("gitlab.example", None, Some("bad@host"), None).is_none());
        assert!(GitLabUrls::new("gitlab.example", None, None, Some(0)).is_none());
        let urls = GitLabUrls::new("gitlab.example", None, None, None).unwrap();
        assert!(urls
            .parse_remote_url("ssh://git@gitlab.example:2222/org/project")
            .is_none());
    }

    #[test]
    fn file_line_urls_encode_nested_paths_and_preserve_instance_subpaths() {
        let urls = GitLabUrls::new("git.example:443", Some("/work/git"), None, None).unwrap();
        let repo = RepoKey::new(&urls.host, "A/B/C").unwrap();
        for (start, end, fragment) in [(1, 1, "L1"), (2, 6, "L2-6")] {
            let link = urls.web_url(&WebUrlTarget::FileLines {
                repo: repo.clone(),
                commit: "add/file".into(),
                path: "a b/c#d".into(),
                start_line: start,
                line: end,
            });
            assert!(link.ends_with(&format!(
                "/work/git/A/B/C/-/blob/add%2Ffile/a%20b/c%23d#{fragment}"
            )));
        }
    }
}
