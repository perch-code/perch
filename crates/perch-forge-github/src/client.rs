//! GitHub REST client: notification history and targeted item lookups.
//!
//! Conditional reads, per-resource rate limits and bounded concurrency are
//! shared by every clone. Authentication, TLS and redirects use perch-http.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use http::header::{HeaderMap, HeaderValue, CONTENT_TYPE, ETAG, IF_NONE_MATCH, LINK};
use http::{Method, StatusCode};
use jiff::Timestamp;
use perch_core::{
    ForgeAuthConfig, ForgeConfig, ForgeConnectionConfig, ForgeId, ForgeKind, ForgeRouteConfig,
    GITHUB_COM,
};
use perch_forge::Conditional;
use perch_http::{is_rate_limited, rate_headers, AuthScheme, HttpClient, HttpError, HttpResponse};

use crate::commits::{
    commit_variables, CommitOnBranchData, FileTextData, Unreadable, COMMIT_ON_BRANCH_MUTATION,
    FILE_TEXT_QUERY,
};
use crate::discussion::{
    resolve_thread_mutation, CommentPlace, Discussion, IssueComment, IssueCommentPayload,
    PullReviewEvent, PullSummary, ResolveThreadData, Review, ReviewComment, ReviewCommentDraft,
    ReviewCommentPayload, ReviewPayload, ReviewThreadState, ReviewThreadsData,
    REVIEW_THREADS_MAX_PAGES, REVIEW_THREADS_QUERY,
};
use crate::items::{
    Issue, IssueCloseReason, IssuePayload, IssueRights, Label, LabelChoice, LabelRef,
};
use crate::model::{SubjectSnapshot, SubjectState, Thread};
use crate::pulls::{
    check_sighting, rest_check_runs, rest_statuses, BranchRulePayload, CheckSighting,
    CommitMessage, MergeMethod, MergeRequest, MergeResult, PullPayload, PullRequest,
    PullRequestOverview, PullRequestOverviewAccumulator, PullRequestOverviewQuery, RulesetPayload,
    PULL_REQUEST_OVERVIEW_QUERY,
};
use crate::reactions::{
    reaction_mutation, reactions_query, NodeReading, ReactionKind, ReactionMutationData, Reactions,
    ReactionsData, NODES_PER_QUERY,
};
use crate::releases::{Release, ReleaseAsset};
use crate::responses::{Known, Responses, BUDGET_BYTES};
use crate::subjects::{SubjectLook, SubjectLookData};
use crate::timeline::{
    fill_logins, same_moment, tidy, wants_login, DeletedAuthorsData, PullCommitPayload, PullEvent,
    PullEventKind, TimelineEventPayload, DELETED_AUTHORS_QUERY, TIMELINE_MAX_PAGES,
};
use crate::users::Profile;
use crate::workflow_runs::{Checks, WorkflowRunPayload, WorkflowRunsPayload};

mod history;

pub use history::{HistoryPage, HistoryStream, HistorySubject};

/// Page size for the notifications list. GitHub caps `per_page` at 50 here.
const PER_PAGE: usize = 50;
/// Fallback when the server sends no `X-Poll-Interval`.
const DEFAULT_POLL_SECS: u64 = 60;
/// Page size for discussion timelines. GitHub allows a hundred there.
const LIST_PER_PAGE: usize = 100;
/// Hard cap on pages for discussion lists.
const LIST_MAX_PAGES: usize = 100;
/// API requests in flight at once, across every clone. One at a time left
/// an open waiting behind whatever the pollers had queued; GitHub asks
/// for few concurrent requests, not none.
const API_CONCURRENCY: usize = 4;
/// Leave this many points in each API budget for interactive use.
const HISTORY_RATE_RESERVE: i64 = 250;
/// The log target for each request's rate-limit cost. Off unless asked
/// for: `RUST_LOG=perch=info,perch_core::spend=debug,warn`.
const SPEND: &str = "perch_core::spend";
/// How long a pull request read stands for the discussion asked for after
/// it.
const JUST_READ: Duration = Duration::from_secs(5);
/// Asked beside every GraphQL query while the spend log is on, so the
/// answer says what the query cost.
const COST_FIELD: &str = "perch_cost: rateLimit { cost }";

/// A successful POST may return only a comment identity. Keep that receipt
/// even when a proxy omits the fields needed for a full discussion row.
pub(crate) enum CreatedComment<T> {
    Full(T),
    Receipt(CommentReceipt),
}

#[derive(serde::Deserialize)]
pub(crate) struct CommentReceipt {
    pub id: u64,
    #[serde(default)]
    pub node_id: String,
    pub body: Option<String>,
    pub html_url: Option<String>,
}

impl<T> CreatedComment<T> {
    fn decode<W: serde::de::DeserializeOwned>(
        body: &str,
        full: impl FnOnce(W) -> T,
    ) -> Result<Self, Error> {
        match serde_json::from_str(body) {
            Ok(row) => Ok(Self::Full(full(row))),
            Err(error) => {
                let receipt: CommentReceipt =
                    serde_json::from_str(body).map_err(|_| Error::Decode(error.to_string()))?;
                if receipt.id == 0 {
                    return Err(Error::Decode(
                        "GitHub answered with an invalid created comment ID".into(),
                    ));
                }
                Ok(Self::Receipt(receipt))
            }
        }
    }

    fn complete(self) -> Result<T, Error> {
        match self {
            Self::Full(value) => Ok(value),
            Self::Receipt(receipt) => Err(Error::Decode(format!(
                "GitHub created comment {} but omitted its details",
                receipt.id
            ))),
        }
    }
}

/// A request that sends a body, for [`GitHub::write`].
#[derive(Debug, Clone, Copy)]
enum Write {
    Post,
    Patch,
    Put,
    Delete,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no GitHub token configured")]
    Unconfigured,
    #[error("GitHub rejected the token")]
    Unauthorized,
    #[error("corporate access to {host} expired: {remediation}")]
    AccessExpired { host: String, remediation: String },
    #[error("rate limited")]
    RateLimited {
        reset_epoch: Option<i64>,
        retry_after_secs: Option<u64>,
    },
    #[error("GitHub returned {status}: {body}")]
    Status { status: u16, body: String },
    #[error("network error: {0}")]
    Network(String),
    #[error("invalid GitHub request: {0}")]
    InvalidRequest(String),
    #[error("could not parse GitHub's response: {0}")]
    Decode(String),
    #[error("GitHub GraphQL returned errors: {0}")]
    Graphql(String),
    #[error("GitHub history subject is currently unavailable")]
    HistorySubjectUnavailable,
}

/// What asking after a branch's pull request gave back.
#[derive(Debug, Clone, PartialEq)]
pub enum PullLookup {
    /// A 304: whatever was known still holds.
    Unchanged,
    /// A fresh answer, and the tag to ask with next time.
    Answer {
        pull: Option<Box<PullRequest>>,
        etag: Option<String>,
    },
}

/// The tags a commit's check runs and statuses were last read with. A
/// change in either means the rollup may have moved.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CheckTags {
    pub runs: Option<String>,
    pub statuses: Option<String>,
}

/// What a probe of a commit's checks found: the tags to ask with next,
/// and, when both listings were read whole, each check in them.
#[derive(Debug, Clone)]
pub struct CheckProbe {
    pub tags: CheckTags,
    pub(crate) seen: Option<CheckSighting>,
    pub(crate) needs_full_rollup: bool,
}

impl CheckProbe {
    /// Whether the listings read say what `checks` says of every check:
    /// the same checks, each in the same state. Nothing is known to agree
    /// when either listing came back unchanged or was cut at a page.
    pub fn agrees_with(&self, checks: &Checks) -> bool {
        self.seen
            .as_ref()
            .is_some_and(|seen| *seen == check_sighting(checks))
    }
}

/// Outcome of a notifications poll.
#[derive(Debug, Clone, PartialEq)]
pub struct ListResult {
    /// GitHub's whole list, in its order. Empty when the conditional probe
    /// returned 304 and the cached result still stands.
    pub threads: Vec<Thread>,
    pub unchanged: bool,
    /// The first page's ETag, to ask with at the next poll.
    pub etag: Option<String>,
    pub poll_interval: Duration,
}

/// One raw `/notifications` page response, before its body is decoded.
struct NotificationPage {
    status: StatusCode,
    etag: Option<String>,
    poll_interval: Duration,
    body: String,
}

/// One response with its headers read before the body is consumed.
struct Fetched {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

#[derive(Debug, Clone, Copy)]
struct GitHubRepo<'a>(&'a perch_core::RepoKey);

impl<'a> GitHubRepo<'a> {
    fn key(self) -> &'a perch_core::RepoKey {
        self.0
    }

    fn slug(self) -> &'a str {
        self.0.path()
    }

    fn parts(self) -> (&'a str, &'a str) {
        self.0
            .path()
            .split_once('/')
            .expect("validated GitHub repository key")
    }
}

#[derive(Clone)]
pub struct GitHub {
    write_credentials: Option<perch_http::CredentialVersion>,
    identity_host: String,
    http: Arc<HttpClient>,
    api_url: url::Url,
    graphql_url: String,
    request_timeout: Duration,
    /// Bounds API requests across clones. Each is checked against the
    /// rate-limit window once it holds a permit, so a response that closes
    /// the window gates every request that has not been sent yet.
    api_requests: Arc<tokio::sync::Semaphore>,
    /// Shared by every clone so one rate-limit response gates all later API
    /// calls, including item fetches spawned outside the poll loop.
    rate_limit_until: Arc<AtomicI64>,
    /// History stops before exhausting the shared budget.
    history_rate_limit_until: Arc<AtomicI64>,
    /// At most one GitHub request at a time across history workers.
    history_read: Arc<tokio::sync::Mutex<()>>,
    history_request: bool,
    /// The search API's own window, thirty requests a minute. A search
    /// that spends it gates the next search, not the rest of the API.
    search_limit_until: Arc<AtomicI64>,
    /// The bodies of recent reads and their tags, shared by every clone,
    /// so a read of an unchanged path costs a 304.
    responses: Arc<std::sync::Mutex<Responses>>,
    /// What this process has spent of each rate-limit resource, for the
    /// spend log. Shared by every clone.
    spent: Arc<std::sync::Mutex<HashMap<String, Spent>>>,
}

/// One rate-limit resource's spend: in each window by the epoch GitHub
/// says it resets at, and since launch. GitHub can answer from more than
/// one window at once, each with its own `used` and reset, so a window is
/// counted by its reset rather than by the one seen last.
#[derive(Debug, Default)]
struct Spent {
    windows: std::collections::BTreeMap<i64, i64>,
    total: i64,
}

const API_TIMEOUT: Duration = Duration::from_secs(20);

impl GitHub {
    pub fn new(token: &str) -> Result<Self, Error> {
        Self::with_base_uri(token, "https://api.github.com")
    }

    pub fn with_base_uri(token: &str, base_uri: &str) -> Result<Self, Error> {
        let endpoint = url::Url::parse(base_uri)
            .map_err(|e| Error::Decode(format!("invalid GitHub API URL: {e}")))?;
        let authority = &endpoint[url::Position::BeforeHost..url::Position::AfterPort];
        let host = if endpoint.origin().ascii_serialization() == "https://api.github.com" {
            GITHUB_COM
        } else {
            authority
        };
        let mut client = Self::from_config(&ForgeConfig {
            id: ForgeId::new("github").expect("valid forge ID"),
            connection: ForgeConnectionConfig {
                kind: ForgeKind::GitHub,
                host: host.into(),
                plain_http: None,
                api_url: Some(base_uri.into()),
                graphql_url: Some(format!("{}/graphql", base_uri.trim_end_matches('/'))),
                connect_timeout_secs: None,
                request_timeout_secs: None,
                git_protocol: Default::default(),
                ssh_port: None,
                ssh_user: None,
                web_base_path: None,
                auth: ForgeAuthConfig {
                    token: Some(token.into()),
                    ..Default::default()
                },
                access: None,
                tls: None,
                ambient_discovery: false,
                login_shell_fallback: false,
            },
            routing: ForgeRouteConfig::default(),
        })?;
        client.identity_host = GITHUB_COM.to_owned();
        Ok(client)
    }

    pub fn from_config(config: &ForgeConfig) -> Result<Self, Error> {
        let web = perch_forge::GitRemoteUrls::new(
            &config.connection.host,
            config.connection.web_base_path.as_deref(),
            config.connection.ssh_user.as_deref(),
            config.connection.ssh_port,
        )
        .ok_or_else(|| {
            Error::InvalidRequest("invalid GitHub repository URL configuration".into())
        })?;
        let web_url = perch_forge::web::dialect(ForgeKind::GitHub)
            .web_base(&web, config.connection.uses_plain_http());
        let public = config.connection.host.eq_ignore_ascii_case(GITHUB_COM);
        let rest = config.connection.api_url.clone().unwrap_or_else(|| {
            if public {
                "https://api.github.com".into()
            } else {
                format!("{web_url}/api/v3")
            }
        });
        let graphql_url = config.connection.graphql_url.clone().unwrap_or_else(|| {
            if public {
                "https://api.github.com/graphql".into()
            } else {
                format!("{web_url}/api/graphql")
            }
        });
        let http = HttpClient::new(config, AuthScheme::Bearer, &[&web_url, &rest, &graphql_url])
            .map_err(map_http_error)?;
        let http = if public || config.connection.ambient_discovery {
            http.require_auth()
        } else {
            http
        };
        let http = if config
            .connection
            .web_base_path
            .as_deref()
            .is_some_and(|path| !path.trim_end_matches('/').is_empty())
        {
            http.restrict_to_base_paths()
        } else {
            http
        };
        let api_url = url::Url::parse(rest.trim_end_matches('/'))
            .map_err(|e| Error::Decode(format!("invalid GitHub REST base: {e}")))?;
        Ok(Self {
            write_credentials: None,
            identity_host: config.connection.host.clone(),
            http: Arc::new(http),
            api_url,
            graphql_url,
            request_timeout: config
                .connection
                .request_timeout_secs
                .map(Duration::from_secs)
                .unwrap_or(API_TIMEOUT),
            api_requests: Arc::new(tokio::sync::Semaphore::new(API_CONCURRENCY)),
            rate_limit_until: Arc::new(AtomicI64::new(0)),
            history_rate_limit_until: Arc::new(AtomicI64::new(0)),
            history_read: Arc::default(),
            history_request: false,
            search_limit_until: Arc::new(AtomicI64::new(0)),
            responses: Arc::new(std::sync::Mutex::new(Responses::new(BUDGET_BYTES))),
            spent: Arc::default(),
        })
    }

    /// The forge adapter already resolved the repo's host. A GitHub organization
    /// named local is an ordinary owner on that connection.
    pub(crate) fn for_provider(&self, host: &str) -> Self {
        Self {
            identity_host: host.to_owned(),
            ..self.clone()
        }
    }

    fn github_repo<'a>(&self, repo: &'a perch_core::RepoKey) -> Result<GitHubRepo<'a>, Error> {
        if repo.is_local() || !repo.host().eq_ignore_ascii_case(&self.identity_host) {
            return Err(Error::InvalidRequest(format!(
                "repository {repo} does not belong to GitHub host {}",
                self.identity_host
            )));
        }
        let Some((owner, name)) = repo.path().split_once('/') else {
            return Err(Error::InvalidRequest(format!(
                "repository name is not owner/repo: {repo}"
            )));
        };
        // RepoKey rejects literal traversal and separators. Reject residual
        // percent escapes before interpolating the two segments into REST URLs.
        if owner.is_empty() || name.is_empty() || name.contains('/') || repo.path().contains('%') {
            return Err(Error::InvalidRequest(format!(
                "repository name is not owner/repo: {repo}"
            )));
        }
        Ok(GitHubRepo(repo))
    }

    fn repo_slug<'a>(&self, repo: &'a perch_core::RepoKey) -> Result<&'a str, Error> {
        Ok(self.github_repo(repo)?.slug())
    }

    fn repo_parts<'a>(&self, repo: &'a perch_core::RepoKey) -> Result<(&'a str, &'a str), Error> {
        Ok(self.github_repo(repo)?.parts())
    }

    fn key_from_slug(&self, slug: &str) -> Result<perch_core::RepoKey, Error> {
        crate::wire::repo_key(&self.identity_host, slug).map_err(|e| Error::Decode(e.to_string()))
    }

    fn pull_from_wire(
        &self,
        payload: PullPayload,
        base_repo: &perch_core::RepoKey,
    ) -> Result<PullRequest, Error> {
        payload
            .into_pull_request(base_repo)
            .map_err(|e| Error::Decode(e.to_string()))
    }

    fn issue_from_wire(
        &self,
        payload: IssuePayload,
        repo: &perch_core::RepoKey,
    ) -> Result<Issue, Error> {
        Ok(payload.into_issue(repo))
    }

    /// Fetch the complete notifications result unconditionally.
    ///
    /// This wrapper is useful for callers without a cached validator. Polling
    /// callers should use [`Self::list_threads_if_changed`].
    pub async fn list_threads(&self) -> Result<ListResult, Error> {
        self.list_threads_if_changed(None).await
    }

    /// Fetch the authenticated user's GitHub notifications list.
    ///
    /// `all=true` keeps read rows alongside unread ones, but can also include
    /// Done history because the payload has no Inbox/Done membership field.
    /// `etag` is the first page's from the last read, and asks for that page
    /// only if it has changed. A 304 keeps the cached result. A 200 is the
    /// first page as it now stands, whole, so it is not asked for again and
    /// only the pages after it are fetched.
    ///
    /// The tag is the first page's alone. GitHub lists newest first, so new
    /// activity always changes that page. A thread further down does not
    /// when it is read or marked Done on github.com, or when only its
    /// `updated_at` moves (the reader's own comment or review, a label),
    /// and waits for the next unconditional read.
    ///
    /// `If-Modified-Since` is not sent. Measured 2026-11-14, GitHub answers
    /// it on this list with a 200 and the whole page whatever the date; it
    /// answered 304 as late as 2026-11-09.
    pub async fn list_threads_if_changed(&self, etag: Option<&str>) -> Result<ListResult, Error> {
        let first = self.fetch_notification_page(1, etag).await?;
        if etag.is_some() && first.status == StatusCode::NOT_MODIFIED {
            return Ok(ListResult {
                threads: Vec::new(),
                unchanged: true,
                // The tag asked with, not the 304's: GitHub sends a weak tag
                // back strong, and takes either.
                etag: etag.map(str::to_string),
                poll_interval: first.poll_interval,
            });
        }

        let etag = first.etag.clone();
        let mut poll_interval = first.poll_interval;
        let mut threads = Vec::new();
        let mut response = first;
        let mut page = 1usize;
        loop {
            poll_interval = poll_interval.max(response.poll_interval);
            let page_threads: Vec<crate::wire::model::NotificationPayload> =
                serde_json::from_str(&response.body).map_err(|e| Error::Decode(e.to_string()))?;
            let is_last_page = page_threads.len() < PER_PAGE;
            for payload in page_threads {
                threads.push(
                    payload
                        .into_thread(&self.identity_host)
                        .map_err(|e| Error::Decode(e.to_string()))?,
                );
            }
            if is_last_page {
                break;
            }
            page = page
                .checked_add(1)
                .ok_or_else(|| Error::Decode("notification page number overflowed".into()))?;
            response = self.fetch_notification_page(page, None).await?;
        }
        // A thread that moves down a place between two page reads comes
        // on both: the first is the one kept.
        let mut listed = std::collections::HashSet::new();
        threads.retain(|thread| listed.insert(thread.id.clone()));

        Ok(ListResult {
            threads,
            unchanged: false,
            etag,
            poll_interval,
        })
    }

    /// Mark one notification read, the same operation as opening it in
    /// github.com's notifications inbox.
    pub async fn mark_thread_read(&self, thread_id: &str) -> Result<(), Error> {
        let path = notification_thread_path(thread_id, "")?;
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self.write(Write::Patch, &path, None::<&()>).await?;
        self.finish_mutation(
            response,
            &[StatusCode::RESET_CONTENT, StatusCode::NOT_MODIFIED],
            &format!("PATCH {path}"),
        )
    }

    /// Remove one notification from github.com's inbox as Done.
    pub async fn mark_thread_done(&self, thread_id: &str) -> Result<(), Error> {
        let path = notification_thread_path(thread_id, "")?;
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self.write(Write::Delete, &path, None::<&()>).await?;
        self.finish_mutation(
            response,
            &[StatusCode::NO_CONTENT],
            &format!("DELETE {path}"),
        )
    }

    /// One notification thread as GitHub holds it now: what Done is about
    /// to put away. Asked without a tag, so the answer is never a kept
    /// body. `unread` and `updated_at` agree with the list;
    /// `last_read_at` does not, since this endpoint gives null where the
    /// list gives a date.
    pub async fn fetch_thread(&self, thread_id: &str) -> Result<Thread, Error> {
        let path = notification_thread_path(thread_id, "")?;
        let fetched = self.get(&path, None).await?;
        serde_json::from_str::<crate::wire::model::NotificationPayload>(&fetched.body)
            .map_err(|e| Error::Decode(e.to_string()))?
            .into_thread(&self.identity_host)
            .map_err(|e| Error::Decode(e.to_string()))
    }

    /// Ignore future activity on a notification thread, including when the
    /// user watches its repository.
    pub async fn ignore_thread(&self, thread_id: &str) -> Result<(), Error> {
        let path = notification_thread_path(thread_id, "/subscription")?;
        let body = serde_json::json!({ "ignored": true });
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self.write(Write::Put, &path, Some(&body)).await?;
        self.finish_mutation(
            response,
            &[StatusCode::OK, StatusCode::NOT_MODIFIED],
            &format!("PUT {path}"),
        )
    }

    /// One page of `/notifications`, including the headers that pace and
    /// validate polling. With `etag`, GitHub answers 304 while the page is
    /// still the one the tag came with.
    async fn fetch_notification_page(
        &self,
        page: usize,
        etag: Option<&str>,
    ) -> Result<NotificationPage, Error> {
        let uri =
            format!("/notifications?all=true&participating=false&per_page={PER_PAGE}&page={page}");
        let fetched = self.get(&uri, conditional(etag)).await?;
        let etag = header_str(&fetched.headers, ETAG.as_str());
        let poll_interval = header_str(&fetched.headers, "x-poll-interval")
            .and_then(|v| v.parse::<u64>().ok())
            .map(|seconds| Duration::from_secs(seconds.max(1)))
            .unwrap_or_else(|| Duration::from_secs(DEFAULT_POLL_SECS));

        Ok(NotificationPage {
            status: fetched.status,
            etag,
            poll_interval,
            body: fetched.body,
        })
    }

    /// How big a repository is, in kilobytes, as GitHub counts it: about
    /// what a full clone downloads.
    pub async fn repository_size_kb(&self, repo: &perch_core::RepoKey) -> Result<u64, Error> {
        let repo = self.repo_slug(repo)?;
        #[derive(serde::Deserialize)]
        struct Repository {
            #[serde(default)]
            size: u64,
        }
        let body = self.get_text(&format!("/repos/{repo}")).await?;
        let repository: Repository =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(repository.size)
    }

    /// The merge base commit SHA of `base_sha` and `head_sha` as GitHub
    /// computes it via the compare endpoint, or `Ok(None)` when either commit
    /// is missing or they share no common ancestor.
    pub async fn merge_base(
        &self,
        repo: &perch_core::RepoKey,
        base_sha: &str,
        head_sha: &str,
    ) -> Result<Option<String>, Error> {
        validate_commit_oid(base_sha)?;
        validate_commit_oid(head_sha)?;
        let repo = self.repo_slug(repo)?;
        // The first page carries every changed file and its patch. The second
        // has the merge base without them.
        let path = format!("/repos/{repo}/compare/{base_sha}...{head_sha}?per_page=1&page=2");
        #[derive(serde::Deserialize)]
        struct Compare {
            merge_base_commit: Option<Commit>,
        }
        #[derive(serde::Deserialize)]
        struct Commit {
            #[serde(default)]
            sha: String,
        }
        let body = match self.get_text(&path).await {
            Ok(body) => body,
            Err(Error::Status { status: 404, .. }) => return Ok(None),
            Err(err) => return Err(err),
        };
        let compare: Compare =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        let Some(sha) = compare
            .merge_base_commit
            .map(|c| c.sha)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        validate_commit_oid(&sha).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(Some(sha))
    }

    /// Fetch a pull request by number.
    ///
    /// `repo` is the repository it was asked for under, used only
    /// when the payload omits its own base repository.
    pub async fn fetch_pull_request(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
    ) -> Result<PullRequest, Error> {
        match self
            .fetch_pull_request_conditional(repo, number, None)
            .await?
        {
            Conditional::Changed { value, .. } => Ok(value),
            Conditional::Unchanged => Err(Error::Decode(
                "unconditional pull request read returned 304".into(),
            )),
        }
    }

    pub(crate) async fn fetch_pull_request_conditional(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        previous: Option<&str>,
    ) -> Result<Conditional<PullRequest>, Error> {
        let slug = self.repo_slug(repo)?;
        let path = format!("/repos/{slug}/pulls/{number}");
        match self.get_linked_conditional(&path, previous).await? {
            Conditional::Unchanged => Ok(Conditional::Unchanged),
            Conditional::Changed {
                value: (body, _),
                validator,
            } => {
                let payload: PullPayload =
                    serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
                let value = self.pull_from_wire(payload, repo)?;
                Ok(Conditional::Changed { value, validator })
            }
        }
    }

    /// GitHub's computed merge state and complete check/status rollup for a
    /// pull request. Connections larger than GitHub's hundred-row page are
    /// drained, with every page fenced to the first page's head SHA.
    pub async fn fetch_pull_request_overview(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
    ) -> Result<PullRequestOverview, Error> {
        let (owner, name) = self.repo_parts(repo)?;
        let number = i32::try_from(number)
            .map_err(|_| Error::Decode(format!("pull request number is too large: {number}")))?;
        let mut cursor = None::<String>;
        let mut seen_cursors = std::collections::HashSet::<String>::new();
        let mut overview = None::<PullRequestOverviewAccumulator>;

        loop {
            let payload = serde_json::json!({
                "query": PULL_REQUEST_OVERVIEW_QUERY,
                "variables": {
                    "owner": owner,
                    "name": name,
                    "number": number,
                    "contextsCursor": cursor.as_deref(),
                }
            });
            let data: PullRequestOverviewQuery =
                self.graphql(&payload, "pull request overview").await?;
            let page = data.into_page().ok_or_else(|| {
                Error::Decode(format!(
                    "GitHub returned no pull request for {repo}#{number}"
                ))
            })?;
            match overview.as_mut() {
                Some(overview) => overview.push(page).map_err(Error::Decode)?,
                None => {
                    overview =
                        Some(PullRequestOverviewAccumulator::new(page).map_err(Error::Decode)?);
                }
            }

            let next = overview
                .as_ref()
                .and_then(|overview| overview.next_contexts_cursor())
                .map(str::to_owned);
            let Some(next) = next else { break };
            if !seen_cursors.insert(next.clone()) {
                return Err(Error::Decode(
                    "GitHub repeated a check-context page cursor".into(),
                ));
            }
            if seen_cursors.len() >= LIST_MAX_PAGES {
                return Err(Error::Decode(
                    "GitHub check contexts exceed the pagination limit".into(),
                ));
            }
            cursor = Some(next);
        }

        let overview = overview
            .ok_or_else(|| Error::Decode("GitHub returned no pull request overview".into()))?;
        let base = overview.ruleset_bypass_base().map(str::to_owned);
        let mut overview = overview.into_overview();
        if let Some(base) = base {
            match self.viewer_can_bypass_rulesets(repo, &base).await {
                Ok(can_bypass) => overview.viewer_can_merge_as_admin = can_bypass,
                Err(e) => {
                    tracing::warn!(%repo, number, error = %e, "could not read the base branch's rulesets");
                }
            }
        }
        Ok(overview)
    }

    /// Read the status rollup attached to this commit, even if the pull request moved.
    pub(crate) async fn fetch_commit_checks(
        &self,
        repo: &perch_core::RepoKey,
        sha: &str,
    ) -> Result<Checks, Error> {
        use crate::wire::pulls::{
            CommitCheckPages, CommitChecksData, GitObjectChecks, COMMIT_CHECKS_QUERY,
        };
        let credentials = self.credential_version();
        let (owner, name) = self.repo_parts(repo)?;
        validate_commit_oid(sha)?;
        let mut cursor = None;
        let mut seen = std::collections::HashSet::new();
        let mut pages = CommitCheckPages::default();
        loop {
            let payload = serde_json::json!({"query": COMMIT_CHECKS_QUERY,
                "variables": {"owner": owner, "name": name, "oid": sha, "contextsCursor": cursor}});
            let data: CommitChecksData = self.graphql(&payload, "commit checks").await?;
            self.check_read_credentials(credentials)?;
            let Some(GitObjectChecks::Commit(commit)) = data.repository.and_then(|r| r.object)
            else {
                return Err(Error::Status {
                    status: 404,
                    body: format!("no commit {sha} in {repo}"),
                });
            };
            if !sha.eq_ignore_ascii_case(&commit.oid) {
                return Err(Error::Decode(
                    "GitHub returned a check rollup for another commit".into(),
                ));
            }
            let Some(next) = pages.push(commit).map_err(Error::Decode)? else {
                return Ok(pages.into_checks());
            };
            if !seen.insert(next.clone()) {
                return Err(Error::Decode(
                    "GitHub repeated a check-context page cursor".into(),
                ));
            }
            if seen.len() >= LIST_MAX_PAGES {
                return Err(Error::Decode(
                    "GitHub check contexts exceed the pagination limit".into(),
                ));
            }
            cursor = Some(next);
        }
    }

    /// Whether the viewer may bypass every ruleset that has a rule on
    /// `branch`. False when no ruleset applies: whatever blocks the merge
    /// then is not something a ruleset bypass gets past.
    async fn viewer_can_bypass_rulesets(
        &self,
        repo: &perch_core::RepoKey,
        branch: &str,
    ) -> Result<bool, Error> {
        let repo = self.repo_slug(repo)?;
        let encoded =
            percent_encoding::utf8_percent_encode(branch, percent_encoding::NON_ALPHANUMERIC);
        let body = self
            .get_text(&format!(
                "/repos/{repo}/rules/branches/{encoded}?per_page=100"
            ))
            .await?;
        let rules: Vec<BranchRulePayload> =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        let rulesets: std::collections::BTreeSet<u64> =
            rules.iter().map(|rule| rule.ruleset_id).collect();
        if rulesets.is_empty() {
            return Ok(false);
        }
        // The repository endpoint answers for rulesets inherited from the
        // organization too, and is the only one that reports the bypass.
        for id in rulesets {
            let body = self
                .get_text(&format!("/repos/{repo}/rulesets/{id}"))
                .await?;
            let ruleset: RulesetPayload =
                serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
            if !ruleset.viewer_can_bypass_for_pull_request() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Merge exactly the head the user confirmed. GitHub rejects the request
    /// with 409 if the pull request moved before this reaches the server.
    /// A merge forgets the kept read of the pull request, as a close does.
    pub async fn merge_pull_request(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        expected_head_sha: &str,
        method: MergeMethod,
        message: Option<&CommitMessage>,
    ) -> Result<MergeResult, Error> {
        let (owner, name) = self.repo_parts(repo)?;
        if expected_head_sha.is_empty() || expected_head_sha.trim() != expected_head_sha {
            return Err(Error::Decode(
                "expected pull request head SHA is empty or invalid".into(),
            ));
        }
        let path = format!("/repos/{owner}/{name}/pulls/{number}/merge");
        let body = MergeRequest {
            sha: expected_head_sha,
            merge_method: method.as_str(),
            commit_title: message.map(|message| message.title.as_str()),
            commit_message: message.map(|message| message.body.as_str()),
        };
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self.write(Write::Put, &path, Some(&body)).await?;
        let body = self.finish_response(response, &[StatusCode::OK], &format!("PUT {path}"))?;
        self.forget_pull_request(repo, number);
        serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))
    }

    pub(crate) async fn enable_auto_merge(
        &self,
        key: &perch_core::SubjectKey,
        opts: &perch_forge::MergeOptions,
    ) -> Result<MergeResult, Error> {
        let version = self.credential_version();
        let (owner, name) = self.repo_parts(&key.repo)?;
        let query = serde_json::json!({
            "query":"query($owner: String!, $name: String!, $number: Int!) { repository(owner:$owner,name:$name) { pullRequest(number:$number) { id } } }",
            "variables":{"owner":owner,"name":name,"number":key.number}
        });
        let data: serde_json::Value = self.graphql(&query, "pull request id").await?;
        let id = data
            .pointer("/repository/pullRequest/id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Decode("GitHub returned no pull request ID".into()))?;
        let writer = self.pin_writes(version)?;
        let mut input = serde_json::json!({"pullRequestId":id,"expectedHeadOid":opts.head_sha,"mergeMethod":opts.method.as_str().to_ascii_uppercase()});
        if let Some(msg) = &opts.commit_message {
            input["commitHeadline"] = msg.title.clone().into();
            input["commitBody"] = msg.body.clone().into();
        }
        let request = serde_json::json!({"query":"mutation($input: EnablePullRequestAutoMergeInput!) { enablePullRequestAutoMerge(input:$input) { pullRequest { id merged mergeCommit { oid } autoMergeRequest { enabledAt } } } }","variables":{"input":input}});
        let data: serde_json::Value = writer.graphql(&request, "enable auto-merge").await?;
        let pull = &data["enablePullRequestAutoMerge"]["pullRequest"];
        if pull["id"].as_str() != Some(id) {
            return Err(Error::Decode(
                "GitHub did not confirm the expected pull request".into(),
            ));
        }
        self.forget_pull_request(&key.repo, key.number);
        if pull["merged"] == true {
            return Ok(MergeResult {
                merged: true,
                sha: pull
                    .pointer("/mergeCommit/oid")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                message: "Merged".into(),
            });
        }
        if !pull["autoMergeRequest"].is_object() {
            return Err(Error::Decode("GitHub did not confirm auto-merge".into()));
        }
        Ok(MergeResult {
            merged: false,
            sha: None,
            message: "Auto-merge enabled".into(),
        })
    }

    pub(crate) async fn update_subject_description(
        &self,
        key: &perch_core::SubjectKey,
        body: &str,
    ) -> Result<perch_forge::UpdatedDescription, Error> {
        let repo = self.repo_slug(&key.repo)?;
        let resource = match key.kind {
            perch_core::ItemKind::PullRequest => "pulls",
            perch_core::ItemKind::Issue => "issues",
        };
        let path = format!("/repos/{repo}/{resource}/{}", key.number);
        let _permit = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self
            .write(Write::Patch, &path, Some(&serde_json::json!({"body":body})))
            .await?;
        let response =
            self.finish_response(response, &[StatusCode::OK], &format!("PATCH {path}"))?;
        self.responses.lock().unwrap().remove_any_case(&path);
        #[derive(serde::Deserialize)]
        struct Answer {
            number: u64,
            #[serde(deserialize_with = "serde::Deserialize::deserialize")]
            body: Option<String>,
            updated_at: Option<Timestamp>,
        }
        let answer: Answer =
            serde_json::from_str(&response).map_err(|e| Error::Decode(e.to_string()))?;
        if answer.number != key.number {
            return Err(Error::Decode(
                "GitHub answered the edit with a different subject".into(),
            ));
        }
        Ok(perch_forge::UpdatedDescription {
            body: answer.body.unwrap_or_default(),
            updated_at: answer.updated_at,
        })
    }

    /// Close a pull request without merging it: `PATCH /pulls/{number}`
    /// with `state: closed`, which answers with the pull request as it
    /// now stands. The kept read of it is forgotten, so the discussion
    /// read after the close asks GitHub rather than taking a read from
    /// moments before it as current.
    pub async fn close_pull_request(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
    ) -> Result<PullRequest, Error> {
        self.set_pull_request_state(repo, number, "closed").await
    }

    /// Reopen a closed pull request, as `close_pull_request` closes one.
    /// GitHub refuses one whose head branch is gone.
    pub async fn reopen_pull_request(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
    ) -> Result<PullRequest, Error> {
        self.set_pull_request_state(repo, number, "open").await
    }

    async fn set_pull_request_state(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        state: &'static str,
    ) -> Result<PullRequest, Error> {
        let slug = self.repo_slug(repo)?;

        #[derive(serde::Serialize)]
        struct Request {
            state: &'static str,
        }

        let path = format!("/repos/{slug}/pulls/{number}");
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self
            .write(Write::Patch, &path, Some(&Request { state }))
            .await?;
        let body = self.finish_response(response, &[StatusCode::OK], &format!("PATCH {path}"))?;
        self.forget_pull_request(repo, number);
        let payload: PullPayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        self.pull_from_wire(payload, repo)
    }

    /// Convert a pull request to a draft, or mark it ready for review, and
    /// read back whether it is a draft after. Only GraphQL does this, and
    /// it names the pull request by its node id, so the id is asked for
    /// first; one already as asked is left alone. The kept read of the
    /// pull request is forgotten, as a close does.
    pub async fn set_pull_request_draft(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        draft: bool,
    ) -> Result<bool, Error> {
        let (owner, name) = self.repo_parts(repo)?;

        #[derive(serde::Deserialize)]
        struct Data {
            repository: Option<Repository>,
        }
        #[derive(serde::Deserialize)]
        struct Repository {
            #[serde(rename = "pullRequest")]
            pull_request: Option<PullNode>,
        }
        #[derive(serde::Deserialize)]
        struct PullNode {
            id: String,
            #[serde(rename = "isDraft")]
            is_draft: bool,
        }
        #[derive(serde::Deserialize)]
        struct Changed {
            #[serde(
                default,
                rename = "convertPullRequestToDraft",
                alias = "markPullRequestReadyForReview"
            )]
            payload: Option<ChangedPayload>,
        }
        #[derive(serde::Deserialize)]
        struct ChangedPayload {
            #[serde(rename = "pullRequest")]
            pull_request: Option<ChangedPull>,
        }
        #[derive(serde::Deserialize)]
        struct ChangedPull {
            #[serde(rename = "isDraft")]
            is_draft: bool,
        }

        let payload = serde_json::json!({
            "query": "query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) { id isDraft }
  }
}",
            "variables": { "owner": owner, "name": name, "number": number },
        });
        let data: Data = self.graphql(&payload, "pull request id").await?;
        let pull = data
            .repository
            .and_then(|repository| repository.pull_request)
            .ok_or_else(|| Error::Decode(format!("GitHub has no pull request {repo}#{number}")))?;
        if pull.is_draft == draft {
            return Ok(draft);
        }
        let field = if draft {
            "convertPullRequestToDraft"
        } else {
            "markPullRequestReadyForReview"
        };
        let payload = serde_json::json!({
            "query": format!(
                "mutation($pull: ID!) {{ {field}(input: {{pullRequestId: $pull}}) {{ pullRequest {{ isDraft }} }} }}"
            ),
            "variables": { "pull": pull.id },
        });
        let changed: Changed = self.graphql(&payload, "set draft").await?;
        self.forget_pull_request(repo, number);
        changed
            .payload
            .and_then(|payload| payload.pull_request)
            .map(|pull| pull.is_draft)
            .ok_or_else(|| Error::Decode("GitHub answered without the pull request".into()))
    }

    /// Forget the kept read of a pull request that just changed, under any
    /// casing of its repository's name, and keep no answer to a read of it
    /// asked before.
    pub fn forget_pull_request(&self, repo: &perch_core::RepoKey, number: u64) {
        let Ok(repo) = self.repo_slug(repo) else {
            return;
        };
        self.responses
            .lock()
            .unwrap()
            .remove_any_case(&format!("/repos/{repo}/pulls/{number}"));
    }

    /// Submit a final review of exactly the pull-request head the reader saw,
    /// with `comments` opening threads on its lines.
    ///
    /// GitHub accepts reviews of an older commit, so `commit_id` is carried
    /// explicitly rather than allowing the endpoint to default to whatever
    /// head is newest when the request arrives. The app performs its own
    /// fresh-head check immediately before calling this method; the explicit
    /// commit remains the final race-safe identity recorded by GitHub. A
    /// comment review with comments on lines and no summary is a review
    /// GitHub takes; with neither it is refused here, as a request for
    /// changes without a summary is.
    pub async fn submit_pull_request_review(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        commit_id: &str,
        body: &str,
        event: PullReviewEvent,
        comments: &[ReviewCommentDraft],
    ) -> Result<Review, Error> {
        let (owner, name) = self.repo_parts(repo)?;
        if commit_id.is_empty() || commit_id.trim() != commit_id {
            return Err(Error::Decode(
                "pull request review commit SHA is empty or invalid".into(),
            ));
        }
        let summary_optional = event == PullReviewEvent::Comment && !comments.is_empty();
        if event.requires_body() && body.trim().is_empty() && !summary_optional {
            return Err(Error::Decode(format!(
                "a {event:?} pull request review requires a body"
            )));
        }

        #[derive(serde::Serialize)]
        struct Request<'a> {
            commit_id: &'a str,
            body: &'a str,
            event: &'static str,
            #[serde(skip_serializing_if = "<[ReviewCommentDraft]>::is_empty")]
            comments: &'a [ReviewCommentDraft],
        }

        let path = format!("/repos/{owner}/{name}/pulls/{number}/reviews");
        let request = Request {
            commit_id,
            body,
            event: crate::wire::discussion::review_event(event),
            comments,
        };
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self.write(Write::Post, &path, Some(&request)).await?;
        let body = self.finish_response(response, &[StatusCode::OK], &format!("POST {path}"))?;
        let review: ReviewPayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(Review {
            viewer_can_update: true,
            ..Review::from(review)
        })
    }

    /// Open a review thread on a line outside any review, against
    /// `commit_id`: what a comment written against a commit the pull
    /// request has moved past posts as. GitHub places it on that commit's
    /// diff.
    pub async fn create_review_comment(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        commit_id: &str,
        comment: &ReviewCommentDraft,
    ) -> Result<ReviewComment, Error> {
        self.create_review_comment_receipt(repo, number, commit_id, comment)
            .await?
            .complete()
    }

    pub(crate) async fn create_review_comment_receipt(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        commit_id: &str,
        comment: &ReviewCommentDraft,
    ) -> Result<CreatedComment<ReviewComment>, Error> {
        if commit_id.is_empty() || commit_id.trim() != commit_id {
            return Err(Error::Decode(
                "pull request comment commit SHA is empty or invalid".into(),
            ));
        }

        #[derive(serde::Serialize)]
        struct Request<'a> {
            commit_id: &'a str,
            #[serde(flatten)]
            comment: &'a ReviewCommentDraft,
        }

        self.post_review_comment(repo, number, &Request { commit_id, comment })
            .await
    }

    /// Open a review thread on the file at `path` rather than on its
    /// lines, against `commit_id`: what GitHub takes for lines its pull
    /// request diff does not show. The comment says which lines itself
    /// (`comments::file_comment_body`).
    pub async fn create_file_comment(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        commit_id: &str,
        path: &str,
        body: &str,
    ) -> Result<ReviewComment, Error> {
        self.create_file_comment_receipt(repo, number, commit_id, path, body)
            .await?
            .complete()
    }

    pub(crate) async fn create_file_comment_receipt(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        commit_id: &str,
        path: &str,
        body: &str,
    ) -> Result<CreatedComment<ReviewComment>, Error> {
        if commit_id.is_empty() || commit_id.trim() != commit_id {
            return Err(Error::Decode(
                "pull request comment commit SHA is empty or invalid".into(),
            ));
        }

        #[derive(serde::Serialize)]
        struct Request<'a> {
            commit_id: &'a str,
            path: &'a str,
            body: &'a str,
            subject_type: &'static str,
        }

        self.post_review_comment(
            repo,
            number,
            &Request {
                commit_id,
                path,
                body,
                subject_type: "file",
            },
        )
        .await
    }

    /// Reply under a review thread. GitHub takes the thread's root comment
    /// as `in_reply_to`, and the reply is not part of any review.
    pub async fn reply_to_review_comment(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        comment_id: u64,
        body: &str,
    ) -> Result<ReviewComment, Error> {
        self.reply_to_review_comment_receipt(repo, number, comment_id, body)
            .await?
            .complete()
    }

    pub(crate) async fn reply_to_review_comment_receipt(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        comment_id: u64,
        body: &str,
    ) -> Result<CreatedComment<ReviewComment>, Error> {
        if body.trim().is_empty() {
            return Err(Error::Decode("a reply requires a body".into()));
        }

        #[derive(serde::Serialize)]
        struct Request<'a> {
            body: &'a str,
            in_reply_to: u64,
        }

        self.post_review_comment(
            repo,
            number,
            &Request {
                body,
                in_reply_to: comment_id,
            },
        )
        .await
    }

    /// `POST /pulls/{number}/comments`, which answers `201 Created` with
    /// the comment it made.
    async fn post_review_comment<R: serde::Serialize>(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        request: &R,
    ) -> Result<CreatedComment<ReviewComment>, Error> {
        let (owner, name) = self.repo_parts(repo)?;
        let path = format!("/repos/{owner}/{name}/pulls/{number}/comments");
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self.write(Write::Post, &path, Some(request)).await?;
        let body =
            self.finish_response(response, &[StatusCode::CREATED], &format!("POST {path}"))?;
        CreatedComment::decode(&body, |comment: ReviewCommentPayload| ReviewComment {
            viewer_can_delete: true,
            viewer_can_update: true,
            ..ReviewComment::from(comment)
        })
    }

    /// Say something in the conversation on a pull request or issue: an
    /// issue comment, `POST /issues/{number}/comments`, which answers
    /// `201 Created` with the comment it made. GitHub has no threads
    /// there, so a reply is a new comment like any other.
    pub async fn create_issue_comment(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        body: &str,
    ) -> Result<IssueComment, Error> {
        self.create_issue_comment_receipt(repo, number, body)
            .await?
            .complete()
    }

    pub(crate) async fn create_issue_comment_receipt(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        body: &str,
    ) -> Result<CreatedComment<IssueComment>, Error> {
        if body.trim().is_empty() {
            return Err(Error::Decode("a comment requires a body".into()));
        }
        let (owner, name) = self.repo_parts(repo)?;

        #[derive(serde::Serialize)]
        struct Request<'a> {
            body: &'a str,
        }

        let path = format!("/repos/{owner}/{name}/issues/{number}/comments");
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self
            .write(Write::Post, &path, Some(&Request { body }))
            .await?;
        let body =
            self.finish_response(response, &[StatusCode::CREATED], &format!("POST {path}"))?;
        CreatedComment::decode(&body, |comment: IssueCommentPayload| IssueComment {
            viewer_can_delete: true,
            viewer_can_update: true,
            ..IssueComment::from(comment)
        })
    }

    /// Open an issue on `repo`, `POST /issues`, which answers
    /// `201 Created` with the issue it made.
    pub async fn create_issue(
        &self,
        repo: &perch_core::RepoKey,
        title: &str,
        body: &str,
    ) -> Result<Issue, Error> {
        self.create_issue_labeled(repo, title, body, &[]).await
    }

    /// [`Self::create_issue`] asking for `labels` too. GitHub drops them,
    /// and still makes the issue, for someone without push access.
    pub async fn create_issue_labeled(
        &self,
        repo: &perch_core::RepoKey,
        title: &str,
        body: &str,
        labels: &[&str],
    ) -> Result<Issue, Error> {
        if title.trim().is_empty() {
            return Err(Error::Decode("an issue requires a title".into()));
        }
        let slug = self.repo_slug(repo)?;

        #[derive(serde::Serialize)]
        struct Request<'a> {
            title: &'a str,
            body: &'a str,
            #[serde(skip_serializing_if = "<[_]>::is_empty")]
            labels: &'a [&'a str],
        }

        let path = format!("/repos/{slug}/issues");
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self
            .write(
                Write::Post,
                &path,
                Some(&Request {
                    title,
                    body,
                    labels,
                }),
            )
            .await?;
        let body =
            self.finish_response(response, &[StatusCode::CREATED], &format!("POST {path}"))?;
        let payload: IssuePayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        self.issue_from_wire(payload, repo)
    }

    /// The repository's newest hundred workflow runs, on any branch.
    ///
    /// No filter, so no search: GitHub answers a filtered listing from a
    /// search index that sometimes returns a stale or partial set, and
    /// this one from the runs themselves. A notification's run finished
    /// seconds before it was sent, so it is here unless the repository
    /// ran a hundred more since.
    pub async fn list_recent_workflow_runs(
        &self,
        repo: &perch_core::RepoKey,
    ) -> Result<Vec<WorkflowRunPayload>, Error> {
        let repo = self.repo_slug(repo)?;
        let body = self
            .get_text(&format!("/repos/{repo}/actions/runs?per_page=100"))
            .await?;
        let payload: WorkflowRunsPayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(payload.workflow_runs)
    }

    /// The workflow runs on one branch created within `created`, a range
    /// of days as GitHub's search syntax writes one, newest first. What a
    /// workflow run notification's run is found among. One page: the run
    /// started shortly before the notification was sent, and a branch
    /// with a hundred newer runs in the same days is not one the reader
    /// is waiting on.
    pub async fn list_workflow_runs_for_branch(
        &self,
        repo: &perch_core::RepoKey,
        branch: &str,
        created: &str,
    ) -> Result<Vec<WorkflowRunPayload>, Error> {
        let repo = self.repo_slug(repo)?;
        let branch =
            percent_encoding::utf8_percent_encode(branch, percent_encoding::NON_ALPHANUMERIC);
        let body = self
            .get_text(&format!(
                "/repos/{repo}/actions/runs?branch={branch}&created={created}&per_page=100"
            ))
            .await?;
        let payload: WorkflowRunsPayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(payload.workflow_runs)
    }

    /// Everything said on a pull request: description, conversation,
    /// reviews, and line comments. Three lists, each read to the end,
    /// what GitHub's timeline says was done to it, the state of each
    /// review thread, and the reactions on all of it. The timeline, the
    /// thread states and the reactions are the parts that may be missing:
    /// a discussion whose lists came is returned without them rather than
    /// not at all, and a missing timeline leaves the opening and ending
    /// the pull request's own payload carries.
    pub async fn fetch_discussion(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
    ) -> Result<Discussion, Error> {
        self.read_discussion(repo, number, false)
            .await
            .map(|(discussion, _)| discussion)
    }

    pub(crate) async fn read_discussion(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        revalidate: bool,
    ) -> Result<(Discussion, bool), Error> {
        let slug = self.repo_slug(repo)?;
        let base = format!("/repos/{slug}");
        let pull_path = format!("{base}/pulls/{number}");
        let comments_path = format!("{base}/issues/{number}/comments");
        let reviews_path = format!("{base}/pulls/{number}/reviews");
        let review_comments_path = format!("{base}/pulls/{number}/comments");
        let (body, comments, reviews, review_comments) = tokio::try_join!(
            // An open or a refresh reads the pull request a moment before
            // it asks for the discussion; that read stands.
            async {
                if revalidate {
                    self.get_text(&pull_path).await
                } else {
                    self.get_text_within(&pull_path, JUST_READ).await
                }
            },
            self.list_all::<IssueCommentPayload>(&comments_path),
            self.list_all::<ReviewPayload>(&reviews_path),
            self.list_all::<ReviewCommentPayload>(&review_comments_path),
        )?;
        let pull: PullSummary =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;

        let mut complete = true;
        let mut discussion = pull.into_discussion(comments, reviews, review_comments);
        let thread_states = async {
            if discussion.review_comments.is_empty() {
                return None;
            }
            Some(
                self.read_review_thread_states(repo, number, revalidate)
                    .await,
            )
        };
        let (timeline, thread_states) = tokio::join!(
            self.read_timeline(repo, number, &discussion.reviews, revalidate),
            thread_states,
        );
        match timeline {
            // The timeline has no line for the opening, so that one stays.
            // It does carry the ending, so the payload's merge or close is
            // dropped where the timeline said the same thing, and kept
            // where it did not.
            Ok((events, timeline_complete)) => {
                complete &= timeline_complete;
                discussion.events.retain(|own| {
                    !events
                        .iter()
                        .any(|e| e.kind == own.kind && same_moment(e.at, own.at))
                });
                discussion.events.extend(events);
                discussion.events = tidy(std::mem::take(&mut discussion.events));
                // The timeline names a commit's author by git's name and
                // email; the commit list says whose account that is, and
                // is asked only when an email did not say.
                if wants_login(&discussion.events) {
                    match self
                        .list_all::<PullCommitPayload>(&format!("{base}/pulls/{number}/commits"))
                        .await
                    {
                        Ok(commits) => fill_logins(&mut discussion.events, &commits),
                        Err(e) if revalidate => return Err(e),
                        Err(e) => {
                            complete = false;
                            tracing::warn!(%repo, number, error = %e, "could not read the commits' authors");
                        }
                    }
                }
            }
            Err(e) if revalidate => return Err(e),
            Err(e) => {
                complete = false;
                tracing::warn!(%repo, number, error = %e, "could not read the timeline");
            }
        }
        match thread_states {
            Some(Ok((states, states_complete))) => {
                complete &= states_complete;
                discussion.review_threads = states;
            }
            Some(Err(e)) if revalidate => return Err(e),
            Some(Err(e)) => {
                complete = false;
                tracing::warn!(%repo, number, error = %e, "could not read the review threads");
            }
            None => {}
        }
        if let Err(e) = self.fill_reactions(&mut discussion).await {
            if revalidate {
                return Err(e);
            }
            complete = false;
            tracing::warn!(%repo, number, error = %e, "could not read the reactions");
        }
        Ok((discussion, complete))
    }

    /// What was done to a pull request or an issue, in time order: the
    /// commits, the labels, the assignments, the review requests, the
    /// references and the changes of state, as GitHub's timeline lists
    /// them. One endpoint answers for both, since the two are numbered
    /// together.
    ///
    /// Everything Perch draws as a card of its own is left out, as is a
    /// kind this build has no line for. `reviews` is what a dismissal's
    /// review id is looked up in, since the event itself names no author;
    /// an issue has none and passes an empty slice.
    ///
    /// The list is heterogeneous, so each element is read on its own: one
    /// shape that does not fit costs its own line and not the page.
    ///
    /// GitHub lists the oldest first. A timeline longer than
    /// `TIMELINE_MAX_PAGES` pages is read for its first page and its
    /// newest, so how the item started and where it stands now are both
    /// there, and the pages between are what goes unread.
    pub async fn fetch_timeline(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        reviews: &[Review],
    ) -> Result<Vec<PullEvent>, Error> {
        Ok(self.read_timeline(repo, number, reviews, false).await?.0)
    }

    pub(crate) async fn read_timeline(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        reviews: &[Review],
        revalidate: bool,
    ) -> Result<(Vec<PullEvent>, bool), Error> {
        let slug = self.repo_slug(repo)?;
        let raw: Vec<serde_json::Value> = self
            .list_first_and_newest_pages(
                &format!("/repos/{slug}/issues/{number}/timeline"),
                TIMELINE_MAX_PAGES,
            )
            .await?;
        let reviewer = |id: u64| {
            reviews
                .iter()
                .find(|r| r.id == id)
                .map(|r| r.user.clone())
                .filter(|user| !user.is_empty())
        };
        let mut events = Vec::new();
        // Each deleted comment's line, by where it is in `events`, and the
        // deletion's node id, which says whose comment it was.
        let mut deletions = Vec::new();
        for value in raw {
            let payload = match serde_json::from_value::<TimelineEventPayload>(value) {
                Ok(payload) => payload,
                Err(e) => {
                    tracing::debug!(%repo, number, error = %e, "skipping a timeline event that did not read");
                    continue;
                }
            };
            let node_id = payload.node_id.clone();
            let Some(event) = payload.into_event(&self.identity_host, &reviewer) else {
                continue;
            };
            if matches!(event.kind, PullEventKind::CommentDeleted { .. }) && !node_id.is_empty() {
                deletions.push((events.len(), node_id));
            }
            events.push(event);
        }
        let complete = match self.fill_deleted_authors(&mut events, &deletions).await {
            Ok(()) => true,
            Err(e) if revalidate => return Err(e),
            Err(e) => {
                tracing::info!(%repo, number, error = %e, "could not read whose comments were deleted");
                false
            }
        };
        Ok((tidy(events), complete))
    }

    /// Name the author of each deleted comment, which the REST timeline
    /// leaves out, from GraphQL. A line GitHub says nothing more about
    /// keeps no name.
    async fn fill_deleted_authors(
        &self,
        events: &mut [PullEvent],
        deletions: &[(usize, String)],
    ) -> Result<(), Error> {
        for chunk in deletions.chunks(NODES_PER_QUERY) {
            let ids: Vec<&str> = chunk.iter().map(|(_, id)| id.as_str()).collect();
            let payload = serde_json::json!({
                "query": DELETED_AUTHORS_QUERY,
                "variables": { "ids": ids },
            });
            let data: DeletedAuthorsData =
                self.graphql(&payload, "deleted comment authors").await?;
            for ((at, _), login) in chunk.iter().zip(data.authors()) {
                if let Some(PullEventKind::CommentDeleted { author }) =
                    events.get_mut(*at).map(|e| &mut e.kind)
                {
                    *author = login;
                }
            }
        }
        Ok(())
    }

    /// Whether each review thread on a pull request is resolved, and
    /// whether GitHub considers it outdated, by the thread's first comment.
    /// The REST lists say neither. A hundred threads to a page, ten pages
    /// at most.
    pub async fn fetch_review_thread_states(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
    ) -> Result<Vec<ReviewThreadState>, Error> {
        Ok(self.read_review_thread_states(repo, number, false).await?.0)
    }

    async fn read_review_thread_states(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        revalidate: bool,
    ) -> Result<(Vec<ReviewThreadState>, bool), Error> {
        let mut complete = true;
        let (owner, name) = self.repo_parts(repo)?;
        let number = i32::try_from(number)
            .map_err(|_| Error::Decode(format!("pull request number is too large: {number}")))?;
        let mut cursor = None::<String>;
        let mut states = Vec::new();
        for _ in 0..REVIEW_THREADS_MAX_PAGES {
            let payload = serde_json::json!({
                "query": REVIEW_THREADS_QUERY,
                "variables": {
                    "owner": owner,
                    "name": name,
                    "number": number,
                    "cursor": cursor.as_deref(),
                }
            });
            let (data, problems) = self
                .graphql_partial::<ReviewThreadsData>(&payload, "review threads")
                .await?;
            let Some(data) = data else {
                return Err(if problems.is_empty() {
                    Error::Decode("GitHub's GraphQL response had no data".into())
                } else {
                    Error::Graphql(problems.join("; "))
                });
            };
            let Some((page, next)) = data.into_page() else {
                return Err(if problems.is_empty() {
                    Error::Decode(format!(
                        "GitHub returned no pull request for {repo}#{number}"
                    ))
                } else {
                    Error::Graphql(problems.join("; "))
                });
            };
            if revalidate && !problems.is_empty() {
                return Err(Error::Graphql(problems.join("; ")));
            }
            for problem in problems {
                complete = false;
                tracing::debug!(problem, "part of the review threads could not be read");
            }
            states.extend(page);
            let Some(next) = next else {
                return Ok((states, complete));
            };
            if cursor.as_deref() == Some(next.as_str()) {
                return Err(Error::Decode(
                    "GitHub repeated a review thread page cursor".into(),
                ));
            }
            cursor = Some(next);
        }
        tracing::warn!(
            %repo,
            number,
            "more review threads than {REVIEW_THREADS_MAX_PAGES} pages hold; the rest go unread"
        );
        Ok((states, complete))
    }

    /// Resolve a review thread, or unresolve it, by the thread's GraphQL
    /// id, and read back whether it is resolved after. Asking for what the
    /// thread already is is not an error: GitHub answers with it as it is.
    pub async fn set_review_thread_resolved(
        &self,
        node_id: &str,
        resolve: bool,
    ) -> Result<bool, Error> {
        if node_id.is_empty() {
            return Err(Error::Decode("the thread has no node id".into()));
        }
        let payload = serde_json::json!({
            "query": resolve_thread_mutation(resolve),
            "variables": { "thread": node_id },
        });
        let data: ResolveThreadData = self.graphql(&payload, "resolve thread").await?;
        data.into_resolved()
            .ok_or_else(|| Error::Decode("GitHub answered without the thread".into()))
    }

    /// The text of `path` at commit `sha` of `repo`, or why it
    /// has none: not there, binary, or too big for GitHub to send whole.
    pub async fn file_text(
        &self,
        repo: &perch_core::RepoKey,
        sha: &str,
        path: &str,
    ) -> Result<Result<String, Unreadable>, Error> {
        let (owner, name) = self.repo_parts(repo)?;
        let payload = serde_json::json!({
            "query": FILE_TEXT_QUERY,
            "variables": { "owner": owner, "name": name, "expression": format!("{sha}:{path}") },
        });
        let data: FileTextData = self.graphql(&payload, "file text").await?;
        Ok(data.into_text())
    }

    /// Commit `contents` as the whole of `path` on `branch` of
    /// `repo`, the head repository of a pull request, as
    /// github.com commits an applied suggestion. GitHub refuses it when
    /// the branch is no longer at `expected_head`. The new commit's sha.
    #[allow(clippy::too_many_arguments)]
    pub async fn commit_file(
        &self,
        repo: &perch_core::RepoKey,
        branch: &str,
        expected_head: &str,
        path: &str,
        contents: &str,
        headline: &str,
        body: &str,
    ) -> Result<String, Error> {
        let repo = self.repo_slug(repo)?;
        if headline.trim().is_empty() {
            return Err(Error::Decode("a commit needs a message".into()));
        }
        let payload = serde_json::json!({
            "query": COMMIT_ON_BRANCH_MUTATION,
            "variables": commit_variables(
                repo, branch, expected_head, path, contents, headline, body,
            ),
        });
        let data: CommitOnBranchData = self.graphql(&payload, "commit on branch").await?;
        data.into_oid()
            .ok_or_else(|| Error::Decode("GitHub answered the commit without it".into()))
    }

    /// The reactions on everything in a discussion, as the reader sees
    /// them: how many of each, and which are the reader's own. The lists
    /// count reactions without saying whose they are, and count none on a
    /// review or the body, so GraphQL is asked about every node at once.
    ///
    /// The same query asks which comments the reader may edit and delete.
    pub async fn fill_reactions(&self, discussion: &mut Discussion) -> Result<(), Error> {
        self.fill_discussion_nodes(discussion).await.map(drop)
    }

    /// Reports whether GraphQL returned the body node's permissions and reactions.
    pub(crate) async fn fill_discussion_nodes(
        &self,
        discussion: &mut Discussion,
    ) -> Result<bool, Error> {
        use crate::wire::nodes;
        let ids = nodes::reactable_ids(discussion);
        let read = self.read_nodes(&ids).await?;
        let body_read = discussion
            .handle
            .as_ref()
            .is_some_and(|h| read.contains_key(h.as_str()));
        nodes::apply_all(
            discussion,
            &read,
            |node, reactions, viewer_can_update, viewer_can_delete| {
                *reactions = node.reactions.clone();
                *viewer_can_update = node.viewer_can_update;
                if let Some(d) = viewer_can_delete {
                    *d = node.viewer_can_delete;
                }
            },
        );
        Ok(body_read)
    }

    /// The reactions on each of the nodes named, by id, a hundred to a
    /// query. A node GitHub cannot resolve, or that cannot be reacted to,
    /// is left out of the answer.
    pub async fn fetch_reactions(
        &self,
        node_ids: &[String],
    ) -> Result<std::collections::HashMap<String, Reactions>, Error> {
        Ok(self
            .read_nodes(node_ids)
            .await?
            .into_iter()
            .map(|(id, node)| (id, node.reactions))
            .collect())
    }

    /// The reactions on each of the nodes named and whether the reader
    /// may delete it, by id, a hundred to a query.
    async fn read_nodes_chunk(
        &self,
        ids: &[String],
    ) -> Result<std::collections::HashMap<String, NodeReading>, Error> {
        let payload = serde_json::json!({
            "query": reactions_query(),
            "variables": { "ids": ids },
        });
        let data: ReactionsData = self.graphql(&payload, "reactions").await?;
        Ok(data.by_id(ids))
    }

    async fn read_nodes(
        &self,
        node_ids: &[String],
    ) -> Result<std::collections::HashMap<String, NodeReading>, Error> {
        if node_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let chunks: Vec<&[String]> = node_ids.chunks(NODES_PER_QUERY).collect();
        let mut all = std::collections::HashMap::with_capacity(node_ids.len());
        for batch in chunks.chunks(4) {
            match batch {
                [a] => all.extend(self.read_nodes_chunk(a).await?),
                [a, b] => {
                    let (ra, rb) =
                        tokio::try_join!(self.read_nodes_chunk(a), self.read_nodes_chunk(b))?;
                    all.extend(ra);
                    all.extend(rb);
                }
                [a, b, c] => {
                    let (ra, rb, rc) = tokio::try_join!(
                        self.read_nodes_chunk(a),
                        self.read_nodes_chunk(b),
                        self.read_nodes_chunk(c),
                    )?;
                    all.extend(ra);
                    all.extend(rb);
                    all.extend(rc);
                }
                [a, b, c, d] => {
                    let (ra, rb, rc, rd) = tokio::try_join!(
                        self.read_nodes_chunk(a),
                        self.read_nodes_chunk(b),
                        self.read_nodes_chunk(c),
                        self.read_nodes_chunk(d),
                    )?;
                    all.extend(ra);
                    all.extend(rb);
                    all.extend(rc);
                    all.extend(rd);
                }
                _ => unreachable!(),
            }
        }
        Ok(all)
    }

    /// Add the reader's reaction to a subject, or take it back, and read
    /// the subject's reactions as they stand after. Adding one the reader
    /// already left, or taking back one they did not, is not an error:
    /// GitHub answers with the reactions as they are.
    pub async fn set_reaction(
        &self,
        node_id: &str,
        kind: ReactionKind,
        add: bool,
    ) -> Result<Reactions, Error> {
        if node_id.is_empty() {
            return Err(Error::Decode("the subject has no node id".into()));
        }
        let payload = serde_json::json!({
            "query": reaction_mutation(add),
            "variables": { "subject": node_id, "content": crate::wire::reactions::graphql(kind) },
        });
        let data: ReactionMutationData = self.graphql(&payload, "react").await?;
        data.into_reactions()
            .ok_or_else(|| Error::Decode("GitHub answered the reaction without its subject".into()))
    }

    /// GitHub's REST list and GraphQL mutations identify the same comment differently.
    pub(crate) async fn comment_node_id(
        &self,
        key: &perch_core::SubjectKey,
        place: CommentPlace,
        id: u64,
    ) -> Result<String, Error> {
        let repo = self.repo_slug(&key.repo)?;
        let path = match place {
            CommentPlace::Conversation => format!("issues/comments/{id}"),
            CommentPlace::Line | CommentPlace::FileComment => format!("pulls/comments/{id}"),
            CommentPlace::Review => format!("pulls/{}/reviews/{id}", key.number),
            CommentPlace::IssueBody => format!("issues/{}", key.number),
            CommentPlace::PullRequestBody => format!("pulls/{}", key.number),
        };
        #[derive(serde::Deserialize)]
        struct Node {
            id: u64,
            number: Option<u64>,
            node_id: String,
            issue_url: Option<String>,
            pull_request_url: Option<String>,
        }
        let body = self.get_text(&format!("/repos/{repo}/{path}")).await?;
        let node: Node = serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        let is_body = matches!(
            place,
            CommentPlace::IssueBody | CommentPlace::PullRequestBody
        );
        if is_body {
            if node.number.is_some_and(|n| n != key.number) {
                return Err(Error::Decode(
                    "GitHub returned another node for the subject number".into(),
                ));
            }
            return Ok(node.node_id);
        }
        if node.id != id {
            return Err(Error::Decode(
                "GitHub returned another node for the database ID".into(),
            ));
        }
        // The comment lookup endpoint is repository-wide. Verify the parent
        // returned by GitHub before using its GraphQL ID in a mutation.
        for (link, collection) in [(node.issue_url, "issues"), (node.pull_request_url, "pulls")] {
            let Some(link) = link else { continue };
            let parent = url::Url::parse(&link)
                .map_err(|_| Error::Decode("invalid GitHub comment parent URL".into()))?;
            let path = format!("/repos/{repo}/{collection}/{}", key.number);
            // Proxies can return either the configured API URL or the
            // repository host's canonical public/Enterprise API URL.
            let canonical = if key.repo.host().eq_ignore_ascii_case(GITHUB_COM) {
                "https://api.github.com".to_string()
            } else {
                format!("https://{}/api/v3", key.repo.host())
            };
            let canonical = url::Url::parse(&canonical)
                .map_err(|_| Error::Decode("invalid GitHub repository host".into()))?;
            let belongs = [&self.api_url, &canonical].iter().any(|base| {
                parent.origin() == base.origin()
                    && parent
                        .path()
                        .strip_prefix(base.path().trim_end_matches('/'))
                        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(&path))
            });
            if !belongs
                || !parent.username().is_empty()
                || parent.password().is_some()
                || parent.query().is_some()
                || parent.fragment().is_some()
                || (collection == "pulls" && key.kind != perch_core::ItemKind::PullRequest)
            {
                return Err(Error::Decode(
                    "GitHub returned a comment on another subject".into(),
                ));
            }
        }
        Ok(node.node_id)
    }

    /// Delete a comment on GitHub, for good, by its GraphQL id: one in
    /// the conversation, or one on a line of a pull request. GitHub
    /// refuses a reader who is neither its author nor able to write to
    /// the repository.
    pub async fn delete_comment(&self, node_id: &str, place: CommentPlace) -> Result<(), Error> {
        if node_id.is_empty() {
            return Err(Error::Decode("the comment has no node id".into()));
        }
        let field = match place {
            CommentPlace::Conversation => "deleteIssueComment",
            CommentPlace::Line | CommentPlace::FileComment => "deletePullRequestReviewComment",
            CommentPlace::PullRequestBody | CommentPlace::IssueBody | CommentPlace::Review => {
                return Err(Error::Decode(
                    "a description or a review is not deleted".into(),
                ));
            }
        };
        let payload = serde_json::json!({
            "query": format!(
                "mutation($id: ID!) {{ {field}(input: {{id: $id}}) {{ clientMutationId }} }}"
            ),
            "variables": { "id": node_id },
        });
        let _: serde_json::Value = self.graphql(&payload, "delete comment").await?;
        Ok(())
    }

    /// Edit a comment on GitHub, by its GraphQL id: one in the
    /// conversation, one on a line of a pull request, a pull request's or
    /// an issue's description, or a review's summary. The answer is the
    /// body GitHub keeps, and for a description when its pull request or
    /// issue last changed. GitHub refuses a reader who is neither its
    /// author nor able to write to the repository.
    ///
    /// A description's edit forgets the kept read of its pull request or
    /// issue, and keeps no answer to a read of it asked before, so the
    /// discussion read after it asks GitHub rather than taking a read from
    /// moments before the edit as current.
    pub async fn update_comment(
        &self,
        node_id: &str,
        place: CommentPlace,
        body: &str,
    ) -> Result<perch_forge::UpdatedDescription, Error> {
        if node_id.is_empty() {
            return Err(Error::Decode("the comment has no node id".into()));
        }
        // The last is where a description's subject is read from, by
        // repository and number.
        let (field, id, comment, read_at) = match place {
            CommentPlace::Conversation => ("updateIssueComment", "id", "issueComment", None),
            CommentPlace::Line | CommentPlace::FileComment => (
                "updatePullRequestReviewComment",
                "pullRequestReviewCommentId",
                "pullRequestReviewComment",
                None,
            ),
            CommentPlace::PullRequestBody => (
                "updatePullRequest",
                "pullRequestId",
                "pullRequest",
                Some("pulls"),
            ),
            CommentPlace::IssueBody => ("updateIssue", "id", "issue", Some("issues")),
            CommentPlace::Review => (
                "updatePullRequestReview",
                "pullRequestReviewId",
                "pullRequestReview",
                None,
            ),
        };
        let fields = if read_at.is_some() {
            "body number repository { nameWithOwner } updatedAt"
        } else {
            "body"
        };
        let payload = serde_json::json!({
            "query": format!(
                "mutation($id: ID!, $body: String!) {{ {field}(input: {{{id}: $id, body: $body}}) {{ {comment} {{ {fields} }} }} }}"
            ),
            "variables": { "id": node_id, "body": body },
        });
        let data: serde_json::Value = self.graphql(&payload, "edit comment").await?;
        let answer = data.get(field).and_then(|answer| answer.get(comment));
        let kept = answer
            .and_then(|comment| comment.get("body"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| Error::Decode("GitHub answered the edit without the comment".into()))?;
        let updated_at = answer
            .and_then(|comment| comment.get("updatedAt"))
            .and_then(serde_json::Value::as_str)
            .and_then(|at| at.parse().ok());
        if let (Some(read_at), Some(answer)) = (read_at, answer) {
            let number = answer.get("number").and_then(serde_json::Value::as_u64);
            let repo = answer
                .pointer("/repository/nameWithOwner")
                .and_then(serde_json::Value::as_str);
            if let (Some(number), Some(repo)) = (number, repo) {
                self.responses
                    .lock()
                    .unwrap()
                    .remove_any_case(&format!("/repos/{repo}/{read_at}/{number}"));
            }
        }
        Ok(perch_forge::UpdatedDescription {
            body: kept,
            updated_at,
        })
    }

    /// Whether the reader gave each of these issues a 👍, how many did,
    /// and whether they hear about it, in one query. An issue GitHub
    /// can't find is left out.
    pub async fn issue_viewer_states(
        &self,
        repo: &perch_core::RepoKey,
        numbers: &[u64],
    ) -> Result<Vec<crate::subscription::IssueViewerState>, Error> {
        if numbers.is_empty() {
            return Ok(Vec::new());
        }
        let (owner, name) = self.repo_parts(repo)?;
        let payload = serde_json::json!({
            "query": crate::subscription::issues_query(numbers),
            "variables": { "owner": owner, "name": name },
        });
        let (data, _problems) = self
            .graphql_partial::<crate::subscription::IssuesData>(&payload, "issue viewer states")
            .await?;
        Ok(data.map(|d| d.into_states(numbers)).unwrap_or_default())
    }

    /// Subscribe the reader to a subject, or unsubscribe or ignore it:
    /// `state` is `SUBSCRIBED`, `UNSUBSCRIBED` or `IGNORED`. Answers the
    /// state GitHub ended with.
    pub async fn set_subscription(&self, node_id: &str, state: &str) -> Result<String, Error> {
        if node_id.is_empty() {
            return Err(Error::Decode("the subject has no node id".into()));
        }
        let payload = serde_json::json!({
            "query": crate::subscription::SUBSCRIPTION_MUTATION,
            "variables": { "id": node_id, "state": state },
        });
        let data: crate::subscription::SubscriptionData =
            self.graphql(&payload, "subscribe").await?;
        data.state().ok_or_else(|| {
            Error::Decode("GitHub answered the subscription without its state".into())
        })
    }

    /// A repository's node id, and whether the reader has starred it.
    pub async fn fetch_star(&self, repo: &perch_core::RepoKey) -> Result<(String, bool), Error> {
        let (owner, name) = self.repo_parts(repo)?;
        let payload = serde_json::json!({
            "query": "query($owner: String!, $name: String!) { \
                      repository(owner: $owner, name: $name) { id viewerHasStarred } }",
            "variables": { "owner": owner, "name": name },
        });
        let data: serde_json::Value = self.graphql(&payload, "read a star").await?;
        let repository = &data["repository"];
        match (
            repository["id"].as_str(),
            repository["viewerHasStarred"].as_bool(),
        ) {
            (Some(id), Some(starred)) => Ok((id.to_string(), starred)),
            _ => Err(Error::Decode(format!(
                "GitHub answered without {repo}'s star"
            ))),
        }
    }

    /// Star the repository `node_id` names, as the reader.
    pub async fn add_star(&self, node_id: &str) -> Result<(), Error> {
        let payload = serde_json::json!({
            "query": "mutation($id: ID!) { addStar(input: {starrableId: $id}) { \
                      starrable { viewerHasStarred } } }",
            "variables": { "id": node_id },
        });
        let data: serde_json::Value = self.graphql(&payload, "star").await?;
        match data["addStar"]["starrable"]["viewerHasStarred"].as_bool() {
            Some(true) => Ok(()),
            _ => Err(Error::Decode("GitHub did not add the star".into())),
        }
    }

    /// When the rate limit GitHub last named lifts, as seconds since the
    /// epoch, while it's still in force.
    pub fn rate_limited_until(&self) -> Option<i64> {
        let until = self.rate_limit_until.load(Ordering::SeqCst);
        (until > jiff::Timestamp::now().as_second()).then_some(until)
    }

    /// The repository's users an `@` can name whose login or name
    /// matches `query`, at most `first` of them, in GitHub's order: who
    /// its own comment box suggests.
    pub async fn fetch_mentionable_users(
        &self,
        repo: &perch_core::RepoKey,
        query: &str,
        first: usize,
    ) -> Result<Vec<crate::MentionableUser>, Error> {
        let (owner, name) = self.repo_parts(repo)?;
        let payload = serde_json::json!({
            "query": crate::mentions::mentionable_users_query(),
            "variables": {
                "owner": owner,
                "name": name,
                "query": (!query.is_empty()).then_some(query),
                "first": first.clamp(1, 100),
            },
        });
        let data: crate::mentions::MentionableUsersData =
            self.graphql(&payload, "mentionable users").await?;
        Ok(data.into_users())
    }

    /// The repository's issues and pull requests a `#` can name for
    /// `query`, at most `first` found by the search, and the one with the
    /// number first when the query is one: who its own comment box
    /// suggests.
    pub async fn fetch_issue_references(
        &self,
        repo: &perch_core::RepoKey,
        query: &str,
        first: usize,
    ) -> Result<Vec<crate::IssueReference>, Error> {
        let (owner, name) = self.repo_parts(repo)?;
        let number = query.parse::<i32>().ok().filter(|n| *n > 0);
        let payload = serde_json::json!({
            "query": crate::references::issue_references_query(),
            "variables": {
                "owner": owner,
                "name": name,
                "search": crate::references::search_terms(&format!("{owner}/{name}"), query),
                "first": first.clamp(1, 100),
                "number": number.unwrap_or(1),
                "byNumber": number.is_some(),
            },
        });
        // A number nobody has is an error beside the search's answer.
        let (data, problems) = self
            .graphql_partial::<crate::references::IssueReferencesData>(&payload, "issue references")
            .await?;
        match data {
            Some(data) => Ok(data.into_references()),
            None if problems.is_empty() => Err(Error::Decode(
                "GitHub's GraphQL response had no data".into(),
            )),
            None => Err(Error::Graphql(problems.join("; "))),
        }
    }

    /// Fetch an issue by number.
    ///
    /// The issues endpoint answers for pull requests too, because GitHub
    /// numbers the two together. One is refused here, so nothing that calls
    /// this can store a pull request as an issue.
    pub async fn fetch_issue(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
    ) -> Result<Issue, Error> {
        let slug = self.repo_slug(repo)?;
        let body = self
            .get_text(&format!("/repos/{slug}/issues/{number}"))
            .await?;
        let payload: IssuePayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        if payload.is_pull_request() {
            return Err(Error::Decode(format!("{repo}#{number} is a pull request")));
        }
        self.issue_from_wire(payload, repo)
    }

    /// Close an issue: `PATCH /issues/{number}` with `state: closed` and
    /// the reason, which answers with the issue as it now stands. A
    /// duplicate names the original by its database id, read first by
    /// its number.
    pub async fn close_issue(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        reason: IssueCloseReason,
    ) -> Result<Issue, Error> {
        let slug = self.repo_slug(repo)?;
        let duplicate_issue_id = match reason {
            IssueCloseReason::Duplicate(original) if original == number => {
                return Err(Error::Decode("an issue cannot duplicate itself".into()));
            }
            IssueCloseReason::Duplicate(original) => {
                let body = self
                    .get_text(&format!("/repos/{slug}/issues/{original}"))
                    .await?;
                let payload: IssuePayload =
                    serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
                if payload.is_pull_request() {
                    return Err(Error::Decode(format!("#{original} is a pull request")));
                }
                Some(payload.id)
            }
            _ => None,
        };

        #[derive(serde::Serialize)]
        struct Request {
            state: &'static str,
            state_reason: &'static str,
            #[serde(skip_serializing_if = "Option::is_none")]
            duplicate_issue_id: Option<u64>,
        }

        let path = format!("/repos/{slug}/issues/{number}");
        let request = Request {
            state: "closed",
            state_reason: reason.as_str(),
            duplicate_issue_id,
        };
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self.write(Write::Patch, &path, Some(&request)).await?;
        let body = self.finish_response(response, &[StatusCode::OK], &format!("PATCH {path}"))?;
        let payload: IssuePayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        self.issue_from_wire(payload, repo)
    }

    /// Reopen a closed issue: `PATCH /issues/{number}` with `state:
    /// open`, which answers with the issue as it now stands.
    pub async fn reopen_issue(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
    ) -> Result<Issue, Error> {
        let slug = self.repo_slug(repo)?;

        #[derive(serde::Serialize)]
        struct Request {
            state: &'static str,
        }

        let path = format!("/repos/{slug}/issues/{number}");
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self
            .write(Write::Patch, &path, Some(&Request { state: "open" }))
            .await?;
        let body = self.finish_response(response, &[StatusCode::OK], &format!("PATCH {path}"))?;
        let payload: IssuePayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        self.issue_from_wire(payload, repo)
    }

    /// Whether the reader may close an issue, and whether they may reopen
    /// it: its author may close it, and so may anyone with triage access
    /// to its repository, who may also reopen it. GitHub works both out,
    /// as `viewerCanClose` and `viewerCanReopen`, each false while the
    /// issue is already that way.
    pub async fn viewer_can_close_issue(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
    ) -> Result<IssueRights, Error> {
        let (owner, name) = self.repo_parts(repo)?;

        #[derive(serde::Deserialize)]
        struct Data {
            repository: Option<Repository>,
        }
        #[derive(serde::Deserialize)]
        struct Repository {
            issue: Option<IssueNode>,
        }
        #[derive(serde::Deserialize)]
        struct IssueNode {
            viewer_can_close: bool,
            #[serde(default)]
            viewer_can_reopen: bool,
        }

        let payload = serde_json::json!({
            "query": "query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    issue(number: $number) {
      viewer_can_close: viewerCanClose
      viewer_can_reopen: viewerCanReopen
    }
  }
}",
            "variables": { "owner": owner, "name": name, "number": number },
        });
        let data: Data = self.graphql(&payload, "viewer can close").await?;
        data.repository
            .and_then(|repository| repository.issue)
            .map(|issue| IssueRights {
                close: issue.viewer_can_close,
                reopen: issue.viewer_can_reopen,
            })
            .ok_or_else(|| Error::Decode(format!("GitHub has no issue {repo}#{number}")))
    }

    /// Who issue or pull request `number` can be assigned to: whoever
    /// took part in it, then the repository's assignable users, at most
    /// `first` of each, when the reader may assign them; none when they
    /// may not. GitHub lets triage access and more assign, whoever opened
    /// the issue.
    pub async fn assignable_users(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        first: usize,
    ) -> Result<Option<Vec<crate::MentionableUser>>, Error> {
        let (owner, name) = self.repo_parts(repo)?;
        let payload = serde_json::json!({
            "query": crate::assignees::assignable_query(),
            "variables": {
                "owner": owner,
                "name": name,
                "number": number,
                "first": first.clamp(1, 100),
            },
        });
        let data: crate::assignees::AssignableData =
            self.graphql(&payload, "assignable users").await?;
        Ok(data.into_assignable())
    }

    /// Assign `logins` to an issue or pull request, or take them off it
    /// when `assign` is false: `POST` or `DELETE /issues/{number}/assignees`,
    /// which leave anyone else assigned as they were and answer with the
    /// issue. GitHub drops a login it will not assign without a word, so
    /// the answer is the one to believe.
    pub async fn set_assignees(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        logins: &[String],
        assign: bool,
    ) -> Result<crate::Assigned, Error> {
        let (owner, name) = self.repo_parts(repo)?;

        #[derive(serde::Serialize)]
        struct Request<'a> {
            assignees: &'a [String],
        }

        let path = format!("/repos/{owner}/{name}/issues/{number}/assignees");
        let request = Request { assignees: logins };
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let (response, method, expected) = if assign {
            let response = self.write(Write::Post, &path, Some(&request)).await;
            (response, "POST", StatusCode::CREATED)
        } else {
            let response = self.write(Write::Delete, &path, Some(&request)).await;
            (response, "DELETE", StatusCode::OK)
        };
        let response = response?;
        let body = self.finish_response(
            response,
            &[expected, StatusCode::OK],
            &format!("{method} {path}"),
        )?;
        let payload: IssuePayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(crate::Assigned {
            assignees: payload.assignees.into_iter().map(|u| u.login).collect(),
            updated_at: payload.updated_at,
        })
    }

    /// Read the repository's labels and the viewer's rights together. An
    /// archived repository still shows its applied labels but has no picker.
    pub async fn available_labels(
        &self,
        repo: &perch_core::RepoKey,
    ) -> Result<Option<Vec<LabelChoice>>, Error> {
        #[derive(serde::Deserialize)]
        struct Data {
            repository: Option<Repository>,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Repository {
            viewer_permission: Option<String>,
            is_archived: bool,
            labels: Option<Labels>,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Labels {
            nodes: Vec<Option<LabelRef>>,
            page_info: PageInfo,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct PageInfo {
            has_next_page: bool,
            end_cursor: Option<String>,
        }

        let (owner, name) = self.repo_parts(repo)?;
        let mut labels = Vec::new();
        let mut cursor = None::<String>;
        for _ in 0..LIST_MAX_PAGES {
            let payload = serde_json::json!({
                "query": "query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    viewerPermission
    isArchived
    labels(first: 100, after: $cursor) {
      nodes { name color description }
      pageInfo { hasNextPage endCursor }
    }
  }
}",
                "variables": { "owner": owner, "name": name, "cursor": cursor },
            });
            let data: Data = self.graphql(&payload, "repository labels").await?;
            let Some(repository) = data.repository else {
                return Ok(None);
            };
            if repository.is_archived
                || !crate::pulls::can_triage(repository.viewer_permission.as_deref())
            {
                return Ok(None);
            }
            let Some(page) = repository.labels else {
                return Ok(None);
            };
            labels.extend(page.nodes.into_iter().flatten().map(LabelChoice::from));
            if !page.page_info.has_next_page {
                labels.sort_by_cached_key(|l| l.name.to_lowercase());
                return Ok(Some(labels));
            }
            cursor = Some(
                page.page_info
                    .end_cursor
                    .filter(|end| !end.is_empty() && Some(end) != cursor.as_ref())
                    .ok_or_else(|| {
                        Error::Decode("GitHub did not advance the label cursor".into())
                    })?,
            );
        }
        Err(Error::Decode("Too many pages of repository labels".into()))
    }

    /// GitHub's single-label operations work on both issues and pull requests.
    /// Each returns all labels still on the subject, including concurrent edits.
    pub async fn change_label(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        label: &str,
        add: bool,
    ) -> Result<Vec<Label>, Error> {
        let (owner, name) = self.repo_parts(repo)?;
        // An empty or dot-segment name cannot be safely addressed on DELETE
        // (normalized away, it becomes "remove every label"), so reject it
        // symmetrically on add and remove.
        if label.trim().is_empty() || matches!(label, "." | "..") {
            return Err(Error::InvalidRequest("Invalid label name".into()));
        }
        let subject = format!("/repos/{owner}/{name}/issues/{number}");
        let path = format!("{subject}/labels");
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = if add {
            let request = serde_json::json!({ "labels": [label] });
            self.write(Write::Post, &path, Some(&request)).await?
        } else {
            let encoded =
                percent_encoding::utf8_percent_encode(label, percent_encoding::NON_ALPHANUMERIC);
            self.write(Write::Delete, &format!("{path}/{encoded}"), None::<&()>)
                .await?
        };
        let body = if !add && response.status == StatusCode::NOT_FOUND {
            // GitHub returns 404 both when the label was already removed
            // concurrently and when the subject itself is missing. Read the
            // subject's live labels to distinguish the two and stay in sync.
            let _ = self.finish_response(
                response,
                &[StatusCode::NOT_FOUND],
                &format!("change label {path}"),
            )?;
            self.check_rate_limit()?;
            let live = self
                .raw_request(
                    Method::GET,
                    &self.rest_url(&format!("{path}?per_page=100")),
                    HeaderMap::new(),
                    None,
                    false,
                )
                .await?;
            self.finish_response(live, &[StatusCode::OK], &format!("read labels {path}"))?
        } else {
            self.finish_response(response, &[StatusCode::OK], &format!("change label {path}"))?
        };
        // A pull request can be read through either endpoint. Neither
        // cached response should survive a successful label edit.
        self.responses.lock().unwrap().remove_any_case(&subject);
        self.forget_pull_request(repo, number);
        let labels: Vec<LabelRef> =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(labels.into_iter().map(Into::into).collect())
    }

    /// Who pull request `number` can request a review from: GitHub's
    /// suggested reviewers for the pull request, then the repository's
    /// assignable users (at most `first` of those), excluding the pull
    /// request's author, when the pull request is open and the reader may
    /// request reviewers; none otherwise. GitHub lets triage access and
    /// more, or the pull request's author, request reviewers.
    pub async fn requestable_reviewers(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        first: usize,
    ) -> Result<Option<Vec<crate::MentionableUser>>, Error> {
        let (owner, name) = self.repo_parts(repo)?;
        let payload = serde_json::json!({
            "query": crate::reviewers::requestable_query(),
            "variables": {
                "owner": owner,
                "name": name,
                "number": number,
                "first": first.clamp(1, 100),
            },
        });
        // `suggestedReviewers` can error on its own without invalidating
        // `assignableUsers` and the permission fields beside it.
        let (data, problems) = self
            .graphql_partial::<crate::reviewers::RequestableData>(&payload, "requestable reviewers")
            .await?;
        let Some(data) = data else {
            return Err(if problems.is_empty() {
                Error::Decode("GitHub's GraphQL response had no data".into())
            } else {
                Error::Graphql(problems.join("; "))
            });
        };
        Ok(data.into_requestable())
    }

    /// Request a review from `logins` on pull request `number`, or cancel
    /// their review request when `request` is false: `POST` or `DELETE
    /// /pulls/{number}/requested_reviewers`, which leave other requested
    /// reviewers as they were and answer with the pull request.
    pub async fn set_requested_reviewers(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
        logins: &[String],
        request: bool,
    ) -> Result<crate::RequestedReviewers, Error> {
        let (owner, name) = self.repo_parts(repo)?;

        #[derive(serde::Serialize)]
        struct Request<'a> {
            reviewers: &'a [String],
        }

        let path = format!("/repos/{owner}/{name}/pulls/{number}/requested_reviewers");
        let body_req = Request { reviewers: logins };
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let (response, method, expected) = if request {
            let response = self.write(Write::Post, &path, Some(&body_req)).await;
            (response, "POST", StatusCode::CREATED)
        } else {
            let response = self.write(Write::Delete, &path, Some(&body_req)).await;
            (response, "DELETE", StatusCode::OK)
        };
        let response = response?;
        let body = self.finish_response(
            response,
            &[expected, StatusCode::OK],
            &format!("{method} {path}"),
        )?;
        let payload: crate::reviewers::RequestedReviewersPayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        self.forget_pull_request(repo, number);
        Ok(payload.into_requested())
    }

    /// Whether a number in a repository is a pull request or an issue.
    /// GitHub numbers the two together, and the issues endpoint answers
    /// for both, with a `pull_request` key on a pull request.
    pub async fn subject_kind(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
    ) -> Result<crate::items::SubjectKind, Error> {
        let repo = self.repo_slug(repo)?;
        let body = self
            .get_text(&format!("/repos/{repo}/issues/{number}"))
            .await?;
        let payload: IssuePayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        Ok(if payload.is_pull_request() {
            crate::items::SubjectKind::PullRequest
        } else {
            crate::items::SubjectKind::Issue
        })
    }

    /// One page of GitHub's issue search, which finds pull requests too,
    /// most recently updated first unless the query says otherwise with
    /// a `sort:` qualifier, as github.com's search box takes one. `page`
    /// counts from 1.
    ///
    /// The search API has a window of its own. A search that finds it
    /// spent is refused until GitHub's reset, without asking, and no
    /// other request is held up by it.
    pub async fn search_issues(
        &self,
        query: &str,
        page: u32,
        per_page: u32,
    ) -> Result<crate::search::SearchPage, Error> {
        self.search_page(query, page, per_page)
            .await
            .map(|(page, _)| page)
    }

    pub(crate) async fn search_page(
        &self,
        query: &str,
        page: u32,
        per_page: u32,
    ) -> Result<(crate::search::SearchPage, Option<String>), Error> {
        let (query, sort, order) = search_sort(query);
        let q = percent_encoding::utf8_percent_encode(&query, percent_encoding::NON_ALPHANUMERIC);
        let path = format!(
            "/search/issues?q={q}&sort={sort}&order={order}&per_page={per_page}&page={page}"
        );
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let until = self.search_limit_until.load(Ordering::SeqCst);
        if until > Timestamp::now().as_second() {
            return Err(Error::RateLimited {
                reset_epoch: Some(until),
                retry_after_secs: None,
            });
        }
        let response = self.raw_get(&path, None).await?;
        let status = response.status;
        let (remaining, reset, retry_after) = rate_headers(&response.headers);
        self.note_spend(&format!("GET {path}"), status, &response.headers, None);
        let body = String::from_utf8_lossy(&response.body).into_owned();
        let spent = |reset_epoch, retry_after_secs| {
            self.search_limit_until.fetch_max(
                rate_limit_deadline(reset_epoch, retry_after_secs),
                Ordering::SeqCst,
            );
        };
        if !status.is_success() {
            let error = classify(status, remaining, reset, retry_after, body);
            if let Error::RateLimited {
                reset_epoch,
                retry_after_secs,
            } = &error
            {
                spent(*reset_epoch, *retry_after_secs);
            }
            return Err(error);
        }
        if remaining == Some(0) || retry_after.is_some() {
            spent(reset, retry_after);
        }
        let payload: crate::search::SearchPayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        let mut result = payload.into_page(&self.identity_host, page, per_page);
        let next = match response.headers.get("link") {
            Some(value) => link_page(
                value
                    .to_str()
                    .map_err(|_| Error::Decode("invalid GitHub search Link header".into()))?,
                "next",
            )
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| {
                *n > page
                    && u64::from(n - 1) * u64::from(per_page) < crate::search::SEARCH_RESULT_CAP
            }),
            None => (result.more && !result.hits.is_empty()).then(|| page + 1),
        };
        result.more = next.is_some();
        Ok((result, next.map(|n| n.to_string())))
    }

    pub(crate) fn pin_writes(
        &self,
        version: Option<perch_http::CredentialVersion>,
    ) -> Result<Self, Error> {
        self.check_read_credentials(version)?;
        Ok(Self {
            write_credentials: version,
            ..self.clone()
        })
    }

    pub(crate) fn check_read_credentials(
        &self,
        expected: Option<perch_http::CredentialVersion>,
    ) -> Result<(), Error> {
        if self.credential_version() == expected {
            Ok(())
        } else {
            Err(Error::Status {
                status: 409,
                body: "GitHub credentials changed during the read".into(),
            })
        }
    }

    pub(crate) async fn resolve_credentials(
        &self,
    ) -> Result<perch_http::ResolvedCredentials, perch_http::HttpError> {
        self.http.resolve_credentials().await
    }

    pub(crate) fn credential_version(&self) -> Option<perch_http::CredentialVersion> {
        self.http.credential_version()
    }

    pub fn credential_source(&self) -> Option<String> {
        self.http.credential_source()
    }

    /// Who the token belongs to: the login and the avatar, for the
    /// reader's own byline.
    pub async fn viewer(&self) -> Result<crate::model::UserPayload, Error> {
        let body = self.get("/user", None).await?.body;
        serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))
    }

    /// The conversation on an issue, read to the end.
    pub async fn fetch_issue_comments(
        &self,
        repo: &perch_core::RepoKey,
        number: u64,
    ) -> Result<Vec<IssueComment>, Error> {
        let repo = self.repo_slug(repo)?;
        let comments: Vec<IssueCommentPayload> = self
            .list_all(&format!("/repos/{repo}/issues/{number}/comments"))
            .await?;
        Ok(comments.into_iter().map(IssueComment::from).collect())
    }

    /// Who opened each thread's pull request or issue, and the state it is
    /// in, asked for in one GraphQL query and answered by thread id.
    ///
    /// Threads of any other kind, and those without a number, are passed
    /// over, as is a subject GitHub cannot resolve: one that was deleted,
    /// or whose repository the token cannot see. GitHub reports those as
    /// errors beside the rest of the answer, which is still read. The
    /// caller picks the batch: fifty or so is one query GitHub answers at
    /// once.
    pub async fn look_at_subjects(
        &self,
        threads: &[Thread],
    ) -> Result<Vec<(String, SubjectSnapshot)>, Error> {
        let Some(look) = SubjectLook::new(&self.identity_host, threads) else {
            return Ok(Vec::new());
        };
        let payload = serde_json::json!({ "query": look.query() });
        let (data, problems) = self
            .graphql_partial::<SubjectLookData>(&payload, "subject looks")
            .await?;
        let Some(data) = data else {
            return Err(if problems.is_empty() {
                Error::Decode("GitHub's GraphQL response had no data".into())
            } else {
                Error::Graphql(problems.join("; "))
            });
        };
        for problem in problems {
            tracing::debug!(problem, "a notification's subject could not be looked at");
        }
        Ok(look.read(data))
    }

    /// Who acted last on each of these pull requests and issues, named by
    /// repository and number, in the query `look_at_subjects` sends: fifty
    /// or so a request. A subject GitHub cannot resolve is passed over.
    pub async fn look_at_participants(
        &self,
        subjects: &[(perch_core::RepoKey, perch_core::ItemKind, u64)],
    ) -> Result<perch_forge::SubjectParticipants, Error> {
        let numbers: Vec<_> = subjects
            .iter()
            .map(|(repo, _, n)| (repo.clone(), *n))
            .collect();
        let Some(look) = SubjectLook::of_subjects(&self.identity_host, &numbers) else {
            return Ok(Vec::new());
        };
        let payload = serde_json::json!({ "query": look.query() });
        let (data, problems) = self
            .graphql_partial::<SubjectLookData>(&payload, "subject participants")
            .await?;
        let Some(data) = data else {
            return Err(if problems.is_empty() {
                Error::Decode("GitHub's GraphQL response had no data".into())
            } else {
                Error::Graphql(problems.join("; "))
            });
        };
        for problem in problems {
            tracing::debug!(problem, "a subject's participants could not be looked at");
        }
        Ok(look.participants(data))
    }

    /// The state of each of these pull requests and issues, named by
    /// repository and number: fifty or so a request, which GitHub counts
    /// as one point. A subject GitHub cannot resolve is passed over.
    pub async fn look_at_states(
        &self,
        subjects: &[(perch_core::RepoKey, u64)],
    ) -> Result<Vec<((perch_core::RepoKey, u64), SubjectState)>, Error> {
        let Some(look) = SubjectLook::of_subjects(&self.identity_host, subjects) else {
            return Ok(Vec::new());
        };
        let payload = serde_json::json!({ "query": look.state_query() });
        let (data, problems) = self
            .graphql_partial::<SubjectLookData>(&payload, "subject states")
            .await?;
        let Some(data) = data else {
            return Err(if problems.is_empty() {
                Error::Decode("GitHub's GraphQL response had no data".into())
            } else {
                Error::Graphql(problems.join("; "))
            });
        };
        for problem in problems {
            tracing::debug!(problem, "a subject's state could not be looked at");
        }
        Ok(look.states(data))
    }

    /// The pull request whose head is `owner:branch` on `repo`,
    /// open or closed, with a conditional request: an unchanged answer
    /// costs a 304 and returns `Unchanged`.
    pub async fn find_pull_for_branch(
        &self,
        repo: &perch_core::RepoKey,
        head_owner: &str,
        branch: &str,
        etag: Option<&str>,
    ) -> Result<PullLookup, Error> {
        let slug = self.repo_slug(repo)?;
        let head_raw = format!("{head_owner}:{branch}");
        let head =
            percent_encoding::utf8_percent_encode(&head_raw, percent_encoding::NON_ALPHANUMERIC);
        let path = format!("/repos/{slug}/pulls?head={head}&state=all&per_page=5");

        let fetched = self.get(&path, conditional(etag)).await?;
        if fetched.status == StatusCode::NOT_MODIFIED {
            return Ok(PullLookup::Unchanged);
        }
        let new_etag = header_str(&fetched.headers, ETAG.as_str());
        let payloads: Vec<PullPayload> =
            serde_json::from_str(&fetched.body).map_err(|e| Error::Decode(e.to_string()))?;
        // Open first, else the newest: a branch that had a pull request
        // closed and reopened as another should show the live one.
        let pick = payloads
            .iter()
            .position(|p| p.state.eq_ignore_ascii_case("open"))
            .or(if payloads.is_empty() { None } else { Some(0) });
        let pull = pick
            .map(|i| {
                let mut all = payloads;
                self.pull_from_wire(all.swap_remove(i), repo).map(Box::new)
            })
            .transpose()?;
        Ok(PullLookup::Answer {
            pull,
            etag: new_etag,
        })
    }

    /// The repository at the top of `repo`'s forks: the one it
    /// was forked from, all the way up, or itself when it is not a fork.
    /// A pull request only goes between two repositories with the same
    /// top.
    pub async fn fork_root(
        &self,
        repo: &perch_core::RepoKey,
    ) -> Result<perch_core::RepoKey, Error> {
        let repo = self.repo_slug(repo)?;
        #[derive(serde::Deserialize)]
        struct Repository {
            full_name: String,
            source: Option<Source>,
        }
        #[derive(serde::Deserialize)]
        struct Source {
            full_name: String,
        }

        let body = self.get_text(&format!("/repos/{repo}")).await?;
        let repo: Repository =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        self.key_from_slug(&repo.source.map_or(repo.full_name, |s| s.full_name))
    }

    /// Whether a commit's check runs or commit statuses may have changed
    /// since `tags` were read: both listings asked conditionally, so a
    /// quiet commit costs two 304s and none of the rate limit. The
    /// listings are read only to say whether they agree with a rollup
    /// already read; the rollup is what is shown. Only their first page is
    /// asked for, so a change past a commit's hundredth check goes unseen
    /// until something on the first page moves.
    pub async fn probe_checks(
        &self,
        repo: &perch_core::RepoKey,
        sha: &str,
        tags: &CheckTags,
    ) -> Result<CheckProbe, Error> {
        let credentials = self.credential_version();
        let repo = self.repo_slug(repo)?;
        let runs = format!("/repos/{repo}/commits/{sha}/check-runs?per_page=100");
        let statuses = format!("/repos/{repo}/commits/{sha}/status?per_page=100");
        let ((runs_tag, runs_body), (statuses_tag, statuses_body)) = tokio::try_join!(
            self.probe(&runs, tags.runs.as_deref()),
            self.probe(&statuses, tags.statuses.as_deref()),
        )?;
        self.check_read_credentials(credentials)?;
        let runs = runs_body
            .as_deref()
            .map(rest_check_runs)
            .transpose()
            .map_err(|e| Error::Decode(e.to_string()))?;
        let statuses = statuses_body
            .as_deref()
            .map(rest_statuses)
            .transpose()
            .map_err(|e| Error::Decode(e.to_string()))?;
        // A missing body was confirmed with a 304. A truncated
        // body cannot validate the entire listing on future polls.
        let needs_full_rollup = matches!(runs, Some(None)) || matches!(statuses, Some(None));
        let seen = runs
            .flatten()
            .zip(statuses.flatten())
            .map(|(mut runs, statuses)| {
                runs.extend(statuses);
                runs
            });
        Ok(CheckProbe {
            tags: CheckTags {
                runs: runs_tag,
                statuses: statuses_tag,
            },
            seen,
            needs_full_rollup,
        })
    }

    /// The tag `path` answers with now, and the body when it came: the old
    /// tag on a 304, else its `ETag`, else a hash of the body so a change
    /// can still be told.
    async fn probe(
        &self,
        path: &str,
        tag: Option<&str>,
    ) -> Result<(Option<String>, Option<String>), Error> {
        let etag = tag.filter(|t| !t.starts_with("body:"));
        let fetched = self.get(path, conditional(etag)).await?;
        if fetched.status == StatusCode::NOT_MODIFIED {
            return etag
                .map(|tag| (Some(tag.to_owned()), None))
                .ok_or_else(|| Error::Status {
                    status: StatusCode::NOT_MODIFIED.as_u16(),
                    body: "GitHub returned 304 without a conditional request".into(),
                });
        }
        let tag = header_str(&fetched.headers, ETAG.as_str()).unwrap_or_else(|| {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            fetched.body.hash(&mut hasher);
            format!("body:{:x}", hasher.finish())
        });
        Ok((Some(tag), Some(fetched.body)))
    }

    /// Open a pull request on `repo` from `head`, which is
    /// `owner:branch`, into `base`. The branch must be pushed already.
    pub async fn create_pull_request(
        &self,
        repo: &perch_core::RepoKey,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
        draft: bool,
    ) -> Result<PullRequest, Error> {
        let slug = self.repo_slug(repo)?;

        #[derive(serde::Serialize)]
        struct Request<'a> {
            title: &'a str,
            body: &'a str,
            head: &'a str,
            base: &'a str,
            draft: bool,
        }

        let path = format!("/repos/{slug}/pulls");
        let request = Request {
            title,
            body,
            head,
            base,
            draft,
        };
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self.write(Write::Post, &path, Some(&request)).await?;
        let body =
            self.finish_response(response, &[StatusCode::CREATED], &format!("POST {path}"))?;
        let payload: PullPayload =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        self.pull_from_wire(payload, repo)
    }

    /// Every page of a list endpoint, concatenated.
    ///
    /// Stops at the first short page rather than following `Link` headers,
    /// which is what `list_threads` does too. Interactive reads are capped
    /// at a hundred pages, while history keeps the complete conversation.
    async fn list_all<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<Vec<T>, Error> {
        let mut all = Vec::new();
        for page in 1..=LIST_MAX_PAGES {
            let body = self.get_text(&page_path(path, page)).await?;
            let items: Vec<T> =
                serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
            let short = items.len() < LIST_PER_PAGE;
            all.extend(items);
            if short {
                break;
            }
        }
        Ok(all)
    }

    /// A list GitHub keeps oldest first, cut to `max_pages` pages when it
    /// runs longer: the first page, and the newest after it. The first is
    /// read anyway, since its `Link` header says where the list ends, so
    /// keeping it costs nothing; the pages between are the ones skipped.
    ///
    /// A 304 on the first page can hand back a `Link` kept from when the
    /// list was shorter, so pages past the last one it names are read too
    /// while they come full, and the oldest of the newest are let go.
    async fn list_first_and_newest_pages<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        max_pages: usize,
    ) -> Result<Vec<T>, Error> {
        let (body, link) = self.get_linked(&page_path(path, 1)).await?;
        let mut all: Vec<T> =
            serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
        let newest = max_pages.saturating_sub(1);
        if all.len() < LIST_PER_PAGE || newest == 0 {
            return Ok(all);
        }
        let first = newest_pages_from(link.as_deref().and_then(last_page), newest);
        let mut tail = std::collections::VecDeque::new();
        for page in first..first.saturating_add(LIST_MAX_PAGES) {
            let body = self.get_text(&page_path(path, page)).await?;
            let items: Vec<T> =
                serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
            if items.is_empty() {
                break;
            }
            let short = items.len() < LIST_PER_PAGE;
            tail.push_back(items);
            if tail.len() > newest {
                tail.pop_front();
            }
            if short {
                break;
            }
        }
        all.extend(tail.into_iter().flatten());
        Ok(all)
    }

    /// One GET whose body is all the caller wants.
    ///
    /// Asked with the tag of the body last read at `path`, if one is kept:
    /// a 304 hands that body back, so the caller cannot tell the two apart
    /// except by the rate limit it did not spend.
    async fn get_text(&self, path: &str) -> Result<String, Error> {
        self.get_linked(path).await.map(|(body, _)| body)
    }

    /// `get_text`, and the `Link` header the body came with: the answer's
    /// own when it has one, else, on a 304, the one kept beside the body.
    /// A kept one can be out of date, since a page's tag says nothing of
    /// the pages after it.
    ///
    /// An answer to a read asked before a change forgot `path` goes to
    /// the caller alone: GitHub may have answered from before the change,
    /// and kept, the answer would count as current.
    async fn get_linked(&self, path: &str) -> Result<(String, Option<String>), Error> {
        match self.get_linked_conditional(path, None).await? {
            Conditional::Changed { value, .. } => Ok(value),
            Conditional::Unchanged => {
                Err(Error::Decode("unconditional page read returned 304".into()))
            }
        }
    }

    async fn get_linked_conditional(
        &self,
        path: &str,
        previous: Option<&str>,
    ) -> Result<Conditional<(String, Option<String>)>, Error> {
        for attempt in 0..2 {
            let credentials = self.credential_version();
            let previous = previous.filter(|_| attempt == 0);
            let (known, forgets) = {
                let mut responses = self.responses.lock().unwrap();
                let known = (!self.history_request)
                    .then(|| responses.get_lazy(path))
                    .flatten()
                    .filter(|entry| entry.credentials == credentials);
                (known, responses.forgets())
            };
            let tag = previous.or_else(|| known.as_ref().map(|k| k.etag.as_str()));
            let fetched = self.get(path, conditional(tag)).await?;
            if self.credential_version() != credentials {
                // An SSO or token refresh may have changed the reader during the
                // exchange. A 304 must never revive a body from the old account.
                continue;
            }
            let link = header_str(&fetched.headers, LINK.as_str());
            let mut responses = self.responses.lock().unwrap();
            let forgotten = responses.forgotten_since(path, forgets);
            let keep = !self.history_request && !forgotten;
            if fetched.status == StatusCode::NOT_MODIFIED {
                if keep {
                    responses.confirm_if(path, credentials, tag);
                }
                if previous.is_some() {
                    if forgotten {
                        continue;
                    }
                    return Ok(Conditional::Unchanged);
                }
                return match known.and_then(|known| {
                    known
                        .body_string()
                        .map(|body| (body, known.link, known.etag))
                }) {
                    Some((body, cached_link, etag)) => Ok(Conditional::Changed {
                        value: (body, link.or(cached_link)),
                        validator: (!forgotten).then_some(etag),
                    }),
                    None => Err(Error::Status {
                        status: StatusCode::NOT_MODIFIED.as_u16(),
                        body: String::new(),
                    }),
                };
            }
            let validator = header_str(&fetched.headers, ETAG.as_str()).filter(|_| !forgotten);
            if keep {
                match &validator {
                    Some(etag) => responses.put(
                        path,
                        Known {
                            credentials,
                            etag: etag.clone(),
                            body: fetched.body.as_str().into(),
                            link: link.clone(),
                        },
                    ),
                    None => responses.remove(path),
                }
            }
            return Ok(Conditional::Changed {
                value: (fetched.body, link),
                validator,
            });
        }
        Err(Error::Status {
            status: 409,
            body: "GitHub credentials or resource changed during the read".into(),
        })
    }

    /// `get_text`, without asking when GitHub said the kept body was
    /// current no longer than `within` ago.
    async fn get_text_within(&self, path: &str, within: Duration) -> Result<String, Error> {
        let fresh = self
            .responses
            .lock()
            .unwrap()
            .fresh(path, within)
            .filter(|known| known.credentials == self.credential_version());
        match fresh {
            Some(known) => Ok(known.body.to_string()),
            None => self.get_text(path).await,
        }
    }

    /// One GET, classified the way every request is.
    ///
    /// A 2xx comes back with its body; a 304 comes back with an empty one,
    /// for the callers that asked conditionally; anything else is an error.
    /// Rate-limit response headers are still used to classify an error.
    async fn get(&self, path: &str, headers: Option<HeaderMap>) -> Result<Fetched, Error> {
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let response = self.raw_get(path, headers).await?;
        let status = response.status;
        let headers = response.headers;
        let (remaining, reset, retry_after) = rate_headers(&headers);
        self.remember_rate_headers(&headers, remaining, reset, retry_after);
        self.note_spend(&format!("GET {path}"), status, &headers, None);

        if status == StatusCode::NOT_MODIFIED {
            return Ok(Fetched {
                status,
                headers,
                body: String::new(),
            });
        }

        let body = String::from_utf8_lossy(&response.body).into_owned();
        if !status.is_success() {
            let error = classify(status, remaining, reset, retry_after, body);
            self.remember_rate_limit(&error);
            return Err(error);
        }
        Ok(Fetched {
            status,
            headers,
            body,
        })
    }

    /// One GraphQL request with the same shared rate gate and HTTP error
    /// classification as the REST client. An answer with errors in it is
    /// an error, whatever data came beside them.
    async fn graphql<T: serde::de::DeserializeOwned>(
        &self,
        payload: &serde_json::Value,
        what: &str,
    ) -> Result<T, Error> {
        let (data, problems) = self.graphql_partial(payload, what).await?;
        if !problems.is_empty() {
            return Err(Error::Graphql(problems.join("; ")));
        }
        data.ok_or_else(|| Error::Decode("GitHub's GraphQL response had no data".into()))
    }

    /// One GraphQL request whose answer may be partial: the data that
    /// came, and the errors GitHub reported beside it, for a query whose
    /// parts can fail one at a time. Rate limits and HTTP failures are
    /// errors as everywhere.
    async fn graphql_partial<T: serde::de::DeserializeOwned>(
        &self,
        payload: &serde_json::Value,
        what: &str,
    ) -> Result<(Option<T>, Vec<String>), Error> {
        let payload = if spend_logged() {
            asking_cost(payload)
        } else {
            Cow::Borrowed(payload)
        };
        let asked = matches!(payload, Cow::Owned(_));
        let _request_guard = self.api_permit().await;
        self.check_rate_limit()?;
        let body =
            serde_json::to_vec(payload.as_ref()).map_err(|e| Error::Decode(e.to_string()))?;
        let response = self
            .raw_request(
                Method::POST,
                &self.graphql_url,
                HeaderMap::new(),
                Some(&body),
                !is_mutation(&payload),
            )
            .await?;
        let what = format!("POST /graphql {what}");
        let body = self.finish_costed(response, &[StatusCode::OK], &what, graphql_cost)?;
        let envelope: GraphqlEnvelope<T> = if asked {
            // Some answers are maps of aliases, which would read the cost
            // as one of theirs.
            let mut value: serde_json::Value =
                serde_json::from_str(&body).map_err(|e| Error::Decode(e.to_string()))?;
            if let Some(data) = value.get_mut("data").and_then(|d| d.as_object_mut()) {
                data.remove("perch_cost");
            }
            serde_json::from_value(value)
        } else {
            serde_json::from_str(&body)
        }
        .map_err(|e| Error::Decode(e.to_string()))?;
        Ok((
            envelope.data,
            envelope
                .errors
                .into_iter()
                .map(|error| error.message)
                .collect(),
        ))
    }

    /// Classify a mutation response with the same error behavior as GETs.
    /// Some notification endpoints use 304 as a
    /// successful idempotent result, so accepted statuses are explicit.
    fn finish_mutation(
        &self,
        response: HttpResponse,
        accepted: &[StatusCode],
        what: &str,
    ) -> Result<(), Error> {
        self.finish_response(response, accepted, what).map(drop)
    }

    /// Consume a response, preserving its body for a JSON-returning mutation.
    /// `what` names the request in the spend log.
    fn finish_response(
        &self,
        response: HttpResponse,
        accepted: &[StatusCode],
        what: &str,
    ) -> Result<String, Error> {
        self.finish_costed(response, accepted, what, |_| None)
    }

    /// The same, with the request's cost read from its body when the body
    /// says it.
    fn finish_costed(
        &self,
        response: HttpResponse,
        accepted: &[StatusCode],
        what: &str,
        cost: fn(&str) -> Option<i64>,
    ) -> Result<String, Error> {
        let status = response.status;
        let headers = response.headers;
        let (remaining, reset, retry_after) = rate_headers(&headers);
        self.remember_rate_headers(&headers, remaining, reset, retry_after);
        let body = String::from_utf8_lossy(&response.body).into_owned();
        if spend_logged() {
            let cost = cost(&body);
            self.note_spend(what, status, &headers, cost);
        }

        if accepted.contains(&status) {
            return Ok(body);
        }
        let error = classify(status, remaining, reset, retry_after, body);
        self.remember_rate_limit(&error);
        Err(error)
    }

    fn rest_url(&self, path: &str) -> String {
        // Pagination links carry the API prefix already (e.g. /api/v3).
        let prefix = self.api_url.path().trim_end_matches('/');
        if !prefix.is_empty()
            && path
                .strip_prefix(prefix)
                .is_some_and(|p| p.starts_with('/'))
        {
            format!("{}{path}", self.api_url.origin().ascii_serialization())
        } else {
            format!("{}{path}", self.api_url.as_str().trim_end_matches('/'))
        }
    }

    async fn raw_get(&self, path: &str, headers: Option<HeaderMap>) -> Result<HttpResponse, Error> {
        self.raw_request(
            Method::GET,
            &self.rest_url(path),
            headers.unwrap_or_default(),
            None,
            true,
        )
        .await
    }

    async fn raw_request(
        &self,
        method: Method,
        url: &str,
        mut headers: HeaderMap,
        body: Option<&[u8]>,
        idempotent: bool,
    ) -> Result<HttpResponse, Error> {
        headers.insert(
            "x-github-api-version",
            HeaderValue::from_static("2022-11-28"),
        );
        headers.insert(
            http::header::ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        if body.is_some() {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        let request = async {
            if idempotent {
                self.http
                    .send_raw_retryable(method, url, body, &headers)
                    .await
            } else if let Some(version) = self.write_credentials {
                self.http
                    .send_raw_for_credentials(method, url, body, &headers, version)
                    .await
            } else {
                self.http.send_raw(method, url, body, &headers).await
            }
        };
        tokio::time::timeout(self.request_timeout, request)
            .await
            .map_err(|_| Error::Network("GitHub API request timed out".into()))?
            .map_err(map_http_error)
    }

    async fn write<B: serde::Serialize + ?Sized>(
        &self,
        verb: Write,
        path: &str,
        body: Option<&B>,
    ) -> Result<HttpResponse, Error> {
        let method = match verb {
            Write::Post => Method::POST,
            Write::Patch => Method::PATCH,
            Write::Put => Method::PUT,
            Write::Delete => Method::DELETE,
        };
        let bytes = body
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|e| Error::Decode(e.to_string()))?;
        self.raw_request(
            method,
            &self.rest_url(path),
            HeaderMap::new(),
            bytes.as_deref(),
            false,
        )
        .await
    }

    /// A place among the requests in flight, held until the response is
    /// read.
    async fn api_permit(&self) -> tokio::sync::SemaphorePermit<'_> {
        self.api_requests
            .acquire()
            .await
            .expect("the API semaphore is never closed")
    }

    fn check_rate_limit(&self) -> Result<(), Error> {
        let until = if self.history_request {
            self.history_rate_limited_until()
        } else {
            self.rate_limited_until()
        };
        if let Some(until) = until {
            return Err(Error::RateLimited {
                reset_epoch: Some(until),
                retry_after_secs: None,
            });
        }
        Ok(())
    }

    fn remember_rate_headers(
        &self,
        headers: &HeaderMap,
        remaining: Option<i64>,
        reset_epoch: Option<i64>,
        retry_after_secs: Option<u64>,
    ) {
        if remaining == Some(0) || retry_after_secs.is_some() {
            self.remember_rate_limit(&Error::RateLimited {
                reset_epoch,
                retry_after_secs,
            });
        }
        if remaining.is_some_and(|remaining| remaining <= HISTORY_RATE_RESERVE)
            && matches!(
                headers
                    .get("x-ratelimit-resource")
                    .and_then(|value| value.to_str().ok()),
                Some("core" | "graphql") | None
            )
        {
            self.history_rate_limit_until.fetch_max(
                rate_limit_deadline(reset_epoch, retry_after_secs),
                Ordering::SeqCst,
            );
        }
    }

    fn remember_rate_limit(&self, error: &Error) {
        let Error::RateLimited {
            reset_epoch,
            retry_after_secs,
        } = error
        else {
            return;
        };
        let until = rate_limit_deadline(*reset_epoch, *retry_after_secs);
        self.rate_limit_until.fetch_max(until, Ordering::SeqCst);
    }

    /// Log one request's cost against its rate-limit resource, beside what
    /// this process has spent of that resource in the current window and
    /// since launch. `used` is the whole account's spend in the window,
    /// which counts every other client on the same token too.
    ///
    /// `cost` is what the response said it cost. Without it, a request
    /// costs one, except a 304, which GitHub does not count.
    fn note_spend(&self, what: &str, status: StatusCode, headers: &HeaderMap, cost: Option<i64>) {
        if !spend_logged() {
            return;
        }
        let resource =
            header_str(headers, "x-ratelimit-resource").unwrap_or_else(|| "unknown".into());
        let reset = header_str(headers, "x-ratelimit-reset").and_then(|v| v.parse::<i64>().ok());
        let cost = cost.unwrap_or(i64::from(status != StatusCode::NOT_MODIFIED));
        let now = Timestamp::now().as_second();
        let (window, total) = {
            let mut spent = self.spent.lock().unwrap();
            let spent = spent.entry(resource.clone()).or_default();
            // Windows an hour past their reset are done with.
            spent.windows.retain(|reset, _| *reset > now - 3600);
            let window = spent.windows.entry(reset.unwrap_or(0)).or_default();
            *window += cost;
            let window = *window;
            spent.total += cost;
            (window, spent.total)
        };
        let header = |name| header_str(headers, name).unwrap_or_else(|| "?".into());
        tracing::debug!(
            target: SPEND,
            cost,
            window,
            total,
            used = %format!("{}/{}", header("x-ratelimit-used"), header("x-ratelimit-limit")),
            resets_in = %reset.map_or("?".into(), |reset| format!("{}s", reset - now)),
            "{what} {} {resource}",
            status.as_u16(),
        );
    }

    /// The repository's latest release: its newest that is neither a
    /// draft nor a prerelease. `None` when it has none, or when the token
    /// can't see the repository, since GitHub answers both with a 404.
    pub async fn latest_release(
        &self,
        repo: &perch_core::RepoKey,
    ) -> Result<Option<Release>, Error> {
        let repo = self.repo_slug(repo)?;
        let body = match self
            .get_text(&format!("/repos/{repo}/releases/latest"))
            .await
        {
            Ok(body) => body,
            Err(Error::Status { status: 404, .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        serde_json::from_str(&body)
            .map(Some)
            .map_err(|e| Error::Decode(e.to_string()))
    }

    /// Who `login` is, as their page says. `None` for a login GitHub has
    /// no account for.
    pub async fn profile(&self, login: &str) -> Result<Option<Profile>, Error> {
        let body = match self.get_text(&format!("/users/{login}")).await {
            Ok(body) => body,
            Err(Error::Status { status: 404, .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        serde_json::from_str::<crate::wire::users::ProfilePayload>(&body)
            .map(|payload| Some(Profile::from(payload)))
            .map_err(|e| Error::Decode(e.to_string()))
    }

    /// Lightweight preview for a GitHub URL (issue, pull request, commit,
    /// discussion, release, blob or repository). Returns `Ok(None)` when
    /// GitHub has no resource at that address.
    pub async fn link_preview(
        &self,
        target: &crate::link_preview::GitHubLink,
    ) -> Result<Option<crate::link_preview::GitHubPreview>, Error> {
        use crate::link_preview::{
            CommitData, DiscussionData, GitHubLink, GitHubPreview, ReleaseData, RepositoryData,
            SubjectData, COMMIT_QUERY, DISCUSSION_QUERY, PREVIEW_CODE_LINES, RELEASE_QUERY,
            REPOSITORY_QUERY, SUBJECT_QUERY,
        };
        let repo = target.repo();
        let gh_repo = self.github_repo(repo)?;
        let key = gh_repo.key();
        let (owner, name) = gh_repo.parts();
        match target {
            GitHubLink::Subject { number, .. } | GitHubLink::ChangeRequest { number, .. } => {
                let Ok(num) = i64::try_from(*number) else {
                    return Ok(None);
                };
                let payload = serde_json::json!({
                    "query": SUBJECT_QUERY,
                    "variables": { "owner": owner, "name": name, "number": num },
                });
                let (data, _) = self
                    .graphql_partial::<SubjectData>(&payload, "link_preview:subject")
                    .await?;
                Ok(data.and_then(|d| d.into_preview(key)))
            }
            GitHubLink::Commit { sha, .. } => {
                let payload = serde_json::json!({
                    "query": COMMIT_QUERY,
                    "variables": { "owner": owner, "name": name, "expression": sha },
                });
                let (data, _) = self
                    .graphql_partial::<CommitData>(&payload, "link_preview:commit")
                    .await?;
                Ok(data.and_then(|d| d.into_preview(key)))
            }
            GitHubLink::Discussion { number, .. } => {
                let Ok(num) = i64::try_from(*number) else {
                    return Ok(None);
                };
                let payload = serde_json::json!({
                    "query": DISCUSSION_QUERY,
                    "variables": { "owner": owner, "name": name, "number": num },
                });
                let (data, _) = self
                    .graphql_partial::<DiscussionData>(&payload, "link_preview:discussion")
                    .await?;
                Ok(data.and_then(|d| d.into_preview(key)))
            }
            GitHubLink::Release { tag, .. } => {
                let payload = serde_json::json!({
                    "query": RELEASE_QUERY,
                    "variables": { "owner": owner, "name": name, "tag": tag },
                });
                let (data, _) = self
                    .graphql_partial::<ReleaseData>(&payload, "link_preview:release")
                    .await?;
                Ok(data.and_then(|d| d.into_preview(key)))
            }
            GitHubLink::Repository { .. } => {
                let payload = serde_json::json!({
                    "query": REPOSITORY_QUERY,
                    "variables": { "owner": owner, "name": name },
                });
                let (data, _) = self
                    .graphql_partial::<RepositoryData>(&payload, "link_preview:repo")
                    .await?;
                Ok(data.and_then(|d| d.into_preview(key)))
            }
            GitHubLink::Blob {
                rev,
                path,
                line,
                end_line,
                ..
            } => match self.file_text(repo, rev, path).await? {
                Ok(text) => {
                    let (start_line, focus_start, focus_end, lines, total_lines) =
                        crate::link_preview::slice_lines(
                            &text,
                            *line,
                            *end_line,
                            PREVIEW_CODE_LINES,
                        );
                    Ok(Some(GitHubPreview::Blob {
                        truncated: false,
                        repo: repo.display_name().to_owned(),
                        rev: rev.clone(),
                        path: path.clone(),
                        start_line,
                        focus_start,
                        focus_end,
                        lines,
                        total_lines,
                        binary: false,
                    }))
                }
                Err(crate::commits::Unreadable::Binary) => Ok(Some(GitHubPreview::Blob {
                    truncated: false,
                    repo: repo.display_name().to_owned(),
                    rev: rev.clone(),
                    path: path.clone(),
                    start_line: 1,
                    focus_start: None,
                    focus_end: None,
                    lines: Vec::new(),
                    total_lines: 0,
                    binary: true,
                })),
                Err(crate::commits::Unreadable::Missing | crate::commits::Unreadable::TooLarge) => {
                    Ok(None)
                }
            },
        }
    }

    /// Download a release's file, whole, into memory.
    ///
    /// It's asked of the API, with the token when that's api.github.com,
    /// which redirects to storage elsewhere; the client drops the token on
    /// the way. Anything short of the size the release lists is an error,
    /// so a dropped connection never passes for the file.
    pub async fn download_release_asset(&self, asset: &ReleaseAsset) -> Result<Vec<u8>, Error> {
        let limit = usize::try_from(asset.size)
            .map_err(|_| Error::Decode("release asset is too large".into()))?;
        let bytes = self
            .http
            .download(
                &asset.url,
                limit,
                "application/octet-stream",
                RELEASE_ASSET_TIMEOUT,
            )
            .await
            .map_err(map_http_error)?;
        if bytes.len() as u64 != asset.size {
            return Err(Error::Network(format!(
                "{} came to {} bytes, not the {} its release lists",
                asset.name,
                bytes.len(),
                asset.size
            )));
        }
        Ok(bytes)
    }

    pub(crate) fn authenticates_media(&self, url: &str) -> bool {
        self.http.authenticates_media(url)
    }

    /// Download an avatar at display size. Returns raw encoded bytes.
    pub async fn fetch_avatar(&self, url: &str) -> Result<Vec<u8>, Error> {
        let sized = with_size_param(url, 64);
        self.http
            .fetch_media(&sized, PICTURE_BYTES)
            .await
            .map_err(map_http_error)
    }

    /// Download a picture a comment shows. Returns raw encoded bytes.
    ///
    /// One uploaded to github.com, as GitHub's editor puts a pasted
    /// screenshot at `github.com/user-attachments/assets/…`, is asked for
    /// with the token, which a private repository's needs; it redirects to
    /// storage elsewhere, and the client drops the token on the way. Any
    /// other host is asked without it.
    pub async fn fetch_picture(&self, url: &str) -> Result<Vec<u8>, Error> {
        self.http
            .fetch_media(url, PICTURE_BYTES)
            .await
            .map_err(map_http_error)
    }
}

/// How long a release's file may take to download. The client's own 20
/// seconds is for API calls; Perch's tarball is tens of megabytes.
const RELEASE_ASSET_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The most a picture may weigh: GitHub takes uploads of up to 10 MB, and
/// a picture from elsewhere bigger than this is not one to draw in a
/// comment.
const PICTURE_BYTES: usize = 25 * 1024 * 1024;

#[derive(Debug, serde::Deserialize)]
struct GraphqlEnvelope<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GraphqlProblem>,
}

#[derive(Debug, serde::Deserialize)]
struct GraphqlProblem {
    #[serde(default)]
    message: String,
}

/// Whether the spend log is on.
fn spend_logged() -> bool {
    tracing::enabled!(target: SPEND, tracing::Level::DEBUG)
}

/// The payload with its query asking its own cost beside its answer. A
/// mutation is left as it is: `rateLimit` is a field of `Query`.
fn asking_cost(payload: &serde_json::Value) -> Cow<'_, serde_json::Value> {
    let Some(query) = payload.get("query").and_then(serde_json::Value::as_str) else {
        return Cow::Borrowed(payload);
    };
    let open = query.find('{');
    let Some(open) = open.filter(|_| !is_mutation(payload)) else {
        return Cow::Borrowed(payload);
    };
    let mut asked = payload.clone();
    asked["query"] = format!("{} {COST_FIELD}{}", &query[..=open], &query[open + 1..]).into();
    Cow::Owned(asked)
}

/// Whether a GraphQL payload is a mutation.
fn is_mutation(payload: &serde_json::Value) -> bool {
    payload
        .get("query")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|query| query.trim_start().starts_with("mutation"))
}

/// What a GraphQL answer says its query cost, when it was asked.
fn graphql_cost(body: &str) -> Option<i64> {
    #[derive(serde::Deserialize)]
    struct Probe {
        data: Option<Data>,
    }
    #[derive(serde::Deserialize)]
    struct Data {
        perch_cost: Option<Cost>,
    }
    #[derive(serde::Deserialize)]
    struct Cost {
        cost: i64,
    }
    let probe: Probe = serde_json::from_str(body).ok()?;
    Some(probe.data?.perch_cost?.cost)
}

/// The request headers for a conditional GET: `If-None-Match` when there
/// is a tag to ask with, nothing otherwise.
pub(crate) fn validate_commit_oid(sha: &str) -> Result<(), Error> {
    perch_core::ChangeRefSpec::sha_only(sha)
        .map(drop)
        .map_err(|e| Error::InvalidRequest(e.to_string()))
}

fn conditional(etag: Option<&str>) -> Option<HeaderMap> {
    let value = etag.and_then(|e| HeaderValue::from_str(e).ok())?;
    let mut headers = HeaderMap::new();
    headers.insert(IF_NONE_MATCH, value);
    Some(headers)
}

/// One page of a list endpoint, a hundred to the page.
fn page_path(path: &str, page: usize) -> String {
    let joiner = if path.contains('?') { '&' } else { '?' };
    format!("{path}{joiner}per_page={LIST_PER_PAGE}&page={page}")
}

/// The page a `Link` header names as the last, as GitHub writes one:
/// `<…&page=2>; rel="next", <…&page=12>; rel="last"`.
fn last_page(link: &str) -> Option<usize> {
    link_page(link, "last")
}

fn link_page(link: &str, relation: &str) -> Option<usize> {
    link.split(',').find_map(|part| {
        let (target, params) = part.split_once(';')?;
        let last = params
            .split(';')
            .any(|param| param.trim().replace(' ', "") == format!("rel=\"{relation}\""));
        if !last {
            return None;
        }
        let url = target.trim().strip_prefix('<')?.strip_suffix('>')?;
        let (_, query) = url.split_once('?')?;
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix("page="))
            .and_then(|page| page.parse().ok())
    })
}

/// The page to read a list from for its `newest` pages after the first,
/// when its last page is `last`. Without a last page, every page after
/// the first is read.
fn newest_pages_from(last: Option<usize>, newest: usize) -> usize {
    last.map_or(2, |last| (last + 1).saturating_sub(newest).max(2))
}

/// Build a notification endpoint from the numeric ID GitHub supplied.
fn notification_thread_path(thread_id: &str, suffix: &str) -> Result<String, Error> {
    if thread_id.is_empty() || !thread_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::Decode(format!(
            "notification thread id is not numeric: {thread_id}"
        )));
    }
    Ok(format!("/notifications/threads/{thread_id}{suffix}"))
}

/// GitHub serves avatars at whatever size `s` asks for. Asking for 64 keeps a
/// 20pt circle crisp on a retina display without pulling the full image.
fn with_size_param(url: &str, size: u32) -> String {
    if url.contains('?') {
        format!("{url}&s={size}")
    } else {
        format!("{url}?s={size}")
    }
}

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name)?.to_str().ok().map(str::to_string)
}

/// The query without its `sort:` qualifier, and the sort and order it
/// asked for. The API reads the order from parameters, not the query;
/// without a qualifier, or with one it does not know, it is most recently
/// updated first.
fn search_sort(query: &str) -> (String, &'static str, &'static str) {
    let mut sort = ("updated", "desc");
    let mut quoted = false;
    let mut escaped = false;
    let rest: Vec<&str> = query
        .split(|ch: char| {
            if escaped {
                escaped = false;
            } else if ch == '\\' && quoted {
                escaped = true;
            } else if ch == '"' {
                quoted = !quoted;
            }
            ch.is_whitespace() && !quoted
        })
        .filter(|word| !word.is_empty())
        .filter(|term| {
            let Some(value) = term.strip_prefix("sort:") else {
                return true;
            };
            let (field, order) = value.rsplit_once('-').unwrap_or((value, "desc"));
            let field = match field {
                "updated" => "updated",
                "created" => "created",
                "comments" => "comments",
                _ => return false,
            };
            let order = if order == "asc" { "asc" } else { "desc" };
            sort = (field, order);
            false
        })
        .collect();
    (rest.join(" "), sort.0, sort.1)
}

fn rate_limit_deadline(reset_epoch: Option<i64>, retry_after_secs: Option<u64>) -> i64 {
    let now = Timestamp::now().as_second();
    if let Some(seconds) = retry_after_secs {
        let seconds = i64::try_from(seconds.max(1)).unwrap_or(i64::MAX);
        return now.saturating_add(seconds);
    }
    reset_epoch
        .filter(|reset| *reset > now)
        .unwrap_or_else(|| now.saturating_add(60))
}

fn classify(
    status: StatusCode,
    rate_remaining: Option<i64>,
    rate_reset: Option<i64>,
    retry_after_secs: Option<u64>,
    body: String,
) -> Error {
    if status == StatusCode::UNAUTHORIZED {
        return Error::Unauthorized;
    }
    if is_rate_limited(status, rate_remaining, retry_after_secs, &body) {
        return Error::RateLimited {
            reset_epoch: rate_reset,
            retry_after_secs,
        };
    }
    Error::Status {
        status: status.as_u16(),
        body: body.chars().take(300).collect(),
    }
}

fn map_http_error(error: HttpError) -> Error {
    match error {
        HttpError::Unconfigured { .. } => Error::Unconfigured,
        HttpError::Unauthorized { .. } => Error::Unauthorized,
        HttpError::AccessExpired {
            host, remediation, ..
        } => Error::AccessExpired { host, remediation },
        HttpError::RateLimited {
            reset_epoch,
            retry_after_secs,
            ..
        } => Error::RateLimited {
            reset_epoch,
            retry_after_secs,
        },
        HttpError::Forbidden(body) => Error::Status { status: 403, body },
        HttpError::NotFound(body) => Error::Status { status: 404, body },
        HttpError::Conflict(body) => Error::Status { status: 409, body },
        HttpError::Status { status, body } => Error::Status { status, body },
        HttpError::InvalidRequest(msg) => Error::InvalidRequest(msg),
        HttpError::Decode(msg) => Error::Decode(msg),
        HttpError::Network(msg) | HttpError::IncompleteResponse(msg) => Error::Network(msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enterprise_defaults_use_the_enterprise_rest_and_graphql_endpoints() {
        let config = perch_core::Config::parse(
            r#"
            [forge.providers.work]
            kind = "github"
            host = "ghe.example:9443"
        "#,
        )
        .unwrap()
        .forge_by_id("work")
        .unwrap();
        let github = GitHub::from_config(&config).unwrap();
        assert_eq!(
            github.rest_url("/user"),
            "https://ghe.example:9443/api/v3/user"
        );
        assert_eq!(
            github.rest_url("/api/v3/repositories/1/issues?page=2"),
            "https://ghe.example:9443/api/v3/repositories/1/issues?page=2"
        );
        assert_eq!(github.graphql_url, "https://ghe.example:9443/api/graphql");
    }

    #[test]
    fn a_sort_qualifier_becomes_the_search_s_parameters() {
        assert_eq!(
            search_sort("author:@me is:open archived:false"),
            (
                "author:@me is:open archived:false".to_string(),
                "updated",
                "desc"
            )
        );
        assert_eq!(
            search_sort("author:@me sort:created-asc is:open"),
            ("author:@me is:open".to_string(), "created", "asc")
        );
        assert_eq!(
            search_sort("repo:a/b sort:updated"),
            ("repo:a/b".to_string(), "updated", "desc")
        );
        assert_eq!(
            search_sort("repo:a/b sort:bogus-asc"),
            ("repo:a/b".to_string(), "updated", "desc")
        );
    }

    #[test]
    fn a_link_header_says_which_page_is_the_last() {
        let link = r#"<https://api.github.com/repositories/1/issues/7/timeline?per_page=100&page=2>; rel="next", <https://api.github.com/repositories/1/issues/7/timeline?per_page=100&page=25>; rel="last""#;
        assert_eq!(last_page(link), Some(25));
        let on_the_last = r#"<https://x/t?page=1&per_page=100>; rel="first", <https://x/t?page=24&per_page=100>; rel="prev""#;
        assert_eq!(last_page(on_the_last), None, "the last page names no last");
        assert_eq!(last_page(""), None);
        assert_eq!(last_page(r#"<https://x/t?per_page=100>; rel="last""#), None);
    }

    #[test]
    fn a_long_list_is_read_from_its_newest_pages() {
        // Nine newest pages of twenty-five are 17 to 25.
        assert_eq!(newest_pages_from(Some(25), 9), 17);
        // Ten pages in all are read whole after the first.
        assert_eq!(newest_pages_from(Some(10), 9), 2);
        assert_eq!(newest_pages_from(Some(3), 9), 2);
        assert_eq!(newest_pages_from(None, 9), 2);
        assert_eq!(newest_pages_from(Some(25), 1), 25);
    }

    #[test]
    fn avatar_urls_gain_a_size_parameter() {
        assert_eq!(
            with_size_param("https://x/a.png", 64),
            "https://x/a.png?s=64"
        );
        assert_eq!(
            with_size_param("https://x/a?v=4", 64),
            "https://x/a?v=4&s=64"
        );
    }

    #[test]
    fn unauthorized_is_distinct_from_rate_limiting() {
        assert!(matches!(
            classify(StatusCode::UNAUTHORIZED, None, None, None, String::new()),
            Error::Unauthorized
        ));
        assert!(matches!(
            classify(
                StatusCode::FORBIDDEN,
                Some(0),
                Some(123),
                None,
                String::new()
            ),
            Error::RateLimited {
                reset_epoch: Some(123),
                retry_after_secs: None
            }
        ));
        // A 403 that is not a rate limit stays a plain status error.
        assert!(matches!(
            classify(StatusCode::FORBIDDEN, Some(42), None, None, "no".into()),
            Error::Status { status: 403, .. }
        ));
    }

    #[test]
    fn a_403_that_names_the_rate_limit_is_rate_limited_whatever_remains() {
        let body = r#"{"message":"You have exceeded a secondary rate limit."}"#.to_string();
        assert!(matches!(
            classify(StatusCode::FORBIDDEN, Some(42), Some(9), Some(120), body),
            Error::RateLimited {
                reset_epoch: Some(9),
                retry_after_secs: Some(120)
            }
        ));
    }

    #[test]
    fn a_query_asks_its_cost_and_a_mutation_does_not() {
        let query = serde_json::json!({
            "query": "\nquery Q($a: Int!) {\n  repository { id }\n}\nfragment F on X { id }",
            "variables": { "a": 1 },
        });
        let asked = asking_cost(&query);
        assert_eq!(
            asked["query"],
            "\nquery Q($a: Int!) { perch_cost: rateLimit { cost }\n  repository { id }\n}\nfragment F on X { id }"
        );
        assert_eq!(asked["variables"], query["variables"]);

        let mutation = serde_json::json!({ "query": "mutation($s: ID!) { addReaction { id } }" });
        assert!(matches!(asking_cost(&mutation), Cow::Borrowed(_)));
    }

    #[test]
    fn a_graphql_answer_says_what_it_cost() {
        assert_eq!(
            graphql_cost(r#"{"data":{"r0":{},"perch_cost":{"cost":3}}}"#),
            Some(3)
        );
        assert_eq!(graphql_cost(r#"{"data":{"r0":{}}}"#), None);
        assert_eq!(graphql_cost(r#"{"errors":[]}"#), None);
    }

    #[tokio::test]
    async fn retry_after_sets_a_fail_fast_shared_gate_and_wins_over_reset() {
        let gh = GitHub::new("token").unwrap();
        let before = Timestamp::now().as_second();
        gh.remember_rate_limit(&Error::RateLimited {
            reset_epoch: Some(before + 60),
            retry_after_secs: Some(3_600),
        });
        assert!(gh.rate_limit_until.load(Ordering::SeqCst) >= before + 3_600);
        assert!(matches!(
            gh.check_rate_limit(),
            Err(Error::RateLimited {
                reset_epoch: Some(reset),
                retry_after_secs: None
            }) if reset >= before + 3_600
        ));
    }

    #[tokio::test]
    async fn a_stalled_api_socket_times_out_instead_of_hanging() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Accept connections and keep them open without replying, simulating a
        // silent/blackholed TCP socket.
        let _server = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });
        let timeout = Duration::from_millis(100);
        let mut gh = GitHub::with_base_uri("token", &format!("http://{addr}")).unwrap();
        gh.request_timeout = timeout;
        let result = tokio::time::timeout(Duration::from_secs(5), gh.list_threads_if_changed(None))
            .await
            .expect("list_threads_if_changed should fail on socket timeout rather than hang");
        assert!(matches!(result, Err(Error::Network(_))), "{result:?}");
    }

    #[test]
    fn github_repo_guards_against_local_and_cross_account_host_mismatches() {
        let public = GitHub::new("token").unwrap();
        let ghe_cfg = perch_core::Config::parse(
            r#"
            [forge.providers.work]
            kind = "github"
            host = "GHE.Example"
        "#,
        )
        .unwrap()
        .forge_by_id("work")
        .unwrap();
        let enterprise = GitHub::from_config(&ghe_cfg).unwrap();

        let gh_key = perch_core::RepoKey::github("Org/Repo").unwrap();
        let gh_local_org = perch_core::RepoKey::github("local/Notes").unwrap();
        let ghe_key = perch_core::RepoKey::new("ghe.example", "Team/App").unwrap();
        let ghe_nested = perch_core::RepoKey::new("ghe.example", "Team/Sub/App").unwrap();
        let local_key = perch_core::RepoKey::local("Notes").unwrap();

        for path in ["%2e%2e/repo", "owner/%252e%252e"] {
            assert!(public
                .github_repo(&perch_core::RepoKey::github(path).unwrap())
                .is_err());
        }

        // Matching hosts succeed and preserve path casing.
        let validated = public.github_repo(&gh_key).unwrap();
        assert_eq!(validated.slug(), "Org/Repo");
        assert_eq!(validated.parts(), ("Org", "Repo"));
        assert_eq!(
            public.github_repo(&gh_local_org).unwrap().slug(),
            "local/Notes"
        );
        assert_eq!(enterprise.github_repo(&ghe_key).unwrap().slug(), "Team/App");

        // Local repositories and host mismatches are rejected.
        assert!(matches!(
            public.github_repo(&local_key),
            Err(Error::InvalidRequest(_))
        ));
        assert!(matches!(
            enterprise.github_repo(&local_key),
            Err(Error::InvalidRequest(_))
        ));
        assert!(matches!(
            public.github_repo(&ghe_key),
            Err(Error::InvalidRequest(_))
        ));
        assert!(matches!(
            enterprise.github_repo(&gh_key),
            Err(Error::InvalidRequest(_))
        ));
        // Nested (>2 segment) paths are rejected on GitHub Enterprise.
        assert!(matches!(
            enterprise.github_repo(&ghe_nested),
            Err(Error::InvalidRequest(_))
        ));
    }

    #[tokio::test]
    async fn merge_base_reads_compare_commit_and_maps_404_to_none() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let base = "a".repeat(40);
        let head = "b".repeat(40);
        let missing = "c".repeat(40);
        let expected_mb = "d".repeat(40);
        let expected_path =
            format!("/repos/acme/widgets/compare/{base}...{head}?per_page=1&page=2");
        let missing_path =
            format!("/repos/acme/widgets/compare/{missing}...{head}?per_page=1&page=2");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mb_reply = expected_mb.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap();
                let (status, body) = if path == expected_path {
                    (
                        "200 OK",
                        serde_json::json!({ "merge_base_commit": { "sha": mb_reply } }).to_string(),
                    )
                } else if path == missing_path {
                    ("404 Not Found", r#"{"message":"Not Found"}"#.to_string())
                } else {
                    panic!("unexpected path: {path}");
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let gh = GitHub::with_base_uri("token", &format!("http://{addr}")).unwrap();
        let repo = perch_core::RepoKey::github("acme/widgets").unwrap();

        assert_eq!(
            gh.merge_base(&repo, &base, &head).await.unwrap(),
            Some(expected_mb)
        );
        assert_eq!(gh.merge_base(&repo, &missing, &head).await.unwrap(), None);
        assert!(matches!(
            gh.merge_base(&repo, "not-a-sha", &head).await,
            Err(Error::InvalidRequest(_))
        ));
        server.await.unwrap();
    }
}
