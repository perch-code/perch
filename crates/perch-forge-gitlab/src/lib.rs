//! GitLab.com and self-hosted GitLab implementation of `perch-forge`.
//!
//! Uses GitLab REST API v4 over `HttpClient`, supporting arbitrary nested
//! subgroups, SSH or HTTPS git transport, `glab`/PAT/env credentials, and
//! non-interactive corporate reverse-proxy access headers (such as Cloudflare
//! Access).

pub mod types;
pub mod url;

use std::time::Duration;

use base64::Engine;
use http::Method;
use perch_core::{
    ChangeRefSpec, Checks, CommentKind, CommentRef, Discussion, ForgeConfig, ForgeId, ForgeKind,
    GitProtocol, Issue, IssueCloseReason, IssueRights, ItemKind, MentionableUser, MergeMethod,
    MergeResult, Profile, PullEvent, PullRequest, PullRequestOverview, ReactionKind, Reactions,
    RemoteId, RepoKey, Side, SubjectKey,
};
use perch_forge::{
    AuthScheme, BoxFuture, BrowsePage, BrowseQuery, ChangeStateAction, CiForge, Conditional,
    CreateChangeRequest, CreateIssueRequest, FilterState, Forge, ForgeCapabilities, ForgeError,
    HttpClient, InlineCommentDraft, Involvement, IssueForge, MergeOptions, NotificationForge,
    NotificationPoll, ParsedForgeUrl, PostedComment, ReactionForge, RemoteFileForge,
    ReviewSubmission, ReviewVerdict, ViewerIdentity, WebUrlTarget,
};

use crate::types::{
    build_checks, build_discussion, build_overview, build_reactions, reaction_to_gitlab_emoji,
    GitLabApprovals, GitLabAwardEmoji, GitLabDescription, GitLabDiscussion, GitLabIssue, GitLabJob,
    GitLabMergeRequest, GitLabNote, GitLabPipeline, GitLabRepoFile, GitLabReviewer, GitLabTodo,
    GitLabUser,
};
use crate::url::{encode_file_path, encode_project_path};

const MR_TEMPLATES: &[&str] = &[
    ".gitlab/merge_request_templates/Default.md",
    ".gitlab/merge_request_templates/default.md",
];
const ISSUE_TEMPLATES: &[&str] = &[".gitlab/issue_templates/Default.md"];

/// GitLab (Cloud or self-hosted) provider implementing `perch_forge::Forge`.
pub struct GitLabForge {
    id: ForgeId,
    urls: url::GitLabUrls,
    api_base: String,
    http: HttpClient,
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
        if config.kind != ForgeKind::GitLab
            || config.host.eq_ignore_ascii_case(perch_core::id::LOCAL_HOST)
        {
            return Err(ForgeError::InvalidRequest(
                "expected a remote GitLab provider".into(),
            ));
        }
        let urls = url::GitLabUrls::new(
            &config.host,
            config.web_base_path.as_deref(),
            config.ssh_user.as_deref(),
            config.ssh_port,
        )
        .ok_or_else(|| {
            ForgeError::InvalidRequest("invalid GitLab web or SSH configuration".into())
        })?;
        let api_base = config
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
        let http =
            HttpClient::new(config, auth, &[&urls.web_base(), &api_base])?.restrict_to_base_paths();
        Ok(Self {
            id: config.id.clone(),
            urls,
            api_base,
            http,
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
                let url = format!("{}/projects/{source}", self.api_base);
                match self
                    .http
                    .get_json::<types::GitLabProject>(&url)
                    .await
                    .map_err(ForgeError::from)
                {
                    Ok(project) => Some(
                        RepoKey::new(repo.host(), &project.path_with_namespace)
                            .map_err(|e| ForgeError::Decode(e.to_string()))?,
                    ),
                    Err(ForgeError::NotFound(_) | ForgeError::Forbidden(_)) => None,
                    Err(error) => return Err(error),
                }
            }
            None => None,
        };
        Ok(mr.into_pull_request(repo, head_repo))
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

    fn strip_prefix<'a>(&self, id: &'a RemoteId) -> &'a str {
        let raw = id.as_str();
        raw.strip_prefix("gl:note:")
            .or_else(|| raw.strip_prefix("gl:disc:"))
            .or_else(|| raw.strip_prefix("gl:todo:"))
            .or_else(|| raw.strip_prefix("gl:mr:"))
            .or_else(|| raw.strip_prefix("gl:issue:"))
            .unwrap_or(raw)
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
        let separator = if url.contains('?') { '&' } else { '?' };
        let url = format!("{url}{separator}per_page=100&page={number}");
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
        if next.is_some_and(|page| page > 100) {
            return Err(ForgeError::Decode(
                "GitLab pagination exceeds the 100-page limit".into(),
            ));
        }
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

    async fn checks_once(&self, key: &SubjectKey, head_sha: &str) -> Result<Checks, ForgeError> {
        let Some(pipeline) = self.pipeline_for_head(key, head_sha).await? else {
            return Ok(build_checks(None, Vec::new()));
        };
        // An MR may run in its source fork. Job and bridge endpoints
        // belong to the pipeline's project.
        let project = pipeline
            .project_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| encode_project_path(key.repo.path()));
        let url = format!(
            "{}/projects/{project}/pipelines/{}",
            self.api_base, pipeline.id
        );
        let jobs_url = format!("{url}/jobs");
        let bridges_url = format!("{url}/bridges");
        let (mut jobs, bridges) = tokio::try_join!(
            self.all_pages::<GitLabJob>(&jobs_url),
            self.all_pages::<GitLabJob>(&bridges_url),
        )?;
        jobs.extend(bridges);
        Ok(build_checks(Some(pipeline), jobs))
    }

    fn build_position_json(
        draft: &InlineCommentDraft,
        fallback_refs: Option<&crate::types::GitLabDiffRefs>,
    ) -> serde_json::Value {
        let (base_sha, start_sha, head_sha) = if let Some(refs) = &draft.anchor.diff_refs {
            (
                refs.base_sha.clone(),
                refs.start_sha.clone(),
                refs.head_sha.clone(),
            )
        } else if let Some(refs) = fallback_refs {
            (
                refs.base_sha.clone(),
                refs.start_sha.clone(),
                refs.head_sha.clone(),
            )
        } else {
            (
                draft.anchor.commit_sha.clone(),
                draft.anchor.commit_sha.clone(),
                draft.anchor.commit_sha.clone(),
            )
        };

        let old_path = draft
            .anchor
            .old_path
            .as_deref()
            .unwrap_or(&draft.anchor.path);
        let mut position = serde_json::json!({
            "position_type": "text",
            "base_sha": base_sha,
            "start_sha": start_sha,
            "head_sha": head_sha,
            "old_path": old_path,
            "new_path": draft.anchor.path,
        });

        match draft.anchor.side {
            Side::Left => {
                position["old_line"] = serde_json::json!(draft.anchor.line);
            }
            Side::Right => {
                position["new_line"] = serde_json::json!(draft.anchor.line);
            }
        }

        if let Some(start) = draft.anchor.start_line {
            let line_type = match draft.anchor.side {
                Side::Left => "old",
                Side::Right => "new",
            };
            let mut start_obj = serde_json::json!({ "type": line_type });
            let mut end_obj = serde_json::json!({ "type": line_type });
            match draft.anchor.side {
                Side::Left => {
                    start_obj["old_line"] = serde_json::json!(start);
                    end_obj["old_line"] = serde_json::json!(draft.anchor.line);
                }
                Side::Right => {
                    start_obj["new_line"] = serde_json::json!(start);
                    end_obj["new_line"] = serde_json::json!(draft.anchor.line);
                }
            }
            position["line_range"] = serde_json::json!({
                "start": start_obj,
                "end": end_obj,
            });
        }

        position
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
        &self.urls.host
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities::NOTIFICATIONS
            | ForgeCapabilities::BATCH_REVIEWS
            | ForgeCapabilities::THREAD_RESOLUTION
            | ForgeCapabilities::SUGGESTIONS
            | ForgeCapabilities::REACTIONS
            | ForgeCapabilities::ISSUES
            | ForgeCapabilities::CI_CHECKS
            | ForgeCapabilities::DRAFT_TOGGLE
            | ForgeCapabilities::REMOTE_FILE_COMMIT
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

    fn git_credential_username(&self) -> &'static str {
        "oauth2"
    }

    fn credential_version(&self) -> Option<perch_forge::CredentialVersion> {
        self.http.credential_version()
    }

    fn viewer(&self) -> BoxFuture<'_, Result<ViewerIdentity, ForgeError>> {
        Box::pin(async move {
            let user: GitLabUser = self
                .http
                .get_json(&format!("{}/user", self.api_base))
                .await?;
            Ok(ViewerIdentity {
                login: user.username,
                name: user.name,
                avatar_url: user.avatar_url,
            })
        })
    }

    fn profile<'a>(&'a self, login: &'a str) -> BoxFuture<'a, Result<Option<Profile>, ForgeError>> {
        Box::pin(async move {
            let encoded =
                percent_encoding::utf8_percent_encode(login, percent_encoding::NON_ALPHANUMERIC);
            let users: Vec<GitLabUser> = self
                .http
                .get_json(&format!("{}/users?username={encoded}", self.api_base))
                .await?;
            Ok(users.into_iter().next().map(|u| {
                Profile::new(
                    u.username,
                    u.avatar_url.unwrap_or_default(),
                    u.name,
                    None,
                    None,
                )
            }))
        })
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
            let mr = self.fetch_mr_raw(key).await?;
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
                let url =
                    self.project_url(&key.repo, &format!("/merge_requests/{}", key.number))?;
                let headers: Vec<_> = validator
                    .and_then(|v| v.strip_prefix("gl:mr-etag:"))
                    .filter(|tag| entity_tag(tag))
                    .map(|tag| ("If-None-Match", tag))
                    .into_iter()
                    .collect();
                let response = self.http.send(Method::GET, &url, None, &headers).await?;
                if response.status == http::StatusCode::NOT_MODIFIED && !headers.is_empty() {
                    return Ok(Conditional::Unchanged);
                }
                let mr: GitLabMergeRequest = serde_json::from_slice(&response.body)
                    .map_err(|e| ForgeError::Decode(e.to_string()))?;
                // Fork names are resolved independently. The MR ETag covers the
                // whole projection only when it has no separate source project.
                let etag = response
                    .headers
                    .get(http::header::ETAG)
                    .and_then(|h| h.to_str().ok())
                    .filter(|tag| entity_tag(tag))
                    .filter(|_| {
                        mr.source_project_id.is_none()
                            || mr.source_project_id == mr.target_project_id
                    })
                    .map(|tag| format!("gl:mr-etag:{tag}"));
                if etag.is_some() && etag.as_deref() == validator {
                    return Ok(Conditional::Unchanged);
                }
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
            let url = self.project_url(&key.repo, &format!("/merge_requests/{}", key.number))?;
            let approvals_url = format!("{url}/approvals");
            let reviewers_url = format!("{url}/reviewers");
            let (mr_checks, approvals, reviewers) = tokio::join!(
                async {
                    let mr = self.fetch_mr_raw(key).await?;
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
            Ok(build_overview(&mr, approvals.as_ref(), &reviewers, checks))
        }))
    }

    fn find_change_for_branch<'a>(
        &'a self,
        repo: &'a RepoKey,
        head_repo: &'a RepoKey,
        branch: &'a str,
        _etag: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<Option<PullRequest>>, ForgeError>> {
        Box::pin(self.consistent_read(move |_| async move {
            self.validate_repo(head_repo)?;
            let encoded_branch =
                percent_encoding::utf8_percent_encode(branch, percent_encoding::NON_ALPHANUMERIC);
            let url = self.project_url(
                repo,
                &format!("/merge_requests?source_branch={encoded_branch}&state=all&per_page=5"),
            )?;
            let mrs: Vec<GitLabMergeRequest> = self.http.get_json(&url).await?;
            let chosen = mrs
                .into_iter()
                .find(|m| m.state.eq_ignore_ascii_case("opened"));
            let chosen = match chosen {
                Some(mr) => Some(self.pull_from_mr(repo, mr).await?),
                None => None,
            };
            Ok(Conditional::Changed {
                value: chosen,
                validator: None,
            })
        }))
    }

    fn create_change_request(
        &self,
        req: CreateChangeRequest,
    ) -> BoxFuture<'_, Result<PullRequest, ForgeError>> {
        Box::pin(async move {
            let title = if req.draft && !req.title.starts_with("Draft: ") {
                format!("Draft: {}", req.title)
            } else {
                req.title
            };
            let url = self.project_url(&req.repo, "/merge_requests")?;
            let payload = serde_json::json!({
                "source_branch": req.head_branch,
                "target_branch": req.base_branch,
                "title": title,
                "description": req.body,
            });
            let mr: GitLabMergeRequest = self.http.post_json(&url, &payload).await?;
            self.pull_from_mr(&req.repo, mr).await
        })
    }

    fn merge_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
        opts: MergeOptions,
    ) -> BoxFuture<'a, Result<MergeResult, ForgeError>> {
        Box::pin(async move {
            let url =
                self.project_url(&key.repo, &format!("/merge_requests/{}/merge", key.number))?;
            let mut payload = serde_json::json!({
                "sha": opts.head_sha,
                "squash": matches!(opts.method, MergeMethod::Squash),
                "merge_when_pipeline_succeeds": opts.auto_merge,
                "should_remove_source_branch": opts.delete_source_branch,
            });
            if let Some(msg) = &opts.commit_message {
                if !msg.title.is_empty() {
                    payload["merge_commit_message"] = serde_json::json!(if msg.body.is_empty() {
                        msg.title.clone()
                    } else {
                        format!("{}\n\n{}", msg.title, msg.body)
                    });
                }
            }
            let bytes = serde_json::to_vec(&payload)
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            let resp = self
                .http
                .send(
                    Method::PUT,
                    &url,
                    Some(&bytes),
                    &[("Content-Type", "application/json")],
                )
                .await?;
            let mr: GitLabMergeRequest = serde_json::from_slice(&resp.body)
                .map_err(|e| ForgeError::Decode(e.to_string()))?;
            Ok(MergeResult {
                merged: !opts.auto_merge,
                sha: mr.sha,
                message: if opts.auto_merge {
                    "Auto-merge enabled".into()
                } else {
                    "Merged".into()
                },
            })
        })
    }

    fn set_change_state<'a>(
        &'a self,
        key: &'a SubjectKey,
        action: ChangeStateAction,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            let url = self.project_url(&key.repo, &format!("/merge_requests/{}", key.number))?;
            let state_event = match action {
                ChangeStateAction::Close => "close",
                ChangeStateAction::Reopen => "reopen",
            };
            let bytes = serde_json::to_vec(&serde_json::json!({ "state_event": state_event }))
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            self.http
                .send(
                    Method::PUT,
                    &url,
                    Some(&bytes),
                    &[("Content-Type", "application/json")],
                )
                .await?;
            Ok(())
        })
    }

    fn set_change_draft<'a>(
        &'a self,
        key: &'a SubjectKey,
        draft: bool,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            let mr = self.fetch_mr_raw(key).await?;
            let stripped = mr
                .title
                .strip_prefix("Draft: ")
                .or_else(|| mr.title.strip_prefix("WIP: "))
                .unwrap_or(&mr.title);
            let new_title = if draft {
                format!("Draft: {stripped}")
            } else {
                stripped.to_string()
            };
            if new_title == mr.title {
                return Ok(());
            }
            let url = self.project_url(&key.repo, &format!("/merge_requests/{}", key.number))?;
            let bytes = serde_json::to_vec(&serde_json::json!({ "title": new_title }))
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            self.http
                .send(
                    Method::PUT,
                    &url,
                    Some(&bytes),
                    &[("Content-Type", "application/json")],
                )
                .await?;
            Ok(())
        })
    }

    fn set_requested_reviewers<'a>(
        &'a self,
        key: &'a SubjectKey,
        reviewers: &'a [String],
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            self.validate_repo(&key.repo)?;
            // Resolve usernames to numeric GitLab user IDs.
            let mut ids = Vec::new();
            for username in reviewers {
                let encoded = percent_encoding::utf8_percent_encode(
                    username,
                    percent_encoding::NON_ALPHANUMERIC,
                );
                let users: Vec<GitLabUser> = self
                    .http
                    .get_json(&format!("{}/users?username={encoded}", self.api_base))
                    .await?;
                if let Some(id) = users.into_iter().next().and_then(|u| u.id) {
                    ids.push(id);
                }
            }
            let url = self.project_url(&key.repo, &format!("/merge_requests/{}", key.number))?;
            let bytes = serde_json::to_vec(&serde_json::json!({ "reviewer_ids": ids }))
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            self.http
                .send(
                    Method::PUT,
                    &url,
                    Some(&bytes),
                    &[("Content-Type", "application/json")],
                )
                .await?;
            Ok(())
        })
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
                let (subject, notes) = tokio::join!(
                    self.http.send(Method::GET, &url, None, &headers),
                    self.all_pages::<GitLabDiscussion>(&discussions_url),
                );
                let mut subject = subject?;
                let notes = notes?;
                let previous_notes = previous.as_ref().map(|v| v[1].as_str());
                let notes_tag = match Conditional::from_snapshot(&notes, previous_notes)? {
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
                let value = build_discussion(key.kind, description, notes);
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
    ) -> BoxFuture<'a, Result<Vec<PullEvent>, ForgeError>> {
        Box::pin(async move {
            self.validate_repo(&key.repo)?;
            Ok(Vec::new())
        })
    }

    fn create_conversation_comment<'a>(
        &'a self,
        key: &'a SubjectKey,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            let path_part = match key.kind {
                ItemKind::PullRequest => format!("/merge_requests/{}/notes", key.number),
                ItemKind::Issue => format!("/issues/{}/notes", key.number),
            };
            let url = self.project_url(&key.repo, &path_part)?;
            let note: GitLabNote = self
                .http
                .post_json(&url, &serde_json::json!({ "body": body }))
                .await?;
            Ok(PostedComment {
                id: RemoteId::new(format!("gl:note:{}", note.id)),
                discussion_id: None,
                body: note.body,
                html_url: None,
                subject_updated_at: None,
            })
        })
    }

    fn create_inline_comment<'a>(
        &'a self,
        key: &'a SubjectKey,
        draft: InlineCommentDraft,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            let fallback_refs = if draft.anchor.diff_refs.is_none() {
                self.fetch_mr_raw(key)
                    .await
                    .ok()
                    .and_then(|mr| mr.diff_refs)
            } else {
                None
            };
            let position = Self::build_position_json(&draft, fallback_refs.as_ref());
            let url = self.project_url(
                &key.repo,
                &format!("/merge_requests/{}/discussions", key.number),
            )?;
            let disc: GitLabDiscussion = self
                .http
                .post_json(
                    &url,
                    &serde_json::json!({
                        "body": draft.body,
                        "position": position,
                    }),
                )
                .await?;
            let note = disc.notes.into_iter().next();
            Ok(PostedComment {
                id: RemoteId::new(format!("gl:note:{}", note.as_ref().map_or(0, |n| n.id))),
                discussion_id: Some(RemoteId::new(format!("gl:disc:{}", disc.id))),
                body: note.map(|n| n.body).unwrap_or(draft.body),
                html_url: None,
                subject_updated_at: None,
            })
        })
    }

    fn reply_to_discussion<'a>(
        &'a self,
        key: &'a SubjectKey,
        discussion_id: &'a RemoteId,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            let disc_id = self.strip_prefix(discussion_id);
            let url = self.project_url(
                &key.repo,
                &format!("/merge_requests/{}/discussions/{disc_id}/notes", key.number),
            )?;
            let note: GitLabNote = self
                .http
                .post_json(&url, &serde_json::json!({ "body": body }))
                .await?;
            Ok(PostedComment {
                id: RemoteId::new(format!("gl:note:{}", note.id)),
                discussion_id: Some(discussion_id.clone()),
                body: note.body,
                html_url: None,
                subject_updated_at: None,
            })
        })
    }

    fn update_comment<'a>(
        &'a self,
        target: &'a CommentRef,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            let note_id = self.strip_prefix(&target.comment_id);
            let resource = match target.subject.kind {
                ItemKind::PullRequest => format!("/merge_requests/{}", target.subject.number),
                ItemKind::Issue => format!("/issues/{}", target.subject.number),
            };
            let (suffix, field) = match target.kind {
                CommentKind::PullRequestBody | CommentKind::IssueBody => (resource, "description"),
                _ => (format!("{resource}/notes/{note_id}"), "body"),
            };
            let url = self.project_url(&target.subject.repo, &suffix)?;
            let bytes = serde_json::to_vec(&serde_json::json!({ field: body }))
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            self.http
                .send(
                    Method::PUT,
                    &url,
                    Some(&bytes),
                    &[("Content-Type", "application/json")],
                )
                .await?;
            Ok(PostedComment {
                id: target.comment_id.clone(),
                discussion_id: target.discussion_id.clone(),
                body: body.to_string(),
                html_url: None,
                subject_updated_at: None,
            })
        })
    }

    fn delete_comment<'a>(
        &'a self,
        target: &'a CommentRef,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            let note_id = self.strip_prefix(&target.comment_id);
            let suffix = match target.subject.kind {
                ItemKind::PullRequest => {
                    format!("/merge_requests/{}/notes/{note_id}", target.subject.number)
                }
                ItemKind::Issue => format!("/issues/{}/notes/{note_id}", target.subject.number),
            };
            let url = self.project_url(&target.subject.repo, &suffix)?;
            self.http.send(Method::DELETE, &url, None, &[]).await?;
            Ok(())
        })
    }

    fn set_discussion_resolved<'a>(
        &'a self,
        key: &'a SubjectKey,
        discussion_id: &'a RemoteId,
        resolved: bool,
    ) -> BoxFuture<'a, Result<bool, ForgeError>> {
        Box::pin(async move {
            let disc_id = self.strip_prefix(discussion_id);
            let url = self.project_url(
                &key.repo,
                &format!("/merge_requests/{}/discussions/{disc_id}", key.number),
            )?;
            let bytes = serde_json::to_vec(&serde_json::json!({ "resolved": resolved }))
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            self.http
                .send(
                    Method::PUT,
                    &url,
                    Some(&bytes),
                    &[("Content-Type", "application/json")],
                )
                .await?;
            Ok(resolved)
        })
    }

    fn submit_review<'a>(
        &'a self,
        key: &'a SubjectKey,
        review: ReviewSubmission,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            self.validate_repo(&key.repo)?;
            let fallback_refs = if review.comments.iter().any(|c| c.anchor.diff_refs.is_none()) {
                self.fetch_mr_raw(key)
                    .await
                    .ok()
                    .and_then(|mr| mr.diff_refs)
            } else {
                None
            };

            // 1. Batch inline comments via GitLab Draft Notes API when available;
            // fall back to direct discussion posts on older instances without Draft Notes.
            if !review.comments.is_empty() {
                let draft_url = self.project_url(
                    &key.repo,
                    &format!("/merge_requests/{}/draft_notes", key.number),
                )?;
                let mut used_drafts = true;
                for (idx, draft) in review.comments.iter().enumerate() {
                    let position = Self::build_position_json(draft, fallback_refs.as_ref());
                    let payload = serde_json::json!({
                        "note": draft.body,
                        "position": position,
                    });
                    match self
                        .http
                        .post_json::<_, serde_json::Value>(&draft_url, &payload)
                        .await
                    {
                        Ok(_) => {}
                        Err(perch_forge::HttpError::NotFound(_)) if idx == 0 => {
                            used_drafts = false;
                            break;
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                if used_drafts {
                    let publish_url = self.project_url(
                        &key.repo,
                        &format!("/merge_requests/{}/draft_notes/bulk_publish", key.number),
                    )?;
                    self.http
                        .send(Method::POST, &publish_url, None, &[])
                        .await?;
                } else {
                    for draft in review.comments {
                        self.create_inline_comment(key, draft).await?;
                    }
                }
            }

            // 2. Post summary comment if provided.
            if let Some(body) = review
                .body
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.create_conversation_comment(key, body).await?;
            }

            // 3. Apply approval verdict.
            match review.verdict {
                ReviewVerdict::Approve => {
                    let approve_url = self.project_url(
                        &key.repo,
                        &format!("/merge_requests/{}/approve", key.number),
                    )?;
                    let bytes =
                        serde_json::to_vec(&serde_json::json!({ "sha": review.commit_sha }))
                            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
                    self.http
                        .send(
                            Method::POST,
                            &approve_url,
                            Some(&bytes),
                            &[("Content-Type", "application/json")],
                        )
                        .await?;
                }
                ReviewVerdict::RequestChanges | ReviewVerdict::Comment => {}
            }
            Ok(())
        })
    }

    fn browse<'a>(
        &'a self,
        query: &'a BrowseQuery,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BrowsePage, ForgeError>> {
        Box::pin(async move {
            for repo in &query.repos {
                self.validate_repo(repo)?;
            }
            let page: u32 = cursor.and_then(|c| c.parse().ok()).unwrap_or(1);
            let per_page = if query.limit == 0 {
                30
            } else {
                query.limit.min(100)
            };
            let mut params = vec![format!("page={page}"), format!("per_page={per_page}")];
            match query.state {
                Some(FilterState::Open) => params.push("state=opened".into()),
                Some(FilterState::Closed) => params.push("state=closed".into()),
                Some(FilterState::Merged) => params.push("state=merged".into()),
                Some(FilterState::All) | None => params.push("state=all".into()),
            }
            match query.involvement {
                Involvement::Any => params.push("scope=all".into()),
                Involvement::AuthoredByMe => params.push("scope=created_by_me".into()),
                Involvement::AssignedToMe => params.push("scope=assigned_to_me".into()),
                Involvement::ReviewRequestedFromMe => {
                    if let Ok(viewer) = self.viewer().await {
                        let enc = percent_encoding::utf8_percent_encode(
                            &viewer.login,
                            percent_encoding::NON_ALPHANUMERIC,
                        );
                        params.push("scope=all".into());
                        params.push(format!("reviewer_username={enc}"));
                    }
                }
                Involvement::MentioningMe => params.push("scope=all".into()),
            }
            if let Some(text) = query
                .text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let enc =
                    percent_encoding::utf8_percent_encode(text, percent_encoding::NON_ALPHANUMERIC);
                params.push(format!("search={enc}"));
            }
            let qs = params.join("&");
            let (url, default_repo) = if query.repos.len() == 1 {
                let repo = &query.repos[0];
                (
                    self.project_url(repo, &format!("/merge_requests?{qs}"))?,
                    Some(repo),
                )
            } else {
                (format!("{}/merge_requests?{qs}", self.api_base), None)
            };
            let mrs: Vec<GitLabMergeRequest> = self.http.get_json(&url).await?;
            let count = mrs.len() as u64;
            let host = self.host();
            let hits = mrs
                .into_iter()
                .map(|m| m.into_search_hit(host, default_repo))
                .collect::<Result<_, _>>()?;
            Ok(BrowsePage {
                hits,
                more: count >= u64::from(per_page),
            })
        })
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
                    login: u.username,
                    name: u.name,
                    avatar_url: u.avatar_url.unwrap_or_default(),
                })
                .collect())
        })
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
}

impl NotificationForge for GitLabForge {
    fn poll_notifications<'a>(
        &'a self,
        _cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<NotificationPoll>, ForgeError>> {
        Box::pin(async move {
            let todos: Vec<GitLabTodo> = self
                .http
                .get_json(&format!(
                    "{}/todos?state=pending&per_page=100",
                    self.api_base
                ))
                .await?;
            // GitLab can emit multiple pending To-Do rows for the same MR
            // (e.g. mention + review_requested). Keep the newest row per target.
            let mut seen = std::collections::HashSet::new();
            let host = self.host();
            let threads = todos
                .into_iter()
                // Group-only to-dos do not identify a repository subject.
                .filter(|t| t.project.is_some())
                .filter(|t| {
                    t.target_url.is_empty()
                        || seen.insert((t.target_type.clone(), t.target_url.clone()))
                })
                .map(|t| t.into_thread(host))
                .collect::<Result<_, _>>()?;
            Ok(Conditional::Changed {
                value: NotificationPoll {
                    threads,
                    cursor: None,
                    poll_interval_secs: None,
                },
                validator: None,
            })
        })
    }

    fn mark_read<'a>(&'a self, thread_id: &'a RemoteId) -> BoxFuture<'a, Result<(), ForgeError>> {
        self.mark_done(thread_id)
    }

    fn mark_done<'a>(&'a self, thread_id: &'a RemoteId) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            let raw = thread_id.as_str();
            let id = raw.strip_prefix("gl:todo:").unwrap_or(raw);
            if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ForgeError::InvalidRequest(
                    "invalid GitLab To-Do number".into(),
                ));
            }
            let url = format!("{}/todos/{id}/mark_as_done", self.api_base);
            self.http.send(Method::POST, &url, None, &[]).await?;
            Ok(())
        })
    }

    fn ignore<'a>(&'a self, thread_id: &'a RemoteId) -> BoxFuture<'a, Result<(), ForgeError>> {
        self.mark_done(thread_id)
    }
}

impl IssueForge for GitLabForge {
    fn fetch_issue<'a>(&'a self, key: &'a SubjectKey) -> BoxFuture<'a, Result<Issue, ForgeError>> {
        Box::pin(async move {
            let url = self.project_url(&key.repo, &format!("/issues/{}", key.number))?;
            let issue: GitLabIssue = self.http.get_json(&url).await?;
            Ok(issue.into_issue(&key.repo))
        })
    }

    fn fetch_issue_view<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<perch_forge::IssueRead, ForgeError>> {
        Box::pin(self.consistent_read(move |_| async move {
            let url = self.project_url(&key.repo, &format!("/issues/{}", key.number))?;
            let notes_url = format!("{url}/discussions");
            let (issue, notes) = tokio::join!(
                self.http.get_json::<GitLabIssue>(&url),
                self.all_pages::<GitLabDiscussion>(&notes_url),
            );
            let issue = issue?;
            let description = GitLabDescription {
                iid: issue.iid,
                description: issue.description.clone(),
                created_at: issue.created_at.clone(),
                web_url: issue.web_url.clone(),
            };
            let discussion = match notes {
                Ok(notes) => Some(build_discussion(ItemKind::Issue, description, notes)),
                Err(ForgeError::Forbidden(_) | ForgeError::NotFound(_)) => None,
                Err(error) => return Err(error),
            };
            Ok(perch_forge::IssueRead {
                issue: issue.into_issue(&key.repo),
                discussion,
                body_rights_authoritative: false,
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
            Ok(issue.into_issue(&req.repo))
        })
    }

    fn close_issue<'a>(
        &'a self,
        key: &'a SubjectKey,
        _reason: Option<IssueCloseReason>,
    ) -> BoxFuture<'a, Result<Issue, ForgeError>> {
        Box::pin(async move {
            let url = self.project_url(&key.repo, &format!("/issues/{}", key.number))?;
            let bytes = serde_json::to_vec(&serde_json::json!({ "state_event": "close" }))
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            let resp = self
                .http
                .send(
                    Method::PUT,
                    &url,
                    Some(&bytes),
                    &[("Content-Type", "application/json")],
                )
                .await?;
            let issue: GitLabIssue = serde_json::from_slice(&resp.body)
                .map_err(|e| ForgeError::Decode(e.to_string()))?;
            Ok(issue.into_issue(&key.repo))
        })
    }

    fn reopen_issue<'a>(&'a self, key: &'a SubjectKey) -> BoxFuture<'a, Result<Issue, ForgeError>> {
        Box::pin(async move {
            let url = self.project_url(&key.repo, &format!("/issues/{}", key.number))?;
            let bytes = serde_json::to_vec(&serde_json::json!({ "state_event": "reopen" }))
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            let resp = self
                .http
                .send(
                    Method::PUT,
                    &url,
                    Some(&bytes),
                    &[("Content-Type", "application/json")],
                )
                .await?;
            let issue: GitLabIssue = serde_json::from_slice(&resp.body)
                .map_err(|e| ForgeError::Decode(e.to_string()))?;
            Ok(issue.into_issue(&key.repo))
        })
    }

    fn viewer_issue_rights<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<IssueRights, ForgeError>> {
        Box::pin(async move {
            self.validate_repo(&key.repo)?;
            Ok(IssueRights {
                close: true,
                reopen: true,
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
            let note_id = self.strip_prefix(&target.comment_id);
            let base_suffix = match (target.subject.kind, target.kind) {
                (ItemKind::PullRequest, CommentKind::PullRequestBody) => {
                    format!("/merge_requests/{}/award_emoji", target.subject.number)
                }
                (ItemKind::Issue, CommentKind::IssueBody) => {
                    format!("/issues/{}/award_emoji", target.subject.number)
                }
                (ItemKind::PullRequest, _) => format!(
                    "/merge_requests/{}/notes/{note_id}/award_emoji",
                    target.subject.number
                ),
                (ItemKind::Issue, _) => format!(
                    "/issues/{}/notes/{note_id}/award_emoji",
                    target.subject.number
                ),
            };
            let list_url = self.project_url(&target.subject.repo, &base_suffix)?;
            let emoji_name = reaction_to_gitlab_emoji(kind);
            let viewer_login = self.viewer().await.ok().map(|v| v.login);

            if add {
                let _ = self
                    .http
                    .post_json::<_, serde_json::Value>(
                        &list_url,
                        &serde_json::json!({ "name": emoji_name }),
                    )
                    .await?;
            } else {
                let existing: Vec<GitLabAwardEmoji> = self.http.get_json(&list_url).await?;
                if let Some(mine) = existing.into_iter().find(|a| {
                    a.name == emoji_name
                        && viewer_login.as_deref().is_none_or(|v| {
                            a.user
                                .as_ref()
                                .is_some_and(|u| u.username.eq_ignore_ascii_case(v))
                        })
                }) {
                    let del_url = self
                        .project_url(&target.subject.repo, &format!("{base_suffix}/{}", mine.id))?;
                    self.http.send(Method::DELETE, &del_url, None, &[]).await?;
                }
            }

            let refreshed: Vec<GitLabAwardEmoji> = self.http.get_json(&list_url).await?;
            Ok(build_reactions(refreshed, viewer_login.as_deref()))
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
                            .decode(file.content.trim())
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
            let encoded_file = encode_file_path(path);
            let url = self.project_url(repo, &format!("/repository/files/{encoded_file}"))?;
            let bytes = serde_json::to_vec(&serde_json::json!({
                "branch": branch,
                "content": contents,
                "commit_message": message,
                "last_commit_id": expected_head_sha,
            }))
            .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            let resp = self
                .http
                .send(
                    Method::PUT,
                    &url,
                    Some(&bytes),
                    &[("Content-Type", "application/json")],
                )
                .await?;
            let val: serde_json::Value = serde_json::from_slice(&resp.body)
                .map_err(|e| ForgeError::Decode(e.to_string()))?;
            Ok(val["commit_id"]
                .as_str()
                .unwrap_or(expected_head_sha)
                .to_string())
        })
    }
}
