//! GitLab URL, remote, and nested-group project-path encoding helpers.

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use perch_core::{ForgeKind, GitProtocol, RepoKey};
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

pub(super) struct GitLabUrls {
    remote: perch_forge::GitRemoteUrls,
    plain_http: bool,
}

impl GitLabUrls {
    pub fn new(
        host: &str,
        web_path: Option<&str>,
        ssh_user: Option<&str>,
        ssh_port: Option<u16>,
    ) -> Option<Self> {
        perch_forge::GitRemoteUrls::new(host, web_path, ssh_user, ssh_port).map(|remote| Self {
            remote,
            plain_http: false,
        })
    }

    pub fn host(&self) -> &str {
        self.remote.host()
    }

    pub fn web_base(&self) -> String {
        perch_forge::web::dialect(ForgeKind::GitLab).web_base(&self.remote, self.plain_http)
    }

    /// An explicit plaintext API on this same web authority also serves the
    /// instance's issue links. An HTTP reverse proxy on another host does not.
    pub fn with_api_origin(mut self, api: Option<&str>) -> Self {
        let local = url::Url::parse(&format!("http://{}", self.host())).ok();
        let api = api.and_then(|raw| url::Url::parse(raw).ok());
        if api.zip(local).is_some_and(|(api, web)| {
            api.username().is_empty() && api.password().is_none() && api.origin() == web.origin()
        }) {
            self.plain_http = true;
        }
        self
    }

    pub fn parse_remote_url(&self, raw: &str) -> Option<RepoKey> {
        perch_forge::web::dialect(ForgeKind::GitLab).parse_remote_url(&self.remote, raw)
    }

    pub fn clone_url(&self, repo: &RepoKey, protocol: GitProtocol) -> String {
        perch_forge::web::dialect(ForgeKind::GitLab).clone_url(&self.remote, repo, protocol)
    }

    pub fn web_url(&self, target: &WebUrlTarget) -> String {
        perch_forge::web::dialect(ForgeKind::GitLab).web_url(&self.remote, self.plain_http, target)
    }

    pub fn parse_web_url(&self, raw: &str) -> Option<ParsedForgeUrl> {
        let url = perch_forge::web::browser_url(raw)?;
        let subject =
            perch_forge::web::dialect(ForgeKind::GitLab).parse_web_url(&self.remote, &url)?;
        // A note's link names it by `note_N`.
        let comment_id = url
            .fragment()
            .and_then(|f| f.strip_prefix("note_"))
            .and_then(|id| id.parse::<u64>().ok())
            .filter(|id| *id > 0)
            .map(|id| perch_core::RemoteId::new(format!("gl:note:{id}")));
        Some(ParsedForgeUrl {
            subject,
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
    use perch_core::{ItemKind, RemoteId, SubjectKey};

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
            web.strip_prefix("https://").unwrap().to_string(),
            web.strip_prefix("https://").unwrap().replace("/-/", "/"),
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
        let repo = RepoKey::new(urls.host(), "A/B/C").unwrap();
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
