//! Unified per-kind web/git URL dialect table shared by adapters, the engine,
//! cache permalink resolution, and the UI without requiring network state.

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use perch_core::{
    comments::{anchor_from_permalink, encoded_file_path},
    Anchor, ForgeKind, GitProtocol, ItemKind, RepoKey, ReviewComment, SubjectKey,
};
use url::Url;

use crate::preview::{is_sha, parse_line_fragment, positive_u64, positive_usize, Target};
use crate::{decode_url_path, encode_url_path, GitRemoteUrls, WebUrlTarget};

const SEGMENT: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

const SHORT_SHA_LEN: usize = 7;

fn encode_segment(segment: &str) -> String {
    utf8_percent_encode(segment, SEGMENT).to_string()
}

fn two_segment_parts(repo: &RepoKey) -> Option<(String, String)> {
    repo.path()
        .split_once('/')
        .filter(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('/'))
        .map(|(a, b)| (encode_url_path(a), encode_url_path(b)))
}

fn is_valid_two_segments(repo: &RepoKey) -> bool {
    repo.path()
        .split_once('/')
        .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('/'))
}

fn format_line_range(
    start_line: Option<u32>,
    line: Option<u32>,
    prefix: &str,
    end_prefix: &str,
) -> Option<String> {
    match (start_line, line) {
        (Some(s), Some(e)) if s != e => Some(format!("{prefix}{s}-{end_prefix}{e}")),
        (Some(l), _) | (None, Some(l)) => Some(format!("{prefix}{l}")),
        (None, None) => None,
    }
}

fn short_sha_word(sha: &str) -> String {
    sha.chars()
        .take(SHORT_SHA_LEN)
        .collect::<String>()
        .to_ascii_lowercase()
}

fn slug_words(word: &str) -> Vec<String> {
    word.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// A location within a subject's conversation. GitHub numbers reviews,
/// inline comments and conversation comments separately. GitLab and
/// Bitbucket use one comment namespace for both kinds of comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentTarget {
    Comment(u64),
    Review(u64),
    ReviewComment(u64),
}

/// Per-forge URL dialect: formatting, parsing, hover preview routing, and
/// inline file-permalink anchor recovery.
pub trait WebDialect: Send + Sync {
    fn kind(&self) -> ForgeKind;

    fn default_ssh_port(&self) -> Option<u16> {
        None
    }

    fn https_clone_prefix(&self) -> &'static str {
        ""
    }

    /// Construct an endpoint wrapper using this dialect's default SSH port.
    fn endpoint(
        &self,
        host: &str,
        web_base_path: Option<&str>,
        ssh_user: Option<&str>,
        ssh_port: Option<u16>,
    ) -> Option<GitRemoteUrls> {
        GitRemoteUrls::new(
            host,
            web_base_path,
            ssh_user,
            ssh_port.or_else(|| self.default_ssh_port()),
        )
    }

    fn web_base(&self, endpoint: &GitRemoteUrls, plain_http: bool) -> String {
        let base = endpoint.web_base();
        if plain_http && perch_core::config::permits_http_web_links(endpoint.host()) {
            base.replacen("https://", "http://", 1)
        } else {
            base
        }
    }

    fn clone_url(
        &self,
        endpoint: &GitRemoteUrls,
        repo: &RepoKey,
        protocol: GitProtocol,
        plain_http: bool,
    ) -> String {
        endpoint.clone_url(repo, protocol, self.https_clone_prefix(), plain_http)
    }

    fn parse_remote_url(&self, endpoint: &GitRemoteUrls, raw: &str) -> Option<RepoKey>;

    /// Generate a browser URL for `target`, falling back to `""` when the
    /// target is inapplicable to this forge.
    fn web_url(&self, endpoint: &GitRemoteUrls, plain_http: bool, target: &WebUrlTarget) -> String {
        self.try_web_url(endpoint, plain_http, target)
            .unwrap_or_default()
    }

    /// Generate a browser URL for `target`, returning `None` when the target
    /// cannot be represented on this forge (for example, `Local` or an invalid repo).
    fn try_web_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        target: &WebUrlTarget,
    ) -> Option<String>;

    /// Generate a file blob URL at `commit` and optional line range.
    #[allow(clippy::too_many_arguments)]
    fn file_blob_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        repo: &RepoKey,
        commit: &str,
        path: &str,
        start_line: Option<u32>,
        line: Option<u32>,
    ) -> Option<String>;

    /// The subject a web link names. The comment its fragment may name is
    /// the adapter's to read (`Forge::parse_web_url`), which alone mints
    /// its forge's `RemoteId`s.
    fn parse_web_url(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<SubjectKey>;

    fn parse_repository_url(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<RepoKey>;

    fn parse_preview_target(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<Target>;

    fn file_anchor<'a>(&self, comment: &'a ReviewComment, head: &str) -> Option<(Anchor, &'a str)>;

    /// Tokenized branch-slug words extracted from non-subject web URLs (CI runs, commits).
    fn parse_work_ref(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<Vec<String>>;

    /// Whether repositories under this forge dialect allow nested subgroup paths.
    fn allows_nested_repo_paths(&self) -> bool {
        false
    }

    /// Whether owner segments in shorthand cross-repository references may contain dots or underscores.
    fn allows_dotted_owner(&self) -> bool {
        true
    }

    /// Subject kind addressed by a Markdown shorthand reference sigil (`#` or `!`).
    fn subject_kind_for_sigil(&self, sigil: char) -> Option<ItemKind> {
        match sigil {
            '#' => Some(ItemKind::Issue),
            _ => None,
        }
    }

    /// The location named by a subject link, for navigation within the page.
    fn comment_target(&self, _url: &Url) -> Option<CommentTarget> {
        None
    }

    /// Whether a canonical subject URL points to a comment (`Some(true)`), the
    /// subject itself (`Some(false)`), or an unrelated fragment (`None`).
    fn is_comment_target(&self, url: &Url) -> Option<bool> {
        if self.comment_target(url).is_some() {
            Some(true)
        } else {
            url.fragment().is_none().then_some(false)
        }
    }

    /// Canonical profile/team/group URL for a Markdown `@mention` label without its leading `@`.
    fn mention_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        login: &str,
    ) -> Option<String> {
        self.try_web_url(endpoint, plain_http, &WebUrlTarget::User(login.to_owned()))
    }
}

/// Whether `(kind, host)` identifies the public `github.com` host used for Perch's own releases.
pub fn is_public_github(kind: ForgeKind, host: &str) -> bool {
    kind == ForgeKind::GitHub && host == perch_core::GITHUB_COM
}

/// Hosts recognized as unconfigured public fallback remotes when no configured
/// forge account owns the host.
pub const UNCONFIGURED_PUBLIC_HOSTS: &[&str] = &[
    perch_core::GITHUB_COM,
    perch_core::GITLAB_COM,
    "bitbucket.org",
];

/// Default public host (`github.com`) when no explicit host is supplied.
pub fn default_public_host() -> &'static str {
    UNCONFIGURED_PUBLIC_HOSTS[0]
}

/// Whether `host` matches an unconfigured public fallback host.
pub fn is_unconfigured_public_host(host: &str) -> bool {
    UNCONFIGURED_PUBLIC_HOSTS
        .iter()
        .any(|public| public.eq_ignore_ascii_case(host))
}

/// Forge kind implied by an unconfigured public fallback host.
pub fn unconfigured_public_kind(host: &str) -> Option<ForgeKind> {
    if host.eq_ignore_ascii_case(perch_core::GITLAB_COM) {
        Some(ForgeKind::GitLab)
    } else if host.eq_ignore_ascii_case("bitbucket.org") {
        Some(ForgeKind::BitbucketCloud)
    } else {
        host.eq_ignore_ascii_case(perch_core::GITHUB_COM)
            .then_some(ForgeKind::GitHub)
    }
}

/// Default SSH port for Bitbucket Data Center instances.
pub const BITBUCKET_DC_SSH_PORT: u16 = 7999;

/// Display name for a well-known implicit public host before configuration loads.
pub fn public_host_display_name(host: &str) -> Option<&'static str> {
    unconfigured_public_kind(host).map(|kind| kind.descriptor().display_name)
}

/// Issue web URL fallback for an unconfigured implicit public host when an
/// older cached issue row lacks `html_url`.
pub fn fallback_public_issue_url(repo: &RepoKey, number: u64) -> Option<String> {
    let kind = unconfigured_public_kind(repo.host())?;
    let endpoint = GitRemoteUrls::new(repo.host(), None, None, None)?;
    dialect(kind).try_web_url(
        &endpoint,
        false,
        &WebUrlTarget::Subject(SubjectKey::new(repo.clone(), ItemKind::Issue, number)),
    )
}

struct GitHubDialect;
struct GitLabDialect;
struct BitbucketCloudDialect;
struct BitbucketDataCenterDialect;
struct LocalDialect;

static GITHUB_DIALECT: GitHubDialect = GitHubDialect;
static GITLAB_DIALECT: GitLabDialect = GitLabDialect;
static BITBUCKET_CLOUD_DIALECT: BitbucketCloudDialect = BitbucketCloudDialect;
static BITBUCKET_DC_DIALECT: BitbucketDataCenterDialect = BitbucketDataCenterDialect;
static LOCAL_DIALECT: LocalDialect = LocalDialect;

/// Look up the static web URL dialect for `kind`.
pub fn dialect(kind: ForgeKind) -> &'static dyn WebDialect {
    match kind {
        ForgeKind::GitHub => &GITHUB_DIALECT,
        ForgeKind::GitLab => &GITLAB_DIALECT,
        ForgeKind::BitbucketCloud => &BITBUCKET_CLOUD_DIALECT,
        ForgeKind::BitbucketDataCenter => &BITBUCKET_DC_DIALECT,
        ForgeKind::Local => &LOCAL_DIALECT,
    }
}

impl WebDialect for GitHubDialect {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn parse_remote_url(&self, endpoint: &GitRemoteUrls, raw: &str) -> Option<RepoKey> {
        let key = endpoint.parse_remote_url(raw, "")?;
        is_valid_two_segments(&key).then_some(key)
    }

    fn allows_dotted_owner(&self) -> bool {
        false
    }

    fn comment_target(&self, url: &Url) -> Option<CommentTarget> {
        let fragment = url.fragment()?;
        if let Some(id) = fragment.strip_prefix("issuecomment-") {
            positive_u64(id).map(CommentTarget::Comment)
        } else if let Some(id) = fragment.strip_prefix("pullrequestreview-") {
            positive_u64(id).map(CommentTarget::Review)
        } else if let Some(id) = fragment
            .strip_prefix("discussion_r")
            .or_else(|| fragment.strip_prefix('r'))
        {
            positive_u64(id).map(CommentTarget::ReviewComment)
        } else {
            None
        }
    }

    fn mention_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        login: &str,
    ) -> Option<String> {
        match login.split_once('/') {
            Some((org, team)) => Some(format!(
                "{}/orgs/{org}/teams/{team}",
                self.web_base(endpoint, plain_http)
            )),
            None => self.try_web_url(endpoint, plain_http, &WebUrlTarget::User(login.to_owned())),
        }
    }

    fn try_web_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        target: &WebUrlTarget,
    ) -> Option<String> {
        let base = self.web_base(endpoint, plain_http);
        Some(match target {
            WebUrlTarget::Repo(r) => format!("{base}/{}", encode_url_path(r.path())),
            WebUrlTarget::Subject(s) => match s.kind {
                ItemKind::PullRequest => {
                    format!(
                        "{base}/{}/pull/{}",
                        encode_url_path(s.repo.path()),
                        s.number
                    )
                }
                ItemKind::Issue => {
                    format!(
                        "{base}/{}/issues/{}",
                        encode_url_path(s.repo.path()),
                        s.number
                    )
                }
            },
            WebUrlTarget::Commit { repo, sha } => format!(
                "{base}/{}/commit/{}",
                encode_url_path(repo.path()),
                encode_segment(sha)
            ),
            WebUrlTarget::PullCommit { subject, sha } => match subject.kind {
                ItemKind::PullRequest => format!(
                    "{base}/{}/pull/{}/commits/{}",
                    encode_url_path(subject.repo.path()),
                    subject.number,
                    encode_segment(sha)
                ),
                ItemKind::Issue => format!(
                    "{base}/{}/commit/{}",
                    encode_url_path(subject.repo.path()),
                    encode_segment(sha)
                ),
            },
            WebUrlTarget::SubjectChecks(s) => match s.kind {
                ItemKind::PullRequest => format!(
                    "{base}/{}/pull/{}/checks",
                    encode_url_path(s.repo.path()),
                    s.number
                ),
                ItemKind::Issue => format!(
                    "{base}/{}/issues/{}",
                    encode_url_path(s.repo.path()),
                    s.number
                ),
            },
            WebUrlTarget::SubjectConflicts(s) => match s.kind {
                ItemKind::PullRequest => format!(
                    "{base}/{}/pull/{}/conflicts",
                    encode_url_path(s.repo.path()),
                    s.number
                ),
                ItemKind::Issue => format!(
                    "{base}/{}/issues/{}",
                    encode_url_path(s.repo.path()),
                    s.number
                ),
            },
            WebUrlTarget::FileLines {
                repo,
                commit,
                path,
                start_line,
                line,
            } => self.file_blob_url(
                endpoint,
                plain_http,
                repo,
                commit,
                path,
                Some(*start_line),
                Some(*line),
            )?,
            WebUrlTarget::User(login) => {
                if login.is_empty() || login.contains('/') {
                    return None;
                }
                if login == "Copilot" {
                    format!("{base}/apps/copilot-pull-request-reviewer")
                } else if let Some(app) = login.strip_suffix("[bot]") {
                    format!("{base}/apps/{app}")
                } else {
                    format!("{base}/{login}")
                }
            }
            WebUrlTarget::Pipeline { repo, id } => {
                format!("{base}/{}/actions/runs/{id}", encode_url_path(repo.path()))
            }
            WebUrlTarget::Discussion { repo, number } => format!(
                "{base}/{}/discussions/{number}",
                encode_url_path(repo.path())
            ),
            WebUrlTarget::Releases(repo) => {
                format!("{base}/{}/releases", encode_url_path(repo.path()))
            }
            WebUrlTarget::Actions(repo) => {
                format!("{base}/{}/actions", encode_url_path(repo.path()))
            }
            WebUrlTarget::SecurityAlerts(repo) => format!(
                "{base}/{}/security/dependabot",
                encode_url_path(repo.path())
            ),
        })
    }

    fn file_blob_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        repo: &RepoKey,
        commit: &str,
        path: &str,
        start_line: Option<u32>,
        line: Option<u32>,
    ) -> Option<String> {
        let base = self.web_base(endpoint, plain_http);
        let url = format!(
            "{base}/{}/blob/{}/{}",
            encode_url_path(repo.path()),
            encode_segment(commit),
            encoded_file_path(path)
        );
        match format_line_range(start_line, line, "L", "L") {
            Some(fragment) => Some(format!("{url}#{fragment}")),
            None => Some(url),
        }
    }

    fn parse_web_url(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<SubjectKey> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let parts: Vec<_> = endpoint.web_path(url)?.split('/').collect();
        let (owner, repo, item_kind, number) = match parts.as_slice() {
            [owner, repo, "pull" | "pulls", number, ..] => {
                (*owner, *repo, ItemKind::PullRequest, *number)
            }
            [owner, repo, "issues", number, ..] => (*owner, *repo, ItemKind::Issue, *number),
            _ => return None,
        };
        if owner.is_empty() || repo.is_empty() {
            return None;
        }
        let repo = RepoKey::new(
            endpoint.host(),
            &decode_url_path(&format!("{owner}/{repo}"))?,
        )
        .ok()?;
        let number = positive_u64(number)?;
        Some(SubjectKey::new(repo, item_kind, number))
    }

    fn parse_repository_url(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<RepoKey> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let path = endpoint.web_path(url)?.trim_end_matches('/');
        let (owner, repo) = path.split_once('/')?;
        if owner.is_empty() || repo.is_empty() || repo.contains('/') {
            return None;
        }
        RepoKey::new(endpoint.host(), &decode_url_path(path)?).ok()
    }

    fn parse_preview_target(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<Target> {
        crate::preview::github_on_endpoint(endpoint, url)
    }

    fn file_anchor<'a>(&self, comment: &'a ReviewComment, head: &str) -> Option<(Anchor, &'a str)> {
        let (repo, _) = comment.html_url.rsplit_once("/pull/")?;
        anchor_from_permalink(comment, head, &format!("{repo}/blob/"))
    }

    fn parse_work_ref(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<Vec<String>> {
        let relative = endpoint.web_path(url)?;
        let segments: Vec<_> = relative.trim_matches('/').split('/').collect();
        match segments.as_slice() {
            [_, _, "actions", "runs", n, ..] => Some(slug_words(&format!("ci {n}"))),
            [_, _, "commit", sha, ..] => {
                Some(slug_words(&format!("commit {}", short_sha_word(sha))))
            }
            _ => None,
        }
    }
}

impl WebDialect for GitLabDialect {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn parse_remote_url(&self, endpoint: &GitRemoteUrls, raw: &str) -> Option<RepoKey> {
        endpoint.parse_remote_url(raw, "")
    }

    fn allows_nested_repo_paths(&self) -> bool {
        true
    }

    fn subject_kind_for_sigil(&self, sigil: char) -> Option<ItemKind> {
        match sigil {
            '!' => Some(ItemKind::PullRequest),
            '#' => Some(ItemKind::Issue),
            _ => None,
        }
    }

    fn comment_target(&self, url: &Url) -> Option<CommentTarget> {
        positive_u64(url.fragment()?.strip_prefix("note_")?).map(CommentTarget::Comment)
    }

    fn mention_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        login: &str,
    ) -> Option<String> {
        if login.contains('/') {
            Some(format!(
                "{}/{}",
                self.web_base(endpoint, plain_http),
                encode_url_path(login)
            ))
        } else {
            self.try_web_url(endpoint, plain_http, &WebUrlTarget::User(login.to_owned()))
        }
    }

    fn try_web_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        target: &WebUrlTarget,
    ) -> Option<String> {
        let base = self.web_base(endpoint, plain_http);
        Some(match target {
            WebUrlTarget::Repo(repo) => format!("{base}/{}", encode_url_path(repo.path())),
            WebUrlTarget::Subject(s) => {
                let segment = match s.kind {
                    ItemKind::PullRequest => "merge_requests",
                    ItemKind::Issue => "issues",
                };
                format!(
                    "{base}/{}/-/{segment}/{}",
                    encode_url_path(s.repo.path()),
                    s.number
                )
            }
            WebUrlTarget::Commit { repo, sha } => format!(
                "{base}/{}/-/commit/{}",
                encode_url_path(repo.path()),
                encode_segment(sha)
            ),
            WebUrlTarget::PullCommit { subject, sha } => format!(
                "{base}/{}/-/commit/{}",
                encode_url_path(subject.repo.path()),
                encode_segment(sha)
            ),
            WebUrlTarget::SubjectChecks(s) => match s.kind {
                ItemKind::PullRequest => format!(
                    "{base}/{}/-/merge_requests/{}/pipelines",
                    encode_url_path(s.repo.path()),
                    s.number
                ),
                ItemKind::Issue => format!(
                    "{base}/{}/-/issues/{}",
                    encode_url_path(s.repo.path()),
                    s.number
                ),
            },
            WebUrlTarget::SubjectConflicts(s) => match s.kind {
                ItemKind::PullRequest => format!(
                    "{base}/{}/-/merge_requests/{}/conflicts",
                    encode_url_path(s.repo.path()),
                    s.number
                ),
                ItemKind::Issue => format!(
                    "{base}/{}/-/issues/{}",
                    encode_url_path(s.repo.path()),
                    s.number
                ),
            },
            WebUrlTarget::FileLines {
                repo,
                commit,
                path,
                start_line,
                line,
            } => self.file_blob_url(
                endpoint,
                plain_http,
                repo,
                commit,
                path,
                Some(*start_line),
                Some(*line),
            )?,
            WebUrlTarget::User(login) => {
                if login.is_empty() || login.contains('/') {
                    return None;
                }
                format!("{base}/{}", encode_segment(login))
            }
            WebUrlTarget::Pipeline { repo, id } => format!(
                "{base}/{}/-/pipelines/{}",
                encode_url_path(repo.path()),
                encode_segment(id)
            ),
            WebUrlTarget::Discussion { repo, .. } => {
                format!("{base}/{}", encode_url_path(repo.path()))
            }
            WebUrlTarget::Releases(repo) => {
                format!("{base}/{}/-/releases", encode_url_path(repo.path()))
            }
            WebUrlTarget::Actions(repo) => {
                format!("{base}/{}/-/pipelines", encode_url_path(repo.path()))
            }
            WebUrlTarget::SecurityAlerts(repo) => format!(
                "{base}/{}/-/security/vulnerability_report",
                encode_url_path(repo.path())
            ),
        })
    }

    fn file_blob_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        repo: &RepoKey,
        commit: &str,
        path: &str,
        start_line: Option<u32>,
        line: Option<u32>,
    ) -> Option<String> {
        let base = self.web_base(endpoint, plain_http);
        let url = format!(
            "{base}/{}/-/blob/{}/{}",
            encode_url_path(repo.path()),
            encode_segment(commit),
            encoded_file_path(path)
        );
        match format_line_range(start_line, line, "L", "") {
            Some(fragment) => Some(format!("{url}#{fragment}")),
            None => Some(url),
        }
    }

    fn parse_web_url(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<SubjectKey> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        crate::preview::gitlab_on_endpoint(endpoint, url)
    }

    fn parse_repository_url(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<RepoKey> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let path = decode_url_path(endpoint.web_path(url)?.trim_end_matches('/'))?;
        if !crate::preview::is_gitlab_project_path(&path) {
            return None;
        }
        RepoKey::new(endpoint.host(), &path).ok()
    }

    fn parse_preview_target(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<Target> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        if let Some(subject) = crate::preview::gitlab_on_endpoint(endpoint, url) {
            let repo = subject.repo;
            let number = subject.number;
            return Some(match subject.kind {
                ItemKind::Issue => Target::Subject { repo, number },
                ItemKind::PullRequest => Target::ChangeRequest { repo, number },
            });
        }
        let web_path = endpoint.web_path(url)?.trim_end_matches('/');
        if let Some((repo_raw, route)) = web_path.split_once("/-/") {
            let repo_path = decode_url_path(repo_raw)?;
            if !crate::preview::is_gitlab_project_path(&repo_path) {
                return None;
            }
            let repo = RepoKey::new(endpoint.host(), &repo_path).ok()?;
            let parts: Vec<_> = route.split('/').filter(|p| !p.is_empty()).collect();
            return match parts.as_slice() {
                ["commit", sha, ..] if is_sha(sha) => Some(Target::Commit {
                    repo,
                    sha: sha.to_ascii_lowercase(),
                }),
                ["blob", rev, file_parts @ ..] if !file_parts.is_empty() => {
                    let raw_path = file_parts.join("/");
                    let file_path = percent_encoding::percent_decode_str(&raw_path)
                        .decode_utf8_lossy()
                        .into_owned();
                    let rev = percent_encoding::percent_decode_str(rev)
                        .decode_utf8_lossy()
                        .into_owned();
                    let (line, end_line) = url.fragment().map_or((None, None), parse_line_fragment);
                    Some(Target::Blob {
                        repo,
                        rev,
                        path: file_path,
                        line,
                        end_line,
                    })
                }
                _ => None,
            };
        }
        let parts: Vec<_> = web_path.split('/').filter(|p| !p.is_empty()).collect();
        if let [owner, name] = parts.as_slice() {
            if !is_reserved_gitlab_namespace(owner) {
                let path = decode_url_path(&format!("{owner}/{name}"))?;
                if crate::preview::is_gitlab_project_path(&path) {
                    return RepoKey::new(endpoint.host(), &path)
                        .ok()
                        .map(|repo| Target::Repository { repo });
                }
            }
        }
        None
    }

    fn file_anchor<'a>(&self, comment: &'a ReviewComment, head: &str) -> Option<(Anchor, &'a str)> {
        let (repo, _) = comment.html_url.rsplit_once("/-/merge_requests/")?;
        anchor_from_permalink(comment, head, &format!("{repo}/-/blob/"))
    }

    fn parse_work_ref(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<Vec<String>> {
        let relative = endpoint.web_path(url)?;
        let segments: Vec<_> = relative.trim_matches('/').split('/').collect();
        match segments.as_slice() {
            [.., "-", "pipelines", n] => Some(slug_words(&format!("ci {n}"))),
            [.., "-", "commit", sha] => {
                Some(slug_words(&format!("commit {}", short_sha_word(sha))))
            }
            _ => None,
        }
    }
}

impl WebDialect for BitbucketCloudDialect {
    fn kind(&self) -> ForgeKind {
        ForgeKind::BitbucketCloud
    }

    fn parse_remote_url(&self, endpoint: &GitRemoteUrls, raw: &str) -> Option<RepoKey> {
        let key = endpoint.parse_remote_url(raw, "")?;
        is_valid_two_segments(&key).then_some(key)
    }

    fn subject_kind_for_sigil(&self, sigil: char) -> Option<ItemKind> {
        match sigil {
            '#' => Some(ItemKind::PullRequest),
            _ => None,
        }
    }

    fn comment_target(&self, url: &Url) -> Option<CommentTarget> {
        positive_u64(url.fragment()?.strip_prefix("comment-")?).map(CommentTarget::Comment)
    }

    fn mention_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        login: &str,
    ) -> Option<String> {
        self.try_web_url(
            endpoint,
            plain_http,
            &WebUrlTarget::User(login.trim_matches(['{', '}']).to_owned()),
        )
    }

    fn try_web_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        target: &WebUrlTarget,
    ) -> Option<String> {
        let base = self.web_base(endpoint, plain_http);
        let repo_url = |r: &RepoKey| {
            let (ns, slug) = two_segment_parts(r)?;
            Some(format!("{base}/{ns}/{slug}"))
        };
        match target {
            WebUrlTarget::Repo(r)
            | WebUrlTarget::Discussion { repo: r, .. }
            | WebUrlTarget::Releases(r)
            | WebUrlTarget::Actions(r)
            | WebUrlTarget::SecurityAlerts(r) => repo_url(r),
            WebUrlTarget::Subject(s) => {
                let r = repo_url(&s.repo)?;
                let kind_seg = match s.kind {
                    ItemKind::PullRequest => "pull-requests",
                    ItemKind::Issue => "issues",
                };
                Some(format!("{r}/{kind_seg}/{}", s.number))
            }
            WebUrlTarget::Commit { repo, sha } => {
                repo_url(repo).map(|r| format!("{r}/commits/{}", encode_url_path(sha)))
            }
            WebUrlTarget::PullCommit { subject, sha } => {
                repo_url(&subject.repo).map(|r| format!("{r}/commits/{}", encode_url_path(sha)))
            }
            WebUrlTarget::SubjectChecks(s) | WebUrlTarget::SubjectConflicts(s) => {
                repo_url(&s.repo).map(|r| format!("{r}/pull-requests/{}", s.number))
            }
            WebUrlTarget::FileLines {
                repo,
                commit,
                path,
                start_line,
                line,
            } => self.file_blob_url(
                endpoint,
                plain_http,
                repo,
                commit,
                path,
                Some(*start_line),
                Some(*line),
            ),
            WebUrlTarget::User(login) => {
                if login.is_empty() || login.contains('/') {
                    return None;
                }
                Some(format!("{base}/{}", encode_url_path(login)))
            }
            WebUrlTarget::Pipeline { repo, id } => {
                repo_url(repo).map(|r| format!("{r}/pipelines/results/{id}"))
            }
        }
    }

    fn file_blob_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        repo: &RepoKey,
        commit: &str,
        path: &str,
        start_line: Option<u32>,
        line: Option<u32>,
    ) -> Option<String> {
        let base = self.web_base(endpoint, plain_http);
        let (ns, slug) = two_segment_parts(repo)?;
        let url = format!(
            "{base}/{ns}/{slug}/src/{}/{}",
            encode_url_path(commit),
            encoded_file_path(path)
        );
        match format_line_range(start_line, line, "lines-", "") {
            Some(fragment) => Some(format!("{url}#{fragment}")),
            None => Some(url),
        }
    }

    fn parse_web_url(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<SubjectKey> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let parts: Vec<_> = endpoint.web_path(url)?.split('/').collect();
        let (owner, repo, item_kind, number) = match parts.as_slice() {
            [owner, repo, "pull-requests", number, ..] => {
                (*owner, *repo, ItemKind::PullRequest, *number)
            }
            _ => return None,
        };
        if owner.is_empty() || repo.is_empty() {
            return None;
        }
        let repo = RepoKey::new(
            endpoint.host(),
            &decode_url_path(&format!("{owner}/{repo}"))?,
        )
        .ok()?;
        let number = positive_u64(number)?;
        Some(SubjectKey::new(repo, item_kind, number))
    }

    fn parse_repository_url(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<RepoKey> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let path = endpoint.web_path(url)?.trim_end_matches('/');
        let (owner, repo) = path.split_once('/')?;
        if owner.is_empty() || repo.is_empty() || repo.contains('/') {
            return None;
        }
        RepoKey::new(endpoint.host(), &decode_url_path(path)?).ok()
    }

    fn parse_preview_target(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<Target> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let parts: Vec<_> = endpoint
            .web_path(url)?
            .split('/')
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() < 2 || is_reserved_bitbucket_cloud_owner(parts[0]) {
            return None;
        }
        let repo_path = decode_url_path(&format!("{}/{}", parts[0], parts[1]))?;
        let repo = RepoKey::new(endpoint.host(), &repo_path).ok()?;
        match parts.as_slice() {
            [_, _] => Some(Target::Repository { repo }),
            [_, _, "pull-requests", num, ..] => Some(Target::ChangeRequest {
                repo,
                number: positive_u64(num)?,
            }),
            [_, _, "commits", sha, ..] if is_sha(sha) => Some(Target::Commit {
                repo,
                sha: sha.to_ascii_lowercase(),
            }),
            [_, _, "src", rev, file_parts @ ..] if !file_parts.is_empty() => {
                let raw_path = file_parts.join("/");
                let file_path = percent_encoding::percent_decode_str(&raw_path)
                    .decode_utf8_lossy()
                    .into_owned();
                let rev = percent_encoding::percent_decode_str(rev)
                    .decode_utf8_lossy()
                    .into_owned();
                let (line, end_line) = url
                    .fragment()
                    .and_then(|f| f.strip_prefix("lines-"))
                    .map_or((None, None), parse_plain_line_range);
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

    fn file_anchor<'a>(&self, comment: &'a ReviewComment, head: &str) -> Option<(Anchor, &'a str)> {
        let (repo, _) = comment.html_url.rsplit_once("/pull-requests/")?;
        anchor_from_permalink(comment, head, &format!("{repo}/src/"))
    }

    fn parse_work_ref(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<Vec<String>> {
        let relative = endpoint.web_path(url)?;
        let segments: Vec<_> = relative.trim_matches('/').split('/').collect();
        match segments.as_slice() {
            [_, _, "pipelines", "results", n, ..] => Some(slug_words(&format!("ci {n}"))),
            [_, _, "commits", sha, ..] => {
                Some(slug_words(&format!("commit {}", short_sha_word(sha))))
            }
            _ => None,
        }
    }
}

impl WebDialect for BitbucketDataCenterDialect {
    fn kind(&self) -> ForgeKind {
        ForgeKind::BitbucketDataCenter
    }

    fn default_ssh_port(&self) -> Option<u16> {
        Some(BITBUCKET_DC_SSH_PORT)
    }

    fn https_clone_prefix(&self) -> &'static str {
        "scm/"
    }

    fn parse_remote_url(&self, endpoint: &GitRemoteUrls, raw: &str) -> Option<RepoKey> {
        let key = endpoint.parse_remote_url(raw, self.https_clone_prefix())?;
        is_valid_two_segments(&key).then_some(key)
    }

    fn subject_kind_for_sigil(&self, sigil: char) -> Option<ItemKind> {
        match sigil {
            '#' => Some(ItemKind::PullRequest),
            _ => None,
        }
    }

    fn comment_target(&self, url: &Url) -> Option<CommentTarget> {
        if let Some(id) = url
            .query_pairs()
            .find_map(|(key, id)| (key == "commentId").then(|| positive_u64(&id)).flatten())
        {
            return Some(CommentTarget::Comment(id));
        }
        BITBUCKET_CLOUD_DIALECT.comment_target(url)
    }

    fn try_web_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        target: &WebUrlTarget,
    ) -> Option<String> {
        let base = self.web_base(endpoint, plain_http);
        let repo_url = |r: &RepoKey| {
            let (ns, slug) = two_segment_parts(r)?;
            Some(format!("{base}/projects/{ns}/repos/{slug}"))
        };
        match target {
            WebUrlTarget::Repo(r)
            | WebUrlTarget::Pipeline { repo: r, .. }
            | WebUrlTarget::Discussion { repo: r, .. }
            | WebUrlTarget::Releases(r)
            | WebUrlTarget::Actions(r)
            | WebUrlTarget::SecurityAlerts(r) => repo_url(r),
            WebUrlTarget::Subject(s) => match s.kind {
                ItemKind::PullRequest => {
                    repo_url(&s.repo).map(|r| format!("{r}/pull-requests/{}", s.number))
                }
                ItemKind::Issue => None,
            },
            WebUrlTarget::Commit { repo, sha } => {
                repo_url(repo).map(|r| format!("{r}/commits/{}", encode_url_path(sha)))
            }
            WebUrlTarget::PullCommit { subject, sha } => {
                repo_url(&subject.repo).map(|r| format!("{r}/commits/{}", encode_url_path(sha)))
            }
            WebUrlTarget::SubjectChecks(s) | WebUrlTarget::SubjectConflicts(s) => {
                repo_url(&s.repo).map(|r| format!("{r}/pull-requests/{}", s.number))
            }
            WebUrlTarget::FileLines {
                repo,
                commit,
                path,
                start_line,
                line,
            } => self.file_blob_url(
                endpoint,
                plain_http,
                repo,
                commit,
                path,
                Some(*start_line),
                Some(*line),
            ),
            WebUrlTarget::User(login) => {
                if login.is_empty()
                    || login.contains('/')
                    || matches!(login.as_str(), "." | "..")
                    || login.chars().any(char::is_control)
                {
                    return None;
                }
                Some(format!("{base}/users/{}", encode_url_path(login)))
            }
        }
    }

    fn file_blob_url(
        &self,
        endpoint: &GitRemoteUrls,
        plain_http: bool,
        repo: &RepoKey,
        commit: &str,
        path: &str,
        start_line: Option<u32>,
        line: Option<u32>,
    ) -> Option<String> {
        let base = self.web_base(endpoint, plain_http);
        let (ns, slug) = two_segment_parts(repo)?;
        let url = format!(
            "{base}/projects/{ns}/repos/{slug}/browse/{}?at={}",
            encoded_file_path(path),
            encode_url_path(commit)
        );
        match format_line_range(start_line, line, "", "") {
            Some(fragment) => Some(format!("{url}#{fragment}")),
            None => Some(url),
        }
    }

    fn parse_web_url(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<SubjectKey> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let parts: Vec<_> = endpoint.web_path(url)?.split('/').collect();
        let (owner, repo, item_kind, number) = match parts.as_slice() {
            ["projects", owner, "repos", repo, "pull-requests", number, ..] => {
                (*owner, *repo, ItemKind::PullRequest, *number)
            }
            _ => return None,
        };
        if owner.is_empty() || repo.is_empty() {
            return None;
        }
        let repo = RepoKey::new(
            endpoint.host(),
            &decode_url_path(&format!("{owner}/{repo}"))?,
        )
        .ok()?;
        let number = positive_u64(number)?;
        Some(SubjectKey::new(repo, item_kind, number))
    }

    fn parse_repository_url(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<RepoKey> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let path = endpoint.web_path(url)?.trim_end_matches('/');
        let parts: Vec<_> = path.split('/').collect();
        let (owner, repo) = match parts.as_slice() {
            ["projects", owner, "repos", repo]
            | ["projects", owner, "repos", repo, "browse"]
            | ["scm", owner, repo] => (owner, repo),
            _ => return None,
        };
        let key = decode_url_path(&format!("{owner}/{repo}"))?;
        RepoKey::new(endpoint.host(), &key).ok()
    }

    fn parse_preview_target(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<Target> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let parts: Vec<_> = endpoint
            .web_path(url)?
            .split('/')
            .filter(|p| !p.is_empty())
            .collect();
        let (owner, repo_name) = match parts.as_slice() {
            ["projects", owner, "repos", repo, ..] | ["scm", owner, repo] => (*owner, *repo),
            _ => return None,
        };
        let repo_path = decode_url_path(&format!("{owner}/{repo_name}"))?;
        let repo = RepoKey::new(endpoint.host(), &repo_path).ok()?;
        match parts.as_slice() {
            ["projects", _, "repos", _] | ["scm", _, _] => Some(Target::Repository { repo }),
            ["projects", _, "repos", _, "pull-requests", num, ..] => Some(Target::ChangeRequest {
                repo,
                number: positive_u64(num)?,
            }),
            ["projects", _, "repos", _, "commits", sha, ..] if is_sha(sha) => {
                Some(Target::Commit {
                    repo,
                    sha: sha.to_ascii_lowercase(),
                })
            }
            ["projects", _, "repos", _, "browse", file_parts @ ..] if !file_parts.is_empty() => {
                let rev = url
                    .query_pairs()
                    .find_map(|(k, v)| (k == "at" && !v.is_empty()).then(|| v.into_owned()))?;
                let raw_path = file_parts.join("/");
                let file_path = percent_encoding::percent_decode_str(&raw_path)
                    .decode_utf8_lossy()
                    .into_owned();
                let (line, end_line) = url.fragment().map_or((None, None), parse_plain_line_range);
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

    fn file_anchor<'a>(&self, comment: &'a ReviewComment, head: &str) -> Option<(Anchor, &'a str)> {
        let (repo, _) = comment.html_url.rsplit_once("/pull-requests/")?;
        anchor_from_permalink(comment, head, &format!("{repo}/browse/"))
    }

    fn parse_work_ref(&self, endpoint: &GitRemoteUrls, url: &Url) -> Option<Vec<String>> {
        let relative = endpoint.web_path(url)?;
        let segments: Vec<_> = relative.trim_matches('/').split('/').collect();
        match segments.as_slice() {
            ["projects", _, "repos", _, "commits", sha, ..] => {
                Some(slug_words(&format!("commit {}", short_sha_word(sha))))
            }
            _ => None,
        }
    }
}

impl WebDialect for LocalDialect {
    fn kind(&self) -> ForgeKind {
        ForgeKind::Local
    }

    fn endpoint(
        &self,
        _host: &str,
        _web_base_path: Option<&str>,
        _ssh_user: Option<&str>,
        _ssh_port: Option<u16>,
    ) -> Option<GitRemoteUrls> {
        None
    }

    fn parse_remote_url(&self, _endpoint: &GitRemoteUrls, _raw: &str) -> Option<RepoKey> {
        None
    }

    fn subject_kind_for_sigil(&self, _sigil: char) -> Option<ItemKind> {
        None
    }

    fn is_comment_target(&self, _url: &Url) -> Option<bool> {
        None
    }

    fn try_web_url(
        &self,
        _endpoint: &GitRemoteUrls,
        _plain_http: bool,
        _target: &WebUrlTarget,
    ) -> Option<String> {
        None
    }

    fn file_blob_url(
        &self,
        _endpoint: &GitRemoteUrls,
        _plain_http: bool,
        _repo: &RepoKey,
        _commit: &str,
        _path: &str,
        _start_line: Option<u32>,
        _line: Option<u32>,
    ) -> Option<String> {
        None
    }

    fn parse_web_url(&self, _endpoint: &GitRemoteUrls, _url: &Url) -> Option<SubjectKey> {
        None
    }

    fn parse_repository_url(&self, _endpoint: &GitRemoteUrls, _url: &Url) -> Option<RepoKey> {
        None
    }

    fn parse_preview_target(&self, _endpoint: &GitRemoteUrls, _url: &Url) -> Option<Target> {
        None
    }

    fn file_anchor<'a>(
        &self,
        _comment: &'a ReviewComment,
        _head: &str,
    ) -> Option<(Anchor, &'a str)> {
        None
    }

    fn parse_work_ref(&self, _endpoint: &GitRemoteUrls, _url: &Url) -> Option<Vec<String>> {
        None
    }
}

fn parse_plain_line_range(fragment: &str) -> (Option<usize>, Option<usize>) {
    match fragment.split_once('-') {
        Some((start, end)) => {
            let Some(s) = positive_usize(start) else {
                return (None, None);
            };
            let e = positive_usize(end);
            (Some(s), e.filter(|&e| e >= s))
        }
        None => (positive_usize(fragment), None),
    }
}

fn is_reserved_gitlab_namespace(segment: &str) -> bool {
    matches!(
        segment.to_ascii_lowercase().as_str(),
        "-" | "admin"
            | "api"
            | "assets"
            | "ci"
            | "dashboard"
            | "explore"
            | "groups"
            | "help"
            | "import"
            | "jobs"
            | "oauth"
            | "profile"
            | "projects"
            | "public"
            | "root"
            | "search"
            | "snippets"
            | "uploads"
            | "users"
    )
}

fn is_reserved_bitbucket_cloud_owner(segment: &str) -> bool {
    matches!(
        segment.to_ascii_lowercase().as_str(),
        "account"
            | "blog"
            | "dashboard"
            | "enterprise"
            | "features"
            | "plans"
            | "pricing"
            | "product"
            | "repo"
            | "site"
            | "snippets"
            | "socialauth"
            | "support"
            | "users"
            | "workspaces"
    )
}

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
pub fn subject(endpoint: &GitRemoteUrls, kind: ForgeKind, url: &Url) -> Option<SubjectKey> {
    dialect(kind).parse_web_url(endpoint, url)
}

/// Repository home pages and HTTPS clone URLs. GitLab's nested project paths
/// end before its reserved /-/ routes; Bitbucket Data Center has distinct web
/// and clone paths.
pub fn repository(endpoint: &GitRemoteUrls, kind: ForgeKind, url: &Url) -> Option<RepoKey> {
    dialect(kind).parse_repository_url(endpoint, url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::{Anchor, Reactions, ReviewComment, Side};

    fn dummy_comment(html_url: &str) -> ReviewComment {
        ReviewComment {
            remote_id: None,
            handle: None,
            reply_handle: None,
            id: 1,
            pull_request_review_id: None,
            in_reply_to_id: None,
            user: "alice".into(),
            user_avatar_url: String::new(),
            body: String::new(),
            path: "src/lib.rs".into(),
            line: None,
            original_line: None,
            start_line: None,
            original_start_line: None,
            diff_hunk: String::new(),
            side: Side::Right,
            start_side: None,
            commit_id: String::new(),
            original_commit_id: String::new(),
            created_at: "2026-01-01T00:00:00Z".parse().unwrap(),
            updated_at: None,
            html_url: html_url.into(),
            reactions: Reactions::default(),
            viewer_can_delete: false,
            viewer_can_update: false,
        }
    }

    #[test]
    fn comment_links_keep_their_kind_and_number() {
        use CommentTarget::{Comment, Review, ReviewComment};
        use ForgeKind::{BitbucketCloud, BitbucketDataCenter, GitHub, GitLab};

        for (kind, suffix, expected) in [
            (GitHub, "?w=1#issuecomment-123", Comment(123)),
            (GitHub, "#pullrequestreview-123", Review(123)),
            (GitHub, "/files#discussion_r123", ReviewComment(123)),
            (GitHub, "/files#r123", ReviewComment(123)),
            (GitLab, "#note_123", Comment(123)),
            (BitbucketCloud, "#comment-123", Comment(123)),
            (BitbucketDataCenter, "?commentId=123", Comment(123)),
            (BitbucketDataCenter, "#comment-123", Comment(123)),
            (
                BitbucketDataCenter,
                "?commentId=bad#comment-123",
                Comment(123),
            ),
        ] {
            let url = Url::parse(&format!("https://forge.test/item/7{suffix}")).unwrap();
            assert_eq!(dialect(kind).comment_target(&url), Some(expected));
            assert_eq!(dialect(kind).is_comment_target(&url), Some(true));
        }
        for suffix in [
            "",
            "#summary",
            "#issuecomment-0",
            "#discussion_r12x",
            "#r0",
            "#readme",
            "#note_123",
        ] {
            let url = Url::parse(&format!("https://github.com/a/b/pull/7{suffix}")).unwrap();
            assert_eq!(dialect(GitHub).comment_target(&url), None);
            assert_eq!(
                dialect(GitHub).is_comment_target(&url),
                suffix.is_empty().then_some(false)
            );
        }
    }

    #[test]
    fn github_dialect_maps_fragments_and_targets() {
        let d = dialect(ForgeKind::GitHub);
        let ep = d.endpoint("github.com", None, None, None).unwrap();
        let repo = RepoKey::new("github.com", "acme/widgets").unwrap();
        let pr = SubjectKey::new(repo.clone(), ItemKind::PullRequest, 42);

        // The comment a fragment names is the adapter's to name.
        let ic = Url::parse("https://github.com/acme/widgets/issues/42#issuecomment-99").unwrap();
        assert_eq!(
            d.parse_web_url(&ep, &ic),
            Some(SubjectKey::new(repo.clone(), ItemKind::Issue, 42))
        );

        assert_eq!(
            d.web_url(
                &ep,
                false,
                &WebUrlTarget::PullCommit {
                    subject: pr.clone(),
                    sha: "abc1234".into(),
                }
            ),
            "https://github.com/acme/widgets/pull/42/commits/abc1234"
        );
        assert_eq!(
            d.web_url(&ep, false, &WebUrlTarget::SubjectChecks(pr.clone())),
            "https://github.com/acme/widgets/pull/42/checks"
        );
        assert_eq!(
            d.web_url(&ep, false, &WebUrlTarget::SubjectConflicts(pr)),
            "https://github.com/acme/widgets/pull/42/conflicts"
        );
        assert_eq!(
            d.web_url(
                &ep,
                false,
                &WebUrlTarget::Discussion {
                    repo: repo.clone(),
                    number: 7,
                }
            ),
            "https://github.com/acme/widgets/discussions/7"
        );
        assert_eq!(
            d.web_url(&ep, false, &WebUrlTarget::Releases(repo.clone())),
            "https://github.com/acme/widgets/releases"
        );
        assert_eq!(
            d.web_url(&ep, false, &WebUrlTarget::Actions(repo.clone())),
            "https://github.com/acme/widgets/actions"
        );
        assert_eq!(
            d.web_url(&ep, false, &WebUrlTarget::SecurityAlerts(repo.clone())),
            "https://github.com/acme/widgets/security/dependabot"
        );
        assert_eq!(
            d.file_blob_url(
                &ep,
                false,
                &repo,
                "deadbeef",
                "src/lib.rs",
                Some(10),
                Some(15)
            ),
            Some("https://github.com/acme/widgets/blob/deadbeef/src/lib.rs#L10-L15".into())
        );

        let mut comment = dummy_comment("https://github.com/acme/widgets/pull/42#discussion_r77");
        comment.body =
            "https://github.com/acme/widgets/blob/deadbeef/src/lib.rs#L10-L15\nfix here".into();
        assert_eq!(
            d.file_anchor(&comment, "deadbeef"),
            Some((
                Anchor {
                    path: "src/lib.rs".into(),
                    start_line: 10,
                    line: 15,
                    side: Side::Right,
                    commit_sha: "deadbeef".into(),
                },
                "fix here"
            ))
        );
        assert_eq!(
            d.parse_work_ref(
                &ep,
                &Url::parse("https://github.com/acme/widgets/actions/runs/555/job/1").unwrap()
            ),
            Some(vec!["ci".into(), "555".into()])
        );
    }

    #[test]
    fn gitlab_and_bitbucket_dialects_handle_mounts_nested_paths_and_anchors() {
        let gl = dialect(ForgeKind::GitLab);
        let gl_ep = gl
            .endpoint("code.example:8443", Some("/apps/lab"), None, None)
            .unwrap();
        let gl_repo = RepoKey::new("code.example:8443", "org/platform/api").unwrap();
        let gl_mr = SubjectKey::new(gl_repo.clone(), ItemKind::PullRequest, 19);
        assert_eq!(
            gl.web_url(&gl_ep, false, &WebUrlTarget::SubjectChecks(gl_mr.clone())),
            "https://code.example:8443/apps/lab/org/platform/api/-/merge_requests/19/pipelines"
        );
        assert_eq!(
            gl.web_url(&gl_ep, false, &WebUrlTarget::SubjectConflicts(gl_mr)),
            "https://code.example:8443/apps/lab/org/platform/api/-/merge_requests/19/conflicts"
        );
        assert_eq!(
            gl.parse_repository_url(
                &gl_ep,
                &Url::parse("https://code.example:8443/apps/lab/org/platform/api").unwrap()
            ),
            Some(gl_repo.clone())
        );
        assert!(gl
            .parse_repository_url(
                &gl_ep,
                &Url::parse("https://code.example:8443/apps/lab/org/platform/api/-/branches")
                    .unwrap()
            )
            .is_none());
        assert_eq!(
            gl.parse_preview_target(
                &gl_ep,
                &Url::parse(
                    "https://code.example:8443/apps/lab/org/platform/api/-/commit/DEADBEEF"
                )
                .unwrap()
            ),
            Some(Target::Commit {
                repo: gl_repo.clone(),
                sha: "deadbeef".into(),
            })
        );
        assert_eq!(
            gl.parse_work_ref(
                &gl_ep,
                &Url::parse("https://code.example:8443/apps/lab/org/platform/api/-/pipelines/91")
                    .unwrap()
            ),
            Some(vec!["ci".into(), "91".into()])
        );

        let mut gl_comment_with_body = dummy_comment(
            "https://code.example:8443/apps/lab/org/platform/api/-/merge_requests/19#note_1",
        );
        gl_comment_with_body.path = "src/main.rs".into();
        gl_comment_with_body.body =
            "https://code.example:8443/apps/lab/org/platform/api/-/blob/abc1234/src/main.rs#L12-14\nsee line".into();
        let (anchor, body) = gl.file_anchor(&gl_comment_with_body, "abc1234").unwrap();
        assert_eq!(
            anchor,
            Anchor {
                path: "src/main.rs".into(),
                start_line: 12,
                line: 14,
                side: Side::Right,
                commit_sha: "abc1234".into(),
            }
        );
        assert_eq!(body, "see line");

        let bbdc = dialect(ForgeKind::BitbucketDataCenter);
        let bbdc_ep = bbdc.endpoint("bb.example", None, None, None).unwrap();
        let bb_repo = RepoKey::new("bb.example", "PROJ/svc").unwrap();
        assert_eq!(bbdc.default_ssh_port(), Some(7999));
        assert_eq!(
            bbdc.parse_remote_url(&bbdc_ep, "https://bb.example/scm/PROJ/svc.git"),
            Some(bb_repo.clone())
        );
        assert_eq!(
            bbdc.parse_repository_url(
                &bbdc_ep,
                &Url::parse("https://bb.example/projects/PROJ/repos/svc/browse").unwrap()
            ),
            Some(bb_repo.clone())
        );
        assert_eq!(
            bbdc.parse_preview_target(
                &bbdc_ep,
                &Url::parse("https://bb.example/projects/PROJ/repos/svc/browse/src/lib.rs?at=deadbeef#10-20").unwrap()
            ),
            Some(Target::Blob {
                repo: bb_repo.clone(),
                rev: "deadbeef".into(),
                path: "src/lib.rs".into(),
                line: Some(10),
                end_line: Some(20),
            })
        );
        assert!(bbdc
            .parse_preview_target(
                &bbdc_ep,
                &Url::parse("https://bb.example/projects/PROJ/repos/svc/browse/src/lib.rs")
                    .unwrap()
            )
            .is_none());
        assert_eq!(
            bbdc.file_blob_url(
                &bbdc_ep,
                true,
                &bb_repo,
                "deadbeef",
                "src/lib.rs",
                Some(10),
                Some(10)
            ),
            Some(
                "http://bb.example/projects/PROJ/repos/svc/browse/src/lib.rs?at=deadbeef#10".into()
            )
        );
    }

    #[test]
    fn local_dialect_declines_web_urls() {
        let local = dialect(ForgeKind::Local);
        assert!(local.endpoint("local", None, None, None).is_none());
    }

    #[test]
    fn bitbucket_file_anchor_roundtrips_and_preview_respects_nested_and_reserved_paths() {
        // Bitbucket Cloud file_blob_url <-> file_anchor round-trip
        let bb = dialect(ForgeKind::BitbucketCloud);
        let bb_ep = bb.endpoint("bitbucket.org", None, None, None).unwrap();
        let bb_repo = RepoKey::new("bitbucket.org", "team/app").unwrap();
        let bb_blob = bb
            .file_blob_url(
                &bb_ep,
                false,
                &bb_repo,
                "deadbeef",
                "src/lib.rs",
                Some(4),
                Some(9),
            )
            .unwrap();
        assert_eq!(
            bb_blob,
            "https://bitbucket.org/team/app/src/deadbeef/src/lib.rs#lines-4-9"
        );
        let bb_pr = bb
            .try_web_url(
                &bb_ep,
                false,
                &WebUrlTarget::Subject(SubjectKey::new(bb_repo.clone(), ItemKind::PullRequest, 5)),
            )
            .unwrap();
        let mut c = dummy_comment(&bb_pr);
        c.body = format!("{bb_blob}\n\nsee file");
        let (anchor, body) = bb.file_anchor(&c, "deadbeef").unwrap();
        assert_eq!((anchor.start_line, anchor.line), (4, 9));
        assert_eq!(anchor.commit_sha, "deadbeef");
        assert_eq!(body, "see file");

        // Bitbucket Data Center with web_base_path mount (`?at=` round-trip)
        let bbdc = dialect(ForgeKind::BitbucketDataCenter);
        let bbdc_ep = bbdc
            .endpoint("bb.example", Some("/bitbucket"), None, None)
            .unwrap();
        let bbdc_repo = RepoKey::new("bb.example", "PROJ/svc").unwrap();
        let bbdc_blob = bbdc
            .file_blob_url(
                &bbdc_ep,
                false,
                &bbdc_repo,
                "cafe1234",
                "src/main.rs",
                Some(12),
                Some(20),
            )
            .unwrap();
        assert_eq!(
            bbdc_blob,
            "https://bb.example/bitbucket/projects/PROJ/repos/svc/browse/src/main.rs?at=cafe1234#12-20"
        );
        let bbdc_pr = bbdc
            .try_web_url(
                &bbdc_ep,
                false,
                &WebUrlTarget::Subject(SubjectKey::new(
                    bbdc_repo.clone(),
                    ItemKind::PullRequest,
                    8,
                )),
            )
            .unwrap();
        let mut dc_comment = dummy_comment(&bbdc_pr);
        dc_comment.path = "src/main.rs".into();
        dc_comment.body = format!("{bbdc_blob}\n\ndc body");
        let (dc_anchor, dc_body) = bbdc.file_anchor(&dc_comment, "cafe1234").unwrap();
        assert_eq!((dc_anchor.start_line, dc_anchor.line), (12, 20));
        assert_eq!(dc_anchor.commit_sha, "cafe1234");
        assert_eq!(dc_anchor.path, "src/main.rs");
        assert_eq!(dc_body, "dc body");

        // GitLab rejects reserved top-level routes on repository previews while supporting nested groups on /-/ routes
        let gl = dialect(ForgeKind::GitLab);
        let gl_ep = gl.endpoint("gitlab.example", None, None, None).unwrap();
        assert_eq!(
            gl.parse_preview_target(
                &gl_ep,
                &Url::parse("https://gitlab.example/org/app").unwrap()
            ),
            Some(Target::Repository {
                repo: RepoKey::new("gitlab.example", "org/app").unwrap()
            })
        );
        assert_eq!(
            gl.parse_preview_target(
                &gl_ep,
                &Url::parse("https://gitlab.example/org/sub/team/app/-/merge_requests/7").unwrap()
            ),
            Some(Target::ChangeRequest {
                repo: RepoKey::new("gitlab.example", "org/sub/team/app").unwrap(),
                number: 7
            })
        );
        assert!(gl
            .parse_preview_target(
                &gl_ep,
                &Url::parse("https://gitlab.example/users/sign_in").unwrap()
            )
            .is_none());
        assert!(bb
            .parse_preview_target(
                &bb_ep,
                &Url::parse("https://bitbucket.org/account/settings").unwrap()
            )
            .is_none());

        // Public host helpers
        assert_eq!(public_host_display_name("GitHub.COM"), Some("GitHub"));
        assert_eq!(public_host_display_name("GITLAB.COM"), Some("GitLab"));
        assert_eq!(
            fallback_public_issue_url(&RepoKey::new("gitlab.com", "group/sub/repo").unwrap(), 7)
                .as_deref(),
            Some("https://gitlab.com/group/sub/repo/-/issues/7")
        );
        assert_eq!(
            fallback_public_issue_url(&RepoKey::github("acme/widgets").unwrap(), 7).as_deref(),
            Some("https://github.com/acme/widgets/issues/7")
        );
        assert!(fallback_public_issue_url(
            &RepoKey::new("ghe.example", "acme/widgets").unwrap(),
            7
        )
        .is_none());
    }
}
