//! GitLab.com and self-hosted GitLab implementation of `perch-forge`.
//!
//! Uses GitLab REST API v4 over `HttpClient`, supporting arbitrary nested
//! subgroups, SSH or HTTPS git transport, `glab`/PAT/env credentials, and
//! non-interactive corporate reverse-proxy access headers (such as Cloudflare
//! Access).

mod browse;
mod discussion;
mod history;
mod lifecycle;
mod metadata;
mod notifications;
pub use notifications::valid_notification_id;
mod position;
pub mod types;
pub mod url;

#[cfg(test)]
mod capability_snapshot;

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use base64::Engine;
use http::Method;
use perch_core::{
    ChangeRefSpec, Checks, CommentRef, Discussion, ForgeConfig, ForgeId, ForgeKind, GitProtocol,
    Issue, IssueCloseReason, IssueRights, ItemKind, MentionableUser, MergeResult, Profile,
    PullEvent, PullRequest, PullRequestOverview, ReactionKind, Reactions, RemoteId, RepoKey,
    Review, SubjectKey, ThreadRef,
};
use perch_forge::{
    AssigneeForge, AuthScheme, BoxFuture, BrowsePage, BrowseQuery, ChangeStateAction,
    ChangeStateFeatures, ChangeStateForge, CiForge, Conditional, CoreFeatures, CreateChangeRequest,
    CreateIssueRequest, FilterState, Forge, ForgeError, HttpClient, InlineCommentDraft,
    Involvement, IssueFeatures, IssueForge, MergeBaseForge, MergeFeatures, MergeForge,
    MergeOptions, NotificationForge, NotificationPoll, ParsedForgeUrl, PostedComment,
    ReactionForge, RemoteFileForge, RepositoryMetaForge, ReviewFeatures, ReviewSubmission,
    ReviewerForge, SubmittedReview, ThreadResolutionForge, ViewerIdentity, WebUrlTarget,
};

use crate::types::{
    build_checks, build_discussion, build_overview, build_reactions, reaction_to_gitlab_emoji,
    GitLabApprovals, GitLabAwardEmoji, GitLabDescription, GitLabDiscussion, GitLabIssue, GitLabJob,
    GitLabMergeRequest, GitLabPipeline, GitLabRepoFile, GitLabReviewer, GitLabTodo, GitLabUser,
};
use crate::url::{encode_file_path, encode_project_path};

const MR_TEMPLATES: &[&str] = &[
    ".gitlab/merge_request_templates/Default.md",
    ".gitlab/merge_request_templates/default.md",
];
const ISSUE_TEMPLATES: &[&str] = &[".gitlab/issue_templates/Default.md"];

const REQUEST_CHANGES_UNPROBED: u8 = 0;
const REQUEST_CHANGES_SUPPORTED: u8 = 1;
const REQUEST_CHANGES_UNSUPPORTED: u8 = 2;

/// GitLab (Cloud or self-hosted) provider implementing `perch_forge::Forge`.
pub struct GitLabForge {
    id: ForgeId,
    urls: url::GitLabUrls,
    api_base: String,
    http: HttpClient,
    graphql: String,
    mention_searches: browse::MentionSearches,
    server_version: tokio::sync::OnceCell<(u32, u32)>,
    cached_viewer:
        tokio::sync::Mutex<Option<(Option<perch_forge::CredentialVersion>, ViewerIdentity)>>,
    probed_request_changes: AtomicU8,
    probed_request_changes_version:
        std::sync::Mutex<Option<Option<perch_forge::CredentialVersion>>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ReadValidator {
    revision: Option<perch_forge::CredentialVersion>,
    value: String,
}

fn entity_tag(value: &str) -> bool {
    let value = value.strip_prefix("W/").unwrap_or(value);
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .is_some_and(|inner| {
            inner
                .bytes()
                .all(|byte| byte == b'!' || (b'#'..=b'~').contains(&byte))
        })
}

impl GitLabForge {
    pub fn from_config(config: &ForgeConfig) -> Result<Self, ForgeError> {
        if config.connection.kind != ForgeKind::GitLab
            || config
                .connection
                .host
                .eq_ignore_ascii_case(perch_core::id::LOCAL_HOST)
        {
            return Err(ForgeError::InvalidRequest(
                "expected a remote GitLab provider".into(),
            ));
        }
        let urls = url::GitLabUrls::new(
            &config.connection.host,
            config.connection.web_base_path.as_deref(),
            config.connection.ssh_user.as_deref(),
            config.connection.ssh_port,
        )
        .ok_or_else(|| {
            ForgeError::InvalidRequest("invalid GitLab web or SSH configuration".into())
        })?;
        let urls = urls.with_plain_http(config.connection.uses_plain_http());
        let api_base = config
            .connection
            .api_url
            .as_deref()
            .map(|u| u.trim_end_matches('/').to_string())
            .unwrap_or_else(|| format!("{}/api/v4", urls.web_base()));
        let auth = AuthScheme::Custom(std::sync::Arc::new(|token| {
            if token.starts_with("glpat-") {
                (http::HeaderName::from_static("private-token"), token.into())
            } else {
                (http::header::AUTHORIZATION, format!("Bearer {token}"))
            }
        }));
        let graphql = config.connection.graphql_url.clone().unwrap_or_else(|| {
            match api_base.strip_suffix("/api/v4") {
                Some(base) => format!("{base}/api/graphql"),
                None => format!("{}/api/graphql", urls.web_base()),
            }
        });
        let http = HttpClient::new(config, auth, &[&urls.web_base(), &api_base, &graphql])?
            .restrict_to_base_paths();
        let http = if config.connection.ambient_discovery {
            http.require_auth()
        } else {
            http
        };
        Ok(Self {
            id: config.id.clone(),
            urls,
            api_base,
            http,
            graphql,
            mention_searches: Default::default(),
            server_version: Default::default(),
            cached_viewer: Default::default(),
            probed_request_changes: AtomicU8::new(REQUEST_CHANGES_UNPROBED),
            probed_request_changes_version: Default::default(),
        })
    }

    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.http = self.http.with_command_timeout(timeout);
        self
    }

    /// A fork's numeric project id cannot be used as its clone or account path.
    async fn pull_from_mr(
        &self,
        repo: &RepoKey,
        mr: GitLabMergeRequest,
    ) -> Result<PullRequest, ForgeError> {
        let head_repo = match mr.source_project_id {
            Some(source) if Some(source) == mr.target_project_id => Some(repo.clone()),
            Some(source) => {
                // Ask the target MR for the source identity. A direct GET of the
                // numeric source project could use this account for another
                // account's repository on the same GitLab instance.
                let query = "query PerchMergeSource($path:ID!, $iid:String!) {
                    project(fullPath:$path) { mergeRequest(iid:$iid) { sourceProject { id fullPath } } }
                }";
                let result = self
                    .graphql(
                        query,
                        serde_json::json!({
                            "path":repo.path(), "iid":mr.iid.to_string(),
                        }),
                        None,
                    )
                    .await;
                match result {
                    Ok(data) => {
                        let project = &data["project"]["mergeRequest"]["sourceProject"];
                        if project.is_null() {
                            None
                        } else {
                            let id = project["id"]
                                .as_str()
                                .and_then(|id| id.strip_prefix("gid://gitlab/Project/"))
                                .and_then(|id| id.parse::<u64>().ok());
                            if id != Some(source) {
                                return Err(ForgeError::Conflict(
                                    "GitLab merge request source changed".into(),
                                ));
                            }
                            let path = project["fullPath"].as_str().ok_or_else(|| {
                                ForgeError::Decode(
                                    "GitLab source project has no repository path".into(),
                                )
                            })?;
                            Some(
                                RepoKey::new(repo.host(), path)
                                    .map_err(|e| ForgeError::Decode(e.to_string()))?,
                            )
                        }
                    }
                    // The REST response already identifies the MR. Leave the source
                    // unavailable for checkout and writes until its identity is known.
                    Err(_) => None,
                }
            }
            None => None,
        };
        self.enrich_pull(mr.into_pull_request(repo, head_repo))
            .await
    }

    /// Multi-response reads represent one account. If either credential
    /// changes during the read, discard every response and start again.
    async fn consistent_read<T, F, Fut>(&self, mut read: F) -> Result<T, ForgeError>
    where
        F: FnMut(bool) -> Fut,
        Fut: std::future::Future<Output = Result<T, ForgeError>>,
    {
        for retry in [false, true] {
            let version = self.credential_version();
            let result = read(retry).await;
            if version == self.credential_version()
                || matches!(
                    result,
                    Err(ForgeError::Unauthorized { .. }
                        | ForgeError::AccessExpired { .. }
                        | ForgeError::RateLimited { .. })
                )
            {
                return result;
            }
        }
        Err(ForgeError::Conflict(
            "GitLab credentials changed during the read".into(),
        ))
    }

    async fn conditional_read<T, F, Fut>(
        &self,
        previous: Option<&str>,
        read: F,
    ) -> Result<Conditional<T>, ForgeError>
    where
        F: Fn(Option<String>) -> Fut,
        Fut: std::future::Future<Output = Result<Conditional<T>, ForgeError>>,
    {
        let previous = previous.and_then(|v| serde_json::from_str::<ReadValidator>(v).ok());
        self.consistent_read(|retry| {
            let revision = self.credential_version();
            let validator = previous
                .as_ref()
                .filter(|v| !retry && v.revision == revision)
                .map(|v| v.value.clone());
            let future = read(validator);
            async move {
                match future.await? {
                    Conditional::Changed {
                        value,
                        validator: Some(value_tag),
                    } => {
                        let tag = serde_json::to_string(&ReadValidator {
                            revision,
                            value: value_tag,
                        })
                        .map_err(|e| ForgeError::Decode(e.to_string()))?;
                        Ok(Conditional::Changed {
                            value,
                            validator: Some(tag),
                        })
                    }
                    other => Ok(other),
                }
            }
        })
        .await
    }

    fn validate_repo(&self, repo: &RepoKey) -> Result<(), ForgeError> {
        if repo.host() != self.host() {
            return Err(ForgeError::InvalidRequest(format!(
                "repository {repo} is outside GitLab provider {}",
                self.id
            )));
        }
        Ok(())
    }

    fn project_url(&self, repo: &RepoKey, suffix: &str) -> Result<String, ForgeError> {
        self.validate_repo(repo)?;
        let encoded = encode_project_path(repo.path());
        Ok(format!("{}/projects/{encoded}{suffix}", self.api_base))
    }

    async fn fetch_mr_raw(&self, key: &SubjectKey) -> Result<GitLabMergeRequest, ForgeError> {
        let url = self.project_url(&key.repo, &format!("/merge_requests/{}", key.number))?;
        self.http.get_json(&url).await.map_err(Into::into)
    }

    async fn page<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        number: u64,
    ) -> Result<(Vec<T>, Option<u64>), ForgeError> {
        let (values, next) = self.page_size(url, number, 100).await?;
        if next.is_some_and(|page| page > 100) {
            return Err(ForgeError::Decode(
                "GitLab pagination exceeds the 100-page limit".into(),
            ));
        }
        Ok((values, next))
    }

    async fn page_size<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        number: u64,
        size: u32,
    ) -> Result<(Vec<T>, Option<u64>), ForgeError> {
        let separator = if url.contains('?') { '&' } else { '?' };
        let url = format!("{url}{separator}per_page={size}&page={number}");
        let response = self.http.send(Method::GET, &url, None, &[]).await?;
        let values: Vec<T> = serde_json::from_slice(&response.body)
            .map_err(|e| ForgeError::Decode(e.to_string()))?;
        if values.is_empty() {
            return Ok((values, None));
        }
        let next = response
            .headers
            .get("x-next-page")
            .map(|h| h.to_str())
            .transpose()
            .map_err(|_| ForgeError::Decode("invalid GitLab x-next-page".into()))?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.parse::<u64>()
                    .ok()
                    .filter(|n| *n > number)
                    .ok_or_else(|| ForgeError::Decode("invalid GitLab x-next-page".into()))
            })
            .transpose()?;
        Ok((values, next))
    }

    async fn all_pages<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
    ) -> Result<Vec<T>, ForgeError> {
        let mut values = Vec::new();
        let mut page = Some(1);
        while let Some(number) = page {
            let (batch, next) = self.page(url, number).await?;
            values.extend(batch);
            page = next;
        }
        Ok(values)
    }

    async fn pipeline_for_head(
        &self,
        key: &SubjectKey,
        head_sha: &str,
    ) -> Result<Option<GitLabPipeline>, ForgeError> {
        if head_sha.is_empty() {
            self.validate_repo(&key.repo)?;
            return Ok(None);
        }
        let url = self.project_url(
            &key.repo,
            &format!("/merge_requests/{}/pipelines", key.number),
        )?;
        let mut page = Some(1);
        while let Some(number) = page {
            let (pipelines, next) = self.page::<GitLabPipeline>(&url, number).await?;
            if number == 1
                && !pipelines
                    .first()
                    .and_then(|p| p.sha.as_deref())
                    .is_some_and(|s| s.eq_ignore_ascii_case(head_sha))
            {
                if let Some(pipeline) = self.merged_pipeline(key, head_sha).await? {
                    return Ok(Some(pipeline));
                }
            }
            if let Some(pipeline) = pipelines.into_iter().find(|p| {
                p.sha
                    .as_ref()
                    .is_some_and(|sha| sha.eq_ignore_ascii_case(head_sha))
            }) {
                return Ok(Some(pipeline));
            }
            page = next;
        }
        Ok(None)
    }

    /// Merged-results and merge-train pipelines run on a synthetic commit in
    /// the target project. The MR may have advanced since that commit was built.
    async fn merged_pipeline(
        &self,
        key: &SubjectKey,
        head: &str,
    ) -> Result<Option<GitLabPipeline>, ForgeError> {
        #[derive(serde::Deserialize)]
        struct Current {
            sha: Option<String>,
            head_pipeline: Option<GitLabPipeline>,
        }
        let current = match self.http.get_json::<Current>(&self.mr_url(key)?).await {
            Ok(mr) => mr,
            Err(perch_forge::HttpError::Forbidden(_) | perch_forge::HttpError::NotFound(_)) => {
                return Ok(None)
            }
            Err(e) => return Err(e.into()),
        };
        if !current
            .sha
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(head))
        {
            return Ok(None);
        }
        let Some(pipeline) = current.head_pipeline else {
            return Ok(None);
        };
        let Some(sha) = pipeline.sha.as_deref() else {
            return Ok(None);
        };
        if sha.eq_ignore_ascii_case(head) {
            return Ok(Some(pipeline));
        }
        let project = pipeline
            .project_id
            .map(|p| p.to_string())
            .unwrap_or_else(|| encode_project_path(key.repo.path()));
        let url = format!(
            "{}/projects/{project}/repository/commits/{}",
            self.api_base,
            encode_project_path(sha)
        );
        #[derive(serde::Deserialize)]
        struct Parents {
            parent_ids: Vec<String>,
        }
        let parents = match self.http.get_json::<Parents>(&url).await {
            Ok(commit) => commit.parent_ids,
            Err(perch_forge::HttpError::Forbidden(_) | perch_forge::HttpError::NotFound(_)) => {
                return Ok(None)
            }
            Err(e) => return Err(e.into()),
        };
        Ok(
            (parents.len() >= 2 && parents.iter().any(|p| p.eq_ignore_ascii_case(head)))
                .then_some(pipeline),
        )
    }

    async fn server_version(&self) -> Result<(u32, u32), ForgeError> {
        #[derive(serde::Deserialize)]
        struct Version {
            version: String,
        }
        self.server_version
            .get_or_try_init(|| async {
                let response: Version = self
                    .http
                    .get_json(&format!("{}/version", self.api_base))
                    .await?;
                let mut components = response.version.split('.');
                let mut number = || {
                    components
                        .next()
                        .and_then(|s| s.parse::<u32>().ok())
                        .ok_or_else(|| ForgeError::Decode("invalid GitLab version".into()))
                };
                Ok((number()?, number()?))
            })
            .await
            .copied()
    }

    async fn statuses_are_scoped(&self, base: &str, sha: &str, id: u64) -> bool {
        if self.server_version().await.is_ok_and(|v| v >= (17, 9)) {
            return true;
        }
        // Older servers ignore pipeline_id and return no provenance in some
        // status rows. A single pipeline for this exact revision is unambiguous.
        let url = format!("{base}/pipelines?sha={}", encode_project_path(sha));
        matches!(self.page::<GitLabPipeline>(&url, 1).await, Ok((rows, None)) if rows.len()==1 && rows[0].id==id && rows[0].sha.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(sha)))
    }

    async fn checks_once(&self, key: &SubjectKey, head_sha: &str) -> Result<Checks, ForgeError> {
        let pipeline = self.pipeline_for_head(key, head_sha).await?;
        if head_sha.is_empty() {
            return Ok(build_checks(None, Vec::new()));
        }
        // The pipeline and its jobs may belong to the source fork.
        let project = pipeline
            .as_ref()
            .and_then(|p| p.project_id)
            .map(|id| id.to_string())
            .unwrap_or_else(|| encode_project_path(key.repo.path()));
        let base = format!("{}/projects/{project}", self.api_base);
        let pipeline_id = pipeline.as_ref().map(|p| p.id);
        let status_sha = pipeline
            .as_ref()
            .and_then(|p| p.sha.clone())
            .unwrap_or_else(|| head_sha.to_owned());
        let mut statuses_url = format!(
            "{base}/repository/commits/{}/statuses",
            encode_project_path(&status_sha)
        );
        if let Some(id) = pipeline_id {
            statuses_url.push_str(&format!("?pipeline_id={id}"));
        }
        let (jobs, statuses) = tokio::join!(
            async {
                let Some(ref p) = pipeline else {
                    return Ok::<_, ForgeError>(Vec::new());
                };
                let url = format!("{base}/pipelines/{}", p.id);
                let jobs_url = format!("{url}/jobs");
                let bridges_url = format!("{url}/bridges");
                let (mut jobs, bridges) = tokio::try_join!(
                    self.all_pages::<GitLabJob>(&jobs_url),
                    self.all_pages::<GitLabJob>(&bridges_url),
                )?;
                jobs.extend(bridges);
                Ok(jobs)
            },
            self.all_pages::<metadata::CommitStatus>(&statuses_url)
        );
        let jobs = jobs?;
        let ids = jobs.iter().filter_map(|job| job.id).collect();
        let mut checks = build_checks(pipeline, jobs);
        match statuses {
            Ok(mut rows) => {
                if let Some(id) = pipeline_id {
                    if rows.iter().any(|s| s.pipeline_id.is_none())
                        && !self.statuses_are_scoped(&base, &status_sha, id).await
                    {
                        rows.retain(|s| s.pipeline_id == Some(id));
                    }
                }
                metadata::add_statuses(&mut checks, rows, pipeline_id, &status_sha, ids);
            }
            Err(ForgeError::NotFound(_) | ForgeError::Forbidden(_)) => {}
            Err(error) => return Err(error),
        }
        Ok(checks)
    }
}

impl Forge for GitLabForge {
    fn id(&self) -> &ForgeId {
        &self.id
    }

    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn host(&self) -> &str {
        self.urls.host()
    }

    fn core_features(&self) -> CoreFeatures {
        CoreFeatures {
            browse_involvement: true,
            browse_mentions: true,
            browse_assigned: true,
            browse_text: true,
            browse_all_repos: true,
            cross_repo_change_request: true,
            // Target-project permissions govern a fork's merge request, so
            // its author may not be able to update it.
            author_can_update_change: false,
            inline_multiline_comments: true,
            suggestions: true,
            edit_description: true,
            edit_comments: true,
            delete_comments: true,
            review: ReviewFeatures {
                approve: true,
                // Assumed until `probe_capabilities` finds a GraphQL schema
                // without `mergeRequestRequestChanges`, as older releases have.
                request_changes: self.probed_request_changes.load(Ordering::Acquire)
                    != REQUEST_CHANGES_UNSUPPORTED,
                batch: true,
            },
        }
    }

    fn parse_remote_url(&self, raw: &str) -> Option<RepoKey> {
        self.urls.parse_remote_url(raw)
    }

    fn clone_url(&self, repo: &RepoKey, protocol: GitProtocol) -> String {
        self.urls.clone_url(repo, protocol)
    }

    fn web_url(&self, target: &WebUrlTarget) -> String {
        self.urls.web_url(target)
    }

    fn parse_web_url(&self, raw: &str) -> Option<ParsedForgeUrl> {
        self.urls.parse_web_url(raw)
    }

    fn change_ref_spec(
        &self,
        number: u64,
        head_sha: &str,
    ) -> Result<ChangeRefSpec, perch_core::ChangeRefError> {
        ChangeRefSpec::gitlab(number, head_sha)
    }

    fn template_paths(&self, kind: ItemKind) -> &'static [&'static str] {
        match kind {
            ItemKind::PullRequest => MR_TEMPLATES,
            ItemKind::Issue => ISSUE_TEMPLATES,
        }
    }

    fn git_credential_username(&self) -> Option<std::borrow::Cow<'_, str>> {
        Some("oauth2".into())
    }

    fn git_http_credentials(
        &self,
    ) -> BoxFuture<'_, Result<perch_forge::ResolvedCredentials, ForgeError>> {
        Box::pin(async { Ok(self.http.resolve_credentials().await?) })
    }

    fn credential_version(&self) -> Option<perch_forge::CredentialVersion> {
        self.http.credential_version()
    }

    fn credential_source(&self) -> Option<String> {
        self.http.credential_source()
    }

    fn viewer(&self) -> BoxFuture<'_, Result<ViewerIdentity, ForgeError>> {
        Box::pin(async move {
            let user: GitLabUser = self
                .http
                .get_json(&format!("{}/user", self.api_base))
                .await?;
            if user.username.is_empty() {
                return Err(ForgeError::Decode("GitLab viewer has no login".into()));
            }
            Ok(ViewerIdentity {
                bitbucket_account: None,
                login: user.username,
                name: user.name,
                avatar_url: user.avatar_url,
            })
        })
    }

    fn probe_capabilities(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let revision = self.credential_version();
            if self.probed_request_changes.load(Ordering::Acquire) != REQUEST_CHANGES_UNPROBED
                && *self
                    .probed_request_changes_version
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    == Some(revision)
            {
                return;
            }
            let query =
                "query PerchCapabilities { __type(name: \"Mutation\") { fields { name } } }";
            let Ok(data) = self
                .graphql(query, serde_json::Value::Object(Default::default()), None)
                .await
            else {
                return;
            };
            let Some(fields) = data["__type"]["fields"].as_array() else {
                return;
            };
            let state = if fields
                .iter()
                .any(|f| f["name"].as_str() == Some("mergeRequestRequestChanges"))
            {
                REQUEST_CHANGES_SUPPORTED
            } else {
                REQUEST_CHANGES_UNSUPPORTED
            };
            if self.credential_version() == revision {
                self.probed_request_changes.store(state, Ordering::Release);
                *self
                    .probed_request_changes_version
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(revision);
            }
        })
    }

    fn link_preview<'a>(
        &'a self,
        target: &'a perch_forge::preview::Target,
    ) -> BoxFuture<'a, Result<Option<perch_forge::preview::Preview>, ForgeError>> {
        use perch_forge::preview::{excerpt, Preview, Target, EXCERPT_CHARS};
        Box::pin(async move {
            let repo = target.repo();
            self.validate_repo(repo)?;
            let found = async {
                match target {
                    Target::ChangeRequest { number, .. } => {
                        let mut mr = self
                            .fetch_mr_raw(&SubjectKey::new(
                                repo.clone(),
                                ItemKind::PullRequest,
                                *number,
                            ))
                            .await?;
                        let created_at = mr.created_at.as_ref().and_then(|s| s.parse().ok());
                        let comments = mr.user_notes_count;
                        let description = mr.description.take().unwrap_or_default();
                        let pull = mr.into_pull_request(repo, None);
                        Ok(Some(Preview::pull_request(
                            pull,
                            &description,
                            created_at,
                            comments,
                        )))
                    }
                    Target::Subject { number, .. } => {
                        let url = self.project_url(repo, &format!("/issues/{number}"))?;
                        let row: GitLabIssue = self.http.get_json(&url).await?;
                        let closed_at = types::parse_ts(row.closed_at.as_deref());
                        let issue = row.into_issue(repo);
                        Ok(Some(Preview::Issue {
                            repo: repo.to_string(),
                            number: *number,
                            state: issue.subject_state(),
                            title: issue.title,
                            author_login: issue.author_login,
                            author_avatar_url: issue.author_avatar_url,
                            created_at: issue.created_at,
                            closed_at,
                            body_excerpt: excerpt(&issue.body, EXCERPT_CHARS),
                            labels: issue.labels,
                            comments: issue.comments,
                        }))
                    }
                    _ => self.preview_resource(target).await,
                }
            }
            .await;
            match found {
                Err(ForgeError::NotFound(_)) => Ok(None),
                result => result,
            }
        })
    }

    fn profile<'a>(&'a self, login: &'a str) -> BoxFuture<'a, Result<Option<Profile>, ForgeError>> {
        Box::pin(self.consistent_read(move |_| async move {
            let encoded =
                percent_encoding::utf8_percent_encode(login, percent_encoding::NON_ALPHANUMERIC);
            let users: Vec<GitLabUser> = self
                .http
                .get_json(&format!("{}/users?username={encoded}", self.api_base))
                .await?;
            let Some(mut user) = users
                .into_iter()
                .find(|u| u.username.eq_ignore_ascii_case(login))
            else {
                return Ok(None);
            };
            if let Some(id) = user.id {
                // The list endpoint returns the basic user, the ID endpoint the profile.
                match self
                    .http
                    .get_json(&format!("{}/users/{id}", self.api_base))
                    .await
                {
                    Ok(profile) => user = profile,
                    Err(
                        perch_forge::HttpError::NotFound(_) | perch_forge::HttpError::Forbidden(_),
                    ) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(Some(Profile::new(
                user.username,
                user.avatar_url.unwrap_or_default(),
                user.name,
                user.organization,
                user.location,
            )))
        }))
    }

    fn authenticates_media(&self, url: &str) -> bool {
        self.http.authenticates_media(url)
    }

    fn fetch_media<'a>(&'a self, media_url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, ForgeError>> {
        Box::pin(async move {
            self.http
                .fetch_media(media_url, perch_forge::MAX_MEDIA_BYTES)
                .await
                .map_err(Into::into)
        })
    }

    fn fetch_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<PullRequest, ForgeError>> {
        Box::pin(self.consistent_read(move |_| async move {
            let url = format!("{}?with_labels_details=true", self.mr_url(key)?);
            let mr = self.http.get_json(&url).await?;
            self.pull_from_mr(&key.repo, mr).await
        }))
    }

    fn fetch_change_request_conditional<'a>(
        &'a self,
        key: &'a SubjectKey,
        validator: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<PullRequest>, ForgeError>> {
        Box::pin(
            self.conditional_read(validator, move |owned_validator| async move {
                let validator = owned_validator.as_deref();
                let url = format!("{}?with_labels_details=true", self.mr_url(key)?);
                // The upstream ETag covers REST fields. Re-read auxiliary resources
                // periodically even if GitLab keeps returning the same ETag.
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let headers: Vec<_> = validator
                    .and_then(|v| v.strip_prefix("gl:mr-v3:"))
                    .and_then(|v| v.split_once(':'))
                    .and_then(|(at, tag)| {
                        let elapsed = now.checked_sub(at.parse().ok()?)?;
                        (elapsed < 60 && entity_tag(tag)).then_some(tag)
                    })
                    .map(|tag| ("If-None-Match", tag))
                    .into_iter()
                    .collect();
                let response = self.http.send(Method::GET, &url, None, &headers).await?;
                if response.status == http::StatusCode::NOT_MODIFIED && !headers.is_empty() {
                    return Ok(Conditional::Unchanged);
                }
                let mr: GitLabMergeRequest = serde_json::from_slice(&response.body)
                    .map_err(|e| ForgeError::Decode(e.to_string()))?;
                let etag = response
                    .headers
                    .get(http::header::ETAG)
                    .and_then(|h| h.to_str().ok())
                    .filter(|tag| entity_tag(tag))
                    .map(|tag| format!("gl:mr-v3:{now}:{tag}"));
                let value = self.pull_from_mr(&key.repo, mr).await?;
                if etag.is_some() {
                    Ok(Conditional::Changed {
                        value,
                        validator: etag,
                    })
                } else {
                    Conditional::from_snapshot(value, validator)
                }
            }),
        )
    }

    fn fetch_change_overview<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<PullRequestOverview, ForgeError>> {
        Box::pin(self.consistent_read(move |_| async move {
            let url = self.mr_url(key)?;
            let approvals_url = format!("{url}/approvals");
            let reviewers_url = format!("{url}/reviewers");
            let project_url = self.project_url(&key.repo, "")?;
            let (mr_checks, approvals, reviewers, can_update, project) = tokio::join!(
                async {
                    let mr = self.merge_status_for_overview(key).await?;
                    let head = mr
                        .sha
                        .as_deref()
                        .or_else(|| mr.diff_refs.as_ref().map(|r| r.head_sha.as_str()))
                        .unwrap_or("");
                    let checks = self.checks_once(key, head).await?;
                    Ok::<_, ForgeError>((mr, checks))
                },
                self.http
                    .get_json::<Option<GitLabApprovals>>(&approvals_url),
                self.all_pages::<GitLabReviewer>(&reviewers_url),
                self.can_update_change(key),
                self.http.get_json::<metadata::Project>(&project_url),
            );
            let (mr, checks) = mr_checks?;
            let approvals = match approvals.map_err(ForgeError::from) {
                Err(ForgeError::NotFound(_)) => None,
                result => result?,
            };
            let reviewers = match reviewers {
                Err(ForgeError::NotFound(_)) => Vec::new(),
                result => result?,
            };
            let mut overview =
                build_overview(&mr, approvals.as_ref(), &reviewers, checks, can_update?);
            match project {
                Ok(project) => project.configure_overview(&mut overview),
                Err(perch_forge::HttpError::NotFound(_) | perch_forge::HttpError::Forbidden(_)) => {
                }
                Err(error) => return Err(error.into()),
            }
            Ok(overview)
        }))
    }

    fn find_change_for_branch<'a>(
        &'a self,
        repo: &'a RepoKey,
        head_repo: &'a RepoKey,
        branch: &'a str,
        validator: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<Option<PullRequest>>, ForgeError>> {
        Box::pin(self.find_branch_change(repo, head_repo, branch, validator))
    }

    fn create_change_request(
        &self,
        req: CreateChangeRequest,
    ) -> BoxFuture<'_, Result<PullRequest, ForgeError>> {
        Box::pin(self.create_mr(req))
    }

    fn update_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
        body: &'a str,
    ) -> BoxFuture<'a, Result<perch_forge::UpdatedDescription, ForgeError>> {
        Box::pin(self.description(key, body, ItemKind::PullRequest))
    }

    fn fetch_discussion<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<Discussion, ForgeError>> {
        Box::pin(async move {
            match self.fetch_discussion_conditional(key, None).await? {
                Conditional::Changed { value, .. } => Ok(value),
                Conditional::Unchanged => Err(ForgeError::Decode(
                    "unexpected unconditional GitLab 304".into(),
                )),
            }
        })
    }

    fn fetch_discussion_conditional<'a>(
        &'a self,
        key: &'a SubjectKey,
        validator: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<Discussion>, ForgeError>> {
        Box::pin(
            self.conditional_read(validator, move |owned_validator| async move {
                let validator = owned_validator.as_deref();
                let kind = match key.kind {
                    ItemKind::Issue => "issues",
                    ItemKind::PullRequest => "merge_requests",
                };
                let url = self.project_url(&key.repo, &format!("/{kind}/{}", key.number))?;
                let discussions_url = format!("{url}/discussions");
                // GitLab gives the subject and each page independent ETags. A note
                // may change on any page, and an unchanged final page can gain a
                // successor. Read the complete page chain on every check.
                let previous = validator
                    .and_then(|v| v.strip_prefix("gl:discussion:"))
                    .and_then(|v| serde_json::from_str::<[String; 2]>(v).ok())
                    .filter(|[etag, _]| entity_tag(etag));
                let headers: Vec<_> = previous
                    .as_ref()
                    .map(|[subject_tag, _]| ("If-None-Match", subject_tag.as_str()))
                    .into_iter()
                    .collect();
                let (subject, notes, meta) = tokio::join!(
                    self.http.send(Method::GET, &url, None, &headers),
                    self.all_pages::<GitLabDiscussion>(&discussions_url),
                    self.metadata(key, true),
                );
                let mut subject = subject?;
                let notes = notes?;
                let meta = meta?;
                let previous_notes = previous.as_ref().map(|v| v[1].as_str());
                let notes_tag = match Conditional::from_snapshot((&notes, &meta), previous_notes)? {
                    Conditional::Unchanged if subject.status == http::StatusCode::NOT_MODIFIED => {
                        return Ok(Conditional::Unchanged);
                    }
                    Conditional::Unchanged => previous_notes.map(str::to_owned),
                    Conditional::Changed { validator, .. } => validator,
                };
                if subject.status == http::StatusCode::NOT_MODIFIED {
                    // A note changed. Reconstruct the complete discussion using
                    // the current subject body alongside the new notes.
                    subject = self.http.send(Method::GET, &url, None, &[]).await?;
                }
                let description: GitLabDescription = serde_json::from_slice(&subject.body)
                    .map_err(|e| ForgeError::Decode(e.to_string()))?;
                let value = build_discussion(key, description, notes, &meta);
                let etag = subject
                    .headers
                    .get(http::header::ETAG)
                    .and_then(|h| h.to_str().ok())
                    .filter(|tag| entity_tag(tag));
                if let (Some(etag), Some(notes_tag)) = (etag, notes_tag) {
                    let tokens = serde_json::to_string(&[etag, &notes_tag])
                        .map_err(|e| ForgeError::Decode(e.to_string()))?;
                    let next = format!("gl:discussion:{tokens}");
                    return Ok(if Some(next.as_str()) == validator {
                        Conditional::Unchanged
                    } else {
                        Conditional::Changed {
                            value,
                            validator: Some(next),
                        }
                    });
                }
                Conditional::from_snapshot(value, validator)
            }),
        )
    }

    fn fetch_timeline<'a>(
        &'a self,
        key: &'a SubjectKey,
        _reviews: &'a [Review],
    ) -> BoxFuture<'a, Result<Vec<PullEvent>, ForgeError>> {
        Box::pin(self.consistent_read(move |_| async move {
            let url = format!("{}/discussions", self.subject_url(key)?);
            let notes = self.all_pages::<GitLabDiscussion>(&url).await?;
            Ok(build_discussion(
                key,
                GitLabDescription {
                    iid: key.number,
                    description: None,
                    created_at: None,
                    web_url: String::new(),
                },
                notes,
                &Default::default(),
            )
            .events)
        }))
    }
    fn create_conversation_comment<'a>(
        &'a self,
        key: &'a SubjectKey,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(self.post_discussion(key, body, None))
    }
    fn create_inline_comment<'a>(
        &'a self,
        key: &'a SubjectKey,
        draft: InlineCommentDraft,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            let (positions, _) = self
                .positions(
                    key,
                    std::slice::from_ref(&draft),
                    &draft.anchor.commit_sha,
                    false,
                )
                .await?;
            self.post_discussion(key, &draft.body, positions.first())
                .await
        })
    }
    fn reply_to_discussion<'a>(
        &'a self,
        thread: &'a ThreadRef,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(self.reply(thread, body))
    }
    fn update_comment<'a>(
        &'a self,
        target: &'a CommentRef,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(self.edit(target, body))
    }
    fn delete_comment<'a>(
        &'a self,
        target: &'a CommentRef,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            let id = discussion::note_id(target)?.ok_or_else(|| {
                ForgeError::InvalidRequest("a GitLab description is not deleted".into())
            })?;
            let url = format!("{}/notes/{id}", self.subject_url(&target.subject)?);
            self.http.send(Method::DELETE, &url, None, &[]).await?;
            Ok(())
        })
    }
    fn submit_review<'a>(
        &'a self,
        key: &'a SubjectKey,
        review: ReviewSubmission,
    ) -> BoxFuture<'a, Result<SubmittedReview, ForgeError>> {
        Box::pin(self.review(key, review))
    }

    fn browse<'a>(
        &'a self,
        query: &'a BrowseQuery,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BrowsePage, ForgeError>> {
        Box::pin(self.search(query, cursor))
    }

    fn mentionable_users<'a>(
        &'a self,
        repo: &'a RepoKey,
        prefix: &'a str,
    ) -> BoxFuture<'a, Result<Vec<MentionableUser>, ForgeError>> {
        Box::pin(async move {
            let enc =
                percent_encoding::utf8_percent_encode(prefix, percent_encoding::NON_ALPHANUMERIC);
            let url = self.project_url(repo, &format!("/users?search={enc}&per_page=25"))?;
            let users: Vec<GitLabUser> = self.http.get_json(&url).await?;
            Ok(users
                .into_iter()
                .map(|u| MentionableUser {
                    mention_username: None,
                    bitbucket_account: None,
                    login: u.username,
                    name: u.name,
                    avatar_url: u.avatar_url.unwrap_or_default(),
                })
                .collect())
        })
    }

    fn participants(&self) -> Option<&dyn perch_forge::ParticipantForge> {
        Some(self)
    }

    fn history(&self) -> Option<&dyn perch_forge::HistoryForge> {
        Some(self)
    }

    fn notifications(&self) -> Option<&dyn NotificationForge> {
        Some(self)
    }
    fn issues(&self) -> Option<&dyn IssueForge> {
        Some(self)
    }
    fn ci(&self) -> Option<&dyn CiForge> {
        Some(self)
    }
    fn reactions(&self) -> Option<&dyn ReactionForge> {
        Some(self)
    }
    fn remote_files(&self) -> Option<&dyn RemoteFileForge> {
        Some(self)
    }
    fn merges(&self) -> Option<&dyn MergeForge> {
        Some(self)
    }
    fn reviewers(&self) -> Option<&dyn ReviewerForge> {
        Some(self)
    }
    fn assignees(&self) -> Option<&dyn AssigneeForge> {
        Some(self)
    }
    fn change_state(&self) -> Option<&dyn ChangeStateForge> {
        Some(self)
    }
    fn thread_resolution(&self) -> Option<&dyn ThreadResolutionForge> {
        Some(self)
    }
    fn repositories(&self) -> Option<&dyn RepositoryMetaForge> {
        Some(self)
    }
    fn merge_base(&self) -> Option<&dyn MergeBaseForge> {
        Some(self)
    }
}

impl RepositoryMetaForge for GitLabForge {
    fn fork_root<'a>(&'a self, repo: &'a RepoKey) -> BoxFuture<'a, Result<RepoKey, ForgeError>> {
        self.fork_root_within(repo, &|_| true)
    }

    fn fork_root_within<'a>(
        &'a self,
        repo: &'a RepoKey,
        owns: &'a (dyn Fn(&RepoKey) -> bool + Sync),
    ) -> BoxFuture<'a, Result<RepoKey, ForgeError>> {
        Box::pin(self.consistent_read(move |_| self.root_project(repo, owns)))
    }

    fn repository_size_kb<'a>(
        &'a self,
        repo: &'a RepoKey,
    ) -> BoxFuture<'a, Result<u64, ForgeError>> {
        Box::pin(self.repo_size(repo))
    }
}

impl MergeBaseForge for GitLabForge {
    fn merge_base<'a>(
        &'a self,
        repo: &'a RepoKey,
        base_sha: &'a str,
        head_sha: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ForgeError>> {
        Box::pin(self.repository_merge_base(repo, base_sha, head_sha))
    }
}

impl ChangeStateForge for GitLabForge {
    fn features(&self) -> ChangeStateFeatures {
        ChangeStateFeatures {
            close: true,
            reopen: true,
            draft: true,
        }
    }

    fn set_change_state<'a>(
        &'a self,
        key: &'a SubjectKey,
        action: ChangeStateAction,
    ) -> BoxFuture<'a, Result<Option<PullRequest>, ForgeError>> {
        Box::pin(async move {
            let event = match action {
                ChangeStateAction::Close => "close",
                ChangeStateAction::Reopen => "reopen",
            };
            let value = self
                .http
                .put_json(
                    &self.mr_url(key)?,
                    &serde_json::json!({"state_event":event}),
                )
                .await?;
            let mr: GitLabMergeRequest =
                serde_json::from_value(value).map_err(|e| ForgeError::Decode(e.to_string()))?;
            let state = if action == ChangeStateAction::Close {
                "closed"
            } else {
                "opened"
            };
            if mr.iid != key.number || mr.state != state || mr.merged_at.is_some() {
                return Err(ForgeError::Conflict(
                    "GitLab did not confirm the requested merge request state".into(),
                ));
            }
            self.pull_from_mr(&key.repo, mr).await.map(Some)
        })
    }

    fn set_change_draft<'a>(
        &'a self,
        key: &'a SubjectKey,
        draft: bool,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(self.draft(key, draft))
    }
}

impl ThreadResolutionForge for GitLabForge {
    fn set_discussion_resolved<'a>(
        &'a self,
        thread: &'a ThreadRef,
        resolved: bool,
    ) -> BoxFuture<'a, Result<bool, ForgeError>> {
        Box::pin(async move {
            let url = format!(
                "{}/discussions/{}",
                self.subject_url(&thread.subject)?,
                discussion::thread_hash(thread)?
            );
            // Only a merge request's discussions are resolvable; an issue's
            // never are, so naming one is a caller bug.
            if thread.subject.kind != ItemKind::PullRequest {
                return Err(ForgeError::InvalidRequest(
                    "GitLab issue discussions cannot be resolved".into(),
                ));
            }
            let bytes = serde_json::json!({"resolved":resolved}).to_string();
            let response = self
                .http
                .send(
                    Method::PUT,
                    &url,
                    Some(bytes.as_bytes()),
                    &[("content-type", "application/json")],
                )
                .await?;
            let disc: GitLabDiscussion = serde_json::from_slice(&response.body)
                .map_err(|e| ForgeError::Decode(e.to_string()))?;
            disc.notes
                .iter()
                .find(|note| note.resolvable)
                .map(|n| n.resolved)
                .ok_or_else(|| ForgeError::Decode("GitLab returned no resolvable notes".into()))
        })
    }
}

impl MergeForge for GitLabForge {
    fn features(&self) -> MergeFeatures {
        MergeFeatures {
            auto_merge: true,
            // GitLab has no per-request bypass of its merge checks.
            admin_bypass: false,
        }
    }

    fn merge_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
        opts: MergeOptions,
    ) -> BoxFuture<'a, Result<MergeResult, ForgeError>> {
        Box::pin(self.merge_mr(key, opts))
    }
}

impl ReviewerForge for GitLabForge {
    fn set_requested_reviewers<'a>(
        &'a self,
        key: &'a SubjectKey,
        reviewers: &'a [String],
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            let account = self.account_version()?;
            let url = self.mr_url(key)?;
            // Resolve usernames to numeric GitLab user IDs.
            let mut ids = Vec::new();
            for username in reviewers {
                let encoded = percent_encoding::utf8_percent_encode(
                    username,
                    percent_encoding::NON_ALPHANUMERIC,
                );
                let users: Vec<GitLabUser> = self
                    .account_json(
                        Method::GET,
                        &format!("{}/users?username={encoded}", self.api_base),
                        None,
                        account,
                    )
                    .await?;
                let id = users
                    .into_iter()
                    .find(|u| u.username.eq_ignore_ascii_case(username))
                    .and_then(|u| u.id)
                    .ok_or_else(|| {
                        ForgeError::InvalidRequest(format!("unknown GitLab reviewer {username:?}"))
                    })?;
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            let updated: GitLabMergeRequest = self
                .account_json(
                    Method::PUT,
                    &url,
                    Some(&serde_json::json!({"reviewer_ids":ids})),
                    account,
                )
                .await?;
            if !updated
                .reviewers
                .iter()
                .map(|u| u.id)
                .all(|id| id.is_some_and(|id| ids.contains(&id)))
                || ids.len() != updated.reviewers.len()
            {
                return Err(ForgeError::Conflict(
                    "GitLab did not accept the requested reviewer set".into(),
                ));
            }
            Ok(())
        })
    }

    fn requestable_reviewers<'a>(
        &'a self,
        key: &'a SubjectKey,
        limit: usize,
    ) -> BoxFuture<'a, Result<Option<Vec<MentionableUser>>, ForgeError>> {
        Box::pin(self.consistent_read(move |_| self.eligible_reviewers(key, limit)))
    }
}

impl AssigneeForge for GitLabForge {
    fn assignable_users<'a>(
        &'a self,
        key: &'a SubjectKey,
        limit: usize,
    ) -> BoxFuture<'a, Result<Option<Vec<MentionableUser>>, ForgeError>> {
        Box::pin(self.consistent_read(move |_| async move {
            match key.kind {
                ItemKind::Issue if self.viewer_issue_rights(key).await?.close => {
                    self.project_users(&key.repo, limit).await.map(Some)
                }
                ItemKind::PullRequest => self.eligible_reviewers(key, limit).await,
                _ => Ok(None),
            }
        }))
    }

    fn change_assignee<'a>(
        &'a self,
        key: &'a SubjectKey,
        login: &'a str,
        assign: bool,
    ) -> BoxFuture<'a, Result<perch_core::Assigned, ForgeError>> {
        Box::pin(self.set_assignee(key, login, assign))
    }
}

impl IssueForge for GitLabForge {
    fn features(&self) -> IssueFeatures {
        IssueFeatures {
            close_reasons: false,
        }
    }

    fn update_issue<'a>(
        &'a self,
        key: &'a SubjectKey,
        body: &'a str,
    ) -> BoxFuture<'a, Result<perch_forge::UpdatedDescription, ForgeError>> {
        Box::pin(self.description(key, body, ItemKind::Issue))
    }
    fn fetch_issue<'a>(&'a self, key: &'a SubjectKey) -> BoxFuture<'a, Result<Issue, ForgeError>> {
        Box::pin(self.consistent_read(move |_| async move {
            if key.kind != ItemKind::Issue {
                return Err(ForgeError::InvalidRequest("expected a GitLab issue".into()));
            }
            let url = self.subject_url(key)?;
            let (raw, meta) = tokio::join!(
                self.http.get_json::<GitLabIssue>(&url),
                self.metadata(key, false)
            );
            let mut issue = raw?.into_issue(&key.repo);
            if issue.html_url.is_none() {
                issue.html_url = Some(self.web_url(&WebUrlTarget::Subject(key.clone())));
            }
            let meta = meta?;
            issue.viewer_can_update = meta.update;
            issue.reactions = meta.reactions;
            Ok(issue)
        }))
    }

    fn fetch_issue_view<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<perch_forge::IssueRead, ForgeError>> {
        Box::pin(self.consistent_read(move |_| async move {
            let url = self.project_url(&key.repo, &format!("/issues/{}", key.number))?;
            let notes_url = format!("{url}/discussions");
            let (issue, notes, meta) = tokio::join!(
                self.http.get_json::<GitLabIssue>(&url),
                self.all_pages::<GitLabDiscussion>(&notes_url),
                self.metadata(key, true),
            );
            let issue = issue?;
            let meta = meta?;
            let description = GitLabDescription {
                iid: issue.iid,
                description: issue.description.clone(),
                created_at: issue.created_at.clone(),
                web_url: issue.web_url.clone(),
            };
            let discussion = match notes {
                Ok(notes) => Some(build_discussion(key, description, notes, &meta)),
                Err(ForgeError::Forbidden(_) | ForgeError::NotFound(_)) => None,
                Err(error) => return Err(error),
            };
            let mut issue = issue.into_issue(&key.repo);
            if issue.html_url.is_none() {
                issue.html_url = Some(self.web_url(&WebUrlTarget::Subject(key.clone())));
            }
            issue.viewer_can_update = meta.update;
            issue.reactions = meta.reactions;
            Ok(perch_forge::IssueRead {
                issue,
                discussion,
                body_rights_authoritative: meta.authoritative,
            })
        }))
    }

    fn create_issue(&self, req: CreateIssueRequest) -> BoxFuture<'_, Result<Issue, ForgeError>> {
        Box::pin(async move {
            let url = self.project_url(&req.repo, "/issues")?;
            let payload = serde_json::json!({
                "title": req.title,
                "description": req.body,
                "labels": req.labels.join(","),
            });
            let issue: GitLabIssue = self.http.post_json(&url, &payload).await?;
            let mut issue = issue.into_issue(&req.repo);
            if issue.html_url.is_none() {
                let key = SubjectKey::new(req.repo.clone(), ItemKind::Issue, issue.number);
                issue.html_url = Some(self.web_url(&WebUrlTarget::Subject(key)));
            }
            Ok(issue)
        })
    }

    fn close_issue<'a>(
        &'a self,
        key: &'a SubjectKey,
        reason: Option<IssueCloseReason>,
    ) -> BoxFuture<'a, Result<Issue, ForgeError>> {
        Box::pin(async move {
            if matches!(
                reason,
                Some(IssueCloseReason::NotPlanned | IssueCloseReason::Duplicate(_))
            ) {
                return Err(ForgeError::Unsupported(
                    "GitLab issues do not support close reasons",
                ));
            }
            self.change_issue_state(key, "close").await
        })
    }

    fn reopen_issue<'a>(&'a self, key: &'a SubjectKey) -> BoxFuture<'a, Result<Issue, ForgeError>> {
        Box::pin(async move { self.change_issue_state(key, "reopen").await })
    }

    fn viewer_issue_rights<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<IssueRights, ForgeError>> {
        Box::pin(async move {
            if key.kind != ItemKind::Issue {
                return Err(ForgeError::InvalidRequest("expected a GitLab issue".into()));
            }
            self.validate_repo(&key.repo)?;
            let query = "query PerchIssueRights($path: ID!, $iid: String!) {
                project(fullPath: $path) { issue(iid: $iid) { userPermissions { updateIssue reopenIssue } } }
            }";
            let variables =
                serde_json::json!({"path":key.repo.path(),"iid":key.number.to_string()});
            let result = self.graphql(query, variables, None).await?;
            let permissions = &result["project"]["issue"]["userPermissions"];
            Ok(IssueRights {
                close: permissions["updateIssue"].as_bool().unwrap_or(false),
                reopen: permissions["reopenIssue"].as_bool().unwrap_or(false),
            })
        })
    }
}

impl CiForge for GitLabForge {
    fn fetch_checks<'a>(
        &'a self,
        key: &'a SubjectKey,
        head_sha: &'a str,
    ) -> BoxFuture<'a, Result<Checks, ForgeError>> {
        Box::pin(self.consistent_read(move |_| self.checks_once(key, head_sha)))
    }

    fn probe_checks<'a>(
        &'a self,
        key: &'a SubjectKey,
        head_sha: &'a str,
        validator: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<perch_forge::CheckProbe>, ForgeError>> {
        Box::pin(
            self.conditional_read(validator, move |previous| async move {
                let checks = self.checks_once(key, head_sha).await?;
                perch_forge::CheckProbe::from_checks(checks, previous.as_deref())
            }),
        )
    }
}

impl ReactionForge for GitLabForge {
    fn set_reaction<'a>(
        &'a self,
        target: &'a CommentRef,
        kind: ReactionKind,
        add: bool,
    ) -> BoxFuture<'a, Result<Reactions, ForgeError>> {
        Box::pin(async move {
            let base = self.subject_url(&target.subject)?;
            let url = match discussion::note_id(target)? {
                Some(id) => format!("{base}/notes/{id}/award_emoji"),
                None => format!("{base}/award_emoji"),
            };
            let (version, viewer, existing) = self
                .consistent_read(|_| async {
                    let existing = self.all_pages::<GitLabAwardEmoji>(&url).await?;
                    let viewer = self.scoped_viewer().await?;
                    let version = self.credential_version().ok_or_else(|| {
                        ForgeError::Conflict("GitLab credentials unavailable".into())
                    })?;
                    Ok((version, viewer, existing))
                })
                .await?;
            let mine = existing.iter().find(|a| {
                types::gitlab_emoji_to_reaction(&a.name) == Some(kind)
                    && a.user
                        .as_ref()
                        .is_some_and(|u| u.username.eq_ignore_ascii_case(&viewer.login))
            });
            match (add, mine) {
                (false, Some(award)) if award.id > 0 => {
                    self.http
                        .send_for_credentials(
                            Method::DELETE,
                            &format!("{url}/{}", award.id),
                            None,
                            version,
                        )
                        .await?;
                }
                (false, Some(_)) => {
                    return Err(ForgeError::Decode(
                        "GitLab returned an invalid award id".into(),
                    ))
                }
                (true, None) => {
                    let body =
                        serde_json::json!({"name":reaction_to_gitlab_emoji(kind)}).to_string();
                    self.http
                        .send_for_credentials(Method::POST, &url, Some(body.as_bytes()), version)
                        .await?;
                }
                _ => return Ok(build_reactions(existing, Some(&viewer.login))),
            }
            self.consistent_read(|_| async {
                let refreshed = self.all_pages::<GitLabAwardEmoji>(&url).await?;
                let viewer = self.scoped_viewer().await?;
                Ok(build_reactions(refreshed, Some(&viewer.login)))
            })
            .await
        })
    }
}

impl RemoteFileForge for GitLabForge {
    fn read_file<'a>(
        &'a self,
        repo: &'a RepoKey,
        git_ref: &'a str,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ForgeError>> {
        Box::pin(async move {
            let encoded_file = encode_file_path(path);
            let encoded_ref =
                percent_encoding::utf8_percent_encode(git_ref, percent_encoding::NON_ALPHANUMERIC);
            let url = self.project_url(
                repo,
                &format!("/repository/files/{encoded_file}?ref={encoded_ref}"),
            )?;
            match self.http.get_json::<GitLabRepoFile>(&url).await {
                Ok(file) => {
                    if file.encoding.eq_ignore_ascii_case("base64") {
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(
                                file.content
                                    .bytes()
                                    .filter(|c| !c.is_ascii_whitespace())
                                    .collect::<Vec<_>>(),
                            )
                            .map_err(|e| ForgeError::Decode(e.to_string()))?;
                        let text = String::from_utf8(bytes)
                            .map_err(|e| ForgeError::Decode(e.to_string()))?;
                        Ok(Some(text))
                    } else {
                        Ok(Some(file.content))
                    }
                }
                Err(perch_forge::HttpError::NotFound(_)) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
    }

    fn commit_file<'a>(
        &'a self,
        repo: &'a RepoKey,
        branch: &'a str,
        expected_head_sha: &'a str,
        path: &'a str,
        contents: &'a str,
        message: &'a str,
    ) -> BoxFuture<'a, Result<String, ForgeError>> {
        Box::pin(async move {
            if expected_head_sha.is_empty() {
                return Err(ForgeError::InvalidRequest(
                    "a GitLab file commit requires the expected branch head".into(),
                ));
            }
            let account = self.account_version()?;
            let base = self.project_url(repo, "")?;
            let branch_path = encode_file_path(branch);
            let head: serde_json::Value = self
                .account_json(
                    Method::GET,
                    &format!("{base}/repository/branches/{branch_path}"),
                    None,
                    account,
                )
                .await?;
            if head["commit"]["id"].as_str() != Some(expected_head_sha) {
                return Err(ForgeError::Conflict(
                    "GitLab branch head changed since the file was read".into(),
                ));
            }
            let file_url = format!(
                "{base}/repository/files/{}?ref={}",
                encode_file_path(path),
                encode_file_path(expected_head_sha)
            );
            let mut action = serde_json::json!({"file_path":path,"content":contents});
            match self
                .account_json::<serde_json::Value>(Method::GET, &file_url, None, account)
                .await
            {
                Ok(file) => {
                    action["action"] = "update".into();
                    action["last_commit_id"] = file["last_commit_id"]
                        .as_str()
                        .ok_or_else(|| {
                            ForgeError::Decode("GitLab omitted the file's last commit id".into())
                        })?
                        .into();
                }
                Err(ForgeError::NotFound(_)) => action["action"] = "create".into(),
                Err(error) => return Err(error),
            }
            let payload = serde_json::json!({
                "branch":branch, "commit_message":message, "actions":[action],
            });
            let result: serde_json::Value = self
                .account_json(
                    Method::POST,
                    &format!("{base}/repository/commits"),
                    Some(&payload),
                    account,
                )
                .await?;
            result["id"]
                .as_str()
                .filter(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_owned)
                .ok_or_else(|| {
                    ForgeError::Decode("GitLab did not return the created commit SHA".into())
                })
        })
    }
}
