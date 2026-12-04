//! Bitbucket Cloud (REST 2.0) and Bitbucket Data Center (REST 1.0)
//! implementation of `perch-forge`.
//!
//! Validates the forge abstraction against degraded capabilities (no native
//! notifications inbox, no emoji reactions, no repository stars) and two
//! distinct REST dialects (`bitbucket.org/workspace/repo` with SHA-only ref
//! fallback vs self-hosted Data Center `/projects/PROJ/repos/repo` with
//! `refs/pull-requests/<n>/from` and corporate Access proxy support).

mod cloud;
mod common;
mod datacenter;

use cloud::{CloudPr, CloudUser, CloudViewerAccount};
use common::{bb_thread, comment_number, parse_ts};
use datacenter::DcPr;
use http::Method;
use jiff::Timestamp;
use perch_core::{
    ChangeRefSpec, Check, CheckKind, CheckRunState, CheckState, Checks, CommentKind, CommentRef,
    Discussion, DiscussionHandle, ForgeConfig, ForgeId, ForgeKind, GitProtocol, IssueComment,
    ItemKind, MentionableUser, MergeMethods, MergeResult, MergeState, MergeableState, Profile,
    PullEvent, PullRequest, PullRequestOverview, RemoteId, RepoKey, Review, ReviewComment,
    ReviewThreadState, SearchHit, Side, SubjectKey,
};
use perch_forge::{
    AuthScheme, BoxFuture, BrowsePage, BrowseQuery, ChangeStateAction, CiForge, Conditional,
    CreateChangeRequest, Forge, ForgeCapabilities, ForgeError, HttpClient, InlineCommentDraft,
    MergeOptions, ParsedForgeUrl, PostedComment, PostedCommentData, ReviewSubmission,
    ReviewVerdict, SubmittedReview, ViewerIdentity, WebUrlTarget,
};
use serde::Deserialize;

const PR_TEMPLATES: &[&str] = &[".bitbucket/PULL_REQUEST_TEMPLATE.md"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialect {
    Cloud,
    DataCenter,
}

/// Bitbucket Cloud or Bitbucket Data Center provider implementing `Forge`.
pub struct BitbucketForge {
    id: ForgeId,
    dialect: Dialect,
    host: String,
    api_base: String,
    git_username: Option<String>,
    urls: perch_forge::GitRemoteUrls,
    http: HttpClient,
    cached_cloud_viewer: tokio::sync::Mutex<
        Option<(
            Option<perch_forge::CredentialVersion>,
            Option<CloudViewerAccount>,
        )>,
    >,
}

impl BitbucketForge {
    pub fn from_config(config: &ForgeConfig) -> Result<Self, ForgeError> {
        let dialect = match config.connection.kind {
            ForgeKind::BitbucketCloud => Dialect::Cloud,
            ForgeKind::BitbucketDataCenter => Dialect::DataCenter,
            other => {
                return Err(ForgeError::InvalidRequest(format!(
                    "BitbucketForge requires bitbucket_cloud or bitbucket_data_center, got {other:?}"
                )));
            }
        };
        let host = config.connection.host.trim().to_ascii_lowercase();
        let urls = perch_forge::GitRemoteUrls::new(
            &host,
            config.connection.web_base_path.as_deref(),
            config.connection.ssh_user.as_deref(),
            config
                .connection
                .ssh_port
                .or((dialect == Dialect::DataCenter).then_some(7999)),
        )
        .ok_or_else(|| {
            ForgeError::InvalidRequest("invalid Bitbucket repository URL configuration".into())
        })?;
        config
            .connection
            .auth
            .validate(config.connection.kind)
            .map_err(ForgeError::InvalidRequest)?;
        let web = urls.web_base();
        let api_base = config
            .connection
            .api_url
            .as_deref()
            .map(|u| u.trim_end_matches('/').to_owned())
            .unwrap_or_else(|| match dialect {
                Dialect::Cloud if host == "bitbucket.org" => "https://api.bitbucket.org/2.0".into(),
                Dialect::Cloud => format!("{web}/2.0"),
                Dialect::DataCenter => format!("{web}/rest/api/1.0"),
            });
        let scheme = match config.connection.auth.basic_username.as_ref() {
            Some(username) => AuthScheme::Basic {
                username: username.clone(),
            },
            None => AuthScheme::Bearer,
        };
        let git_username = (dialect == Dialect::Cloud).then(|| {
            match config.connection.auth.basic_username.as_deref() {
                Some(email) if email.contains('@') => "x-bitbucket-api-token-auth",
                Some(username) => username,
                None => "x-token-auth",
            }
            .to_owned()
        });
        let dc_root = datacenter::installation_base(&api_base);
        let whoami = format!("{dc_root}/plugins/servlet/applinks/whoami");
        let builds = format!("{dc_root}/rest/build-status/1.0");
        let mut bases = vec![web.as_str(), api_base.as_str()];
        if dialect == Dialect::DataCenter {
            bases.extend([whoami.as_str(), builds.as_str()]);
        }
        let http = HttpClient::new(config, scheme, &bases)?.restrict_to_base_paths();
        Ok(Self {
            id: config.id.clone(),
            dialect,
            host,
            api_base,
            git_username,
            urls,
            http,
            cached_cloud_viewer: Default::default(),
        })
    }

    async fn cloud_viewer_account(&self) -> Option<CloudViewerAccount> {
        if self.dialect != Dialect::Cloud {
            return None;
        }
        let version = self.credential_version();
        {
            let guard = self.cached_cloud_viewer.lock().await;
            if let Some((cached_ver, account)) = guard.as_ref() {
                if *cached_ver == version {
                    return account.clone();
                }
            }
        }
        let account = self
            .http
            .get_json::<CloudUser>(&format!("{}/user", self.api_base))
            .await
            .ok()
            .map(|user| CloudViewerAccount::from_user(&user));
        if self.credential_version() == version {
            *self.cached_cloud_viewer.lock().await = Some((version, account.clone()));
        }
        account
    }

    fn https_clone_prefix(&self) -> &'static str {
        match self.dialect {
            Dialect::Cloud => "",
            Dialect::DataCenter => "scm/",
        }
    }

    fn repo_parts(&self, repo: &RepoKey) -> Result<(String, String), ForgeError> {
        if repo.host() != self.host {
            return Err(ForgeError::InvalidRequest(
                "repository belongs to another Bitbucket host".into(),
            ));
        }
        repo.path()
            .split_once('/')
            .filter(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('/'))
            .map(|(a, b)| {
                (
                    perch_forge::encode_url_path(a),
                    perch_forge::encode_url_path(b),
                )
            })
            .ok_or_else(|| {
                ForgeError::InvalidRequest(format!(
                    "Bitbucket repository path must be `<workspace_or_project>/<repo>`: {}",
                    repo.path()
                ))
            })
    }

    fn subject_url(&self, key: &SubjectKey) -> Result<String, ForgeError> {
        if key.kind != ItemKind::PullRequest || key.number == 0 {
            return Err(ForgeError::InvalidRequest(
                "invalid Bitbucket pull request".into(),
            ));
        }
        Ok(format!("{}/{}", self.pr_base_url(&key.repo)?, key.number))
    }

    fn pr_base_url(&self, repo: &RepoKey) -> Result<String, ForgeError> {
        let (ns, slug) = self.repo_parts(repo)?;
        Ok(match self.dialect {
            Dialect::Cloud => format!("{}/repositories/{ns}/{slug}/pullrequests", self.api_base),
            Dialect::DataCenter => {
                format!("{}/projects/{ns}/repos/{slug}/pull-requests", self.api_base)
            }
        })
    }
}

impl Forge for BitbucketForge {
    fn id(&self) -> &ForgeId {
        &self.id
    }

    fn kind(&self) -> ForgeKind {
        match self.dialect {
            Dialect::Cloud => ForgeKind::BitbucketCloud,
            Dialect::DataCenter => ForgeKind::BitbucketDataCenter,
        }
    }

    fn host(&self) -> &str {
        &self.host
    }

    fn additional_capabilities(&self) -> ForgeCapabilities {
        match self.dialect {
            Dialect::Cloud => {
                ForgeCapabilities::THREAD_RESOLUTION
                    | ForgeCapabilities::DRAFT_TOGGLE
                    | ForgeCapabilities::REVIEW_APPROVE
                    | ForgeCapabilities::REVIEW_REQUEST_CHANGES
                    | ForgeCapabilities::CHANGE_CLOSE
                    | ForgeCapabilities::AUTHOR_CAN_UPDATE_CHANGE
            }
            Dialect::DataCenter => ForgeCapabilities::empty(),
        }
    }

    fn parse_remote_url(&self, raw: &str) -> Option<RepoKey> {
        let key = self.urls.parse_remote_url(raw, self.https_clone_prefix())?;
        self.repo_parts(&key).ok()?;
        Some(key)
    }

    fn clone_url(&self, repo: &RepoKey, protocol: GitProtocol) -> String {
        self.urls
            .clone_url(repo, protocol, self.https_clone_prefix())
    }

    fn web_url(&self, target: &WebUrlTarget) -> String {
        let web = self.urls.web_base();
        let repo_url = |r: &RepoKey| {
            let (namespace, slug) = self.repo_parts(r).ok()?;
            Some(match self.dialect {
                Dialect::Cloud => format!("{web}/{namespace}/{slug}"),
                Dialect::DataCenter => format!("{web}/projects/{namespace}/repos/{slug}"),
            })
        };
        match target {
            WebUrlTarget::Repo(repo) => repo_url(repo),
            WebUrlTarget::Subject(key) => {
                repo_url(&key.repo).map(|r| format!("{r}/pull-requests/{}", key.number))
            }
            WebUrlTarget::Commit { repo, sha } => {
                repo_url(repo).map(|r| format!("{r}/commits/{}", perch_forge::encode_url_path(sha)))
            }
            WebUrlTarget::FileLines {
                repo,
                commit,
                path,
                start_line,
                line,
            } => repo_url(repo).map(|r| {
                let path = perch_core::comments::encoded_file_path(path);
                let range = if start_line == line {
                    line.to_string()
                } else {
                    format!("{start_line}-{line}")
                };
                let commit = perch_forge::encode_url_path(commit);
                match self.dialect {
                    Dialect::Cloud => format!("{r}/src/{commit}/{path}#lines-{range}"),
                    Dialect::DataCenter => format!("{r}/browse/{path}?at={commit}#{range}"),
                }
            }),
            WebUrlTarget::User(login) => {
                let user = perch_forge::encode_url_path(login);
                Some(match self.dialect {
                    Dialect::Cloud => format!("{web}/{user}"),
                    Dialect::DataCenter => format!("{web}/users/{user}"),
                })
            }
            WebUrlTarget::Pipeline { repo, id } => repo_url(repo).map(|r| match self.dialect {
                Dialect::Cloud => format!("{r}/pipelines/results/{id}"),
                Dialect::DataCenter => r,
            }),
        }
        .unwrap_or_default()
    }

    fn parse_web_url(&self, raw: &str) -> Option<ParsedForgeUrl> {
        let url = perch_forge::web::browser_url(raw)?;
        perch_forge::web::subject(&self.urls, self.kind(), &url)
    }

    fn change_ref_spec(
        &self,
        number: u64,
        head_sha: &str,
    ) -> Result<ChangeRefSpec, perch_core::ChangeRefError> {
        if head_sha.len() != 40 {
            return Err(perch_core::ChangeRefError::InvalidSha);
        }
        match self.dialect {
            Dialect::Cloud => ChangeRefSpec::sha_only(head_sha),
            Dialect::DataCenter => ChangeRefSpec::bitbucket_datacenter(number, head_sha),
        }
    }

    fn template_paths(&self, kind: ItemKind) -> &'static [&'static str] {
        match kind {
            ItemKind::PullRequest => PR_TEMPLATES,
            ItemKind::Issue => &[],
        }
    }

    fn git_credential_username(&self) -> Option<std::borrow::Cow<'_, str>> {
        self.git_username.as_deref().map(Into::into)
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
            match self.dialect {
                Dialect::Cloud => {
                    let version = self.credential_version();
                    let u: CloudUser = self
                        .http
                        .get_json(&format!("{}/user", self.api_base))
                        .await?;
                    let account = CloudViewerAccount::from_user(&u);
                    if self.credential_version() == version {
                        *self.cached_cloud_viewer.lock().await = Some((version, Some(account)));
                    }
                    Ok(ViewerIdentity {
                        login: u
                            .username
                            .or(u.nickname)
                            .filter(|s| !s.trim().is_empty())
                            .ok_or_else(|| {
                                ForgeError::Decode("Bitbucket user has no login".into())
                            })?,
                        name: u.display_name,
                        avatar_url: None,
                    })
                }
                Dialect::DataCenter => self.dc_viewer().await,
            }
        })
    }

    fn profile<'a>(
        &'a self,
        _login: &'a str,
    ) -> BoxFuture<'a, Result<Option<Profile>, ForgeError>> {
        Box::pin(async { Ok(None) })
    }

    fn authenticates_media(&self, url: &str) -> bool {
        self.http.authenticates_media(url)
    }

    fn link_preview<'a>(
        &'a self,
        target: &'a perch_forge::preview::Target,
    ) -> BoxFuture<'a, Result<Option<perch_forge::preview::Preview>, ForgeError>> {
        use perch_forge::preview::{Preview, Target};
        Box::pin(async move {
            let Target::ChangeRequest { repo, number } = target else {
                return Ok(None);
            };
            let key = SubjectKey::new(repo.clone(), ItemKind::PullRequest, *number);
            let url = self.subject_url(&key)?;
            let web = self.web_url(&WebUrlTarget::Subject(key));
            let result = async {
                let (pull, body, created, comments) = match self.dialect {
                    Dialect::Cloud => {
                        let mut pr: CloudPr = self.http.get_json(&url).await?;
                        let body = pr.description.take().unwrap_or_default();
                        let created = parse_ts(pr.created_on.as_deref());
                        let comments = pr.comment_count;
                        (pr.into_pull_request(repo, web)?, body, created, comments)
                    }
                    Dialect::DataCenter => {
                        let mut pr: DcPr = self.http.get_json(&url).await?;
                        let body = pr.description.take().unwrap_or_default();
                        let created = pr
                            .created_date
                            .and_then(|t| Timestamp::from_millisecond(t).ok());
                        (pr.into_pull_request(repo, web)?, body, created, 0)
                    }
                };
                if pull.number != *number {
                    return Err(ForgeError::Decode(
                        "Bitbucket returned a different pull request".into(),
                    ));
                }
                Ok(Some(Preview::pull_request(pull, &body, created, comments)))
            }
            .await;
            match result {
                Err(ForgeError::NotFound(_)) => Ok(None),
                other => other,
            }
        })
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
        Box::pin(async move {
            let url = self.subject_url(key)?;
            let web = self.web_url(&WebUrlTarget::Subject(key.clone()));
            match self.dialect {
                Dialect::Cloud => {
                    let pr: CloudPr = self.http.get_json(&url).await?;
                    if pr.id != key.number {
                        return Err(ForgeError::Decode(
                            "Bitbucket returned a different pull request".into(),
                        ));
                    }
                    self.cloud_pull(&key.repo, pr, web).await
                }
                Dialect::DataCenter => {
                    let pr: DcPr = self.http.get_json(&url).await?;
                    if pr.id != key.number {
                        return Err(ForgeError::Decode(
                            "Bitbucket returned a different pull request".into(),
                        ));
                    }
                    pr.into_pull_request(&key.repo, web)
                }
            }
        })
    }

    fn fetch_change_overview<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<PullRequestOverview, ForgeError>> {
        Box::pin(async move {
            let pr = self.fetch_change_request(key).await?;
            let checks = self.fetch_checks(key, &pr.head_sha).await?;
            Ok(PullRequestOverview {
                head_sha: pr.head_sha,
                mergeable: MergeableState::Unknown,
                merge_state: MergeState::Unknown,
                review_decision: None,
                viewer_can_merge_as_admin: false,
                viewer_can_merge: None,
                viewer_can_update_change: None,
                viewer_permission: None,
                allowed_merge_methods: MergeMethods {
                    merge: false,
                    squash: false,
                    rebase: false,
                },
                checks,
                squash_message: perch_core::CommitMessage::default(),
                merge_message: perch_core::CommitMessage::default(),
                cross_repository: pr.head_repo.as_ref().is_some_and(|head| head != &key.repo),
                maintainer_can_modify: false,
            })
        })
    }

    fn find_change_for_branch<'a>(
        &'a self,
        _repo: &'a RepoKey,
        _head_repo: &'a RepoKey,
        _branch: &'a str,
        _etag: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<Option<PullRequest>>, ForgeError>> {
        Box::pin(async {
            Ok(Conditional::Changed {
                value: None,
                validator: None,
            })
        })
    }

    fn create_change_request(
        &self,
        req: CreateChangeRequest,
    ) -> BoxFuture<'_, Result<PullRequest, ForgeError>> {
        Box::pin(async move {
            let url = self.pr_base_url(&req.repo)?;
            if req.head_repo.as_ref().is_some_and(|head| head != &req.repo) {
                return Err(ForgeError::Unsupported(
                    "creating cross-repository Bitbucket pull requests",
                ));
            }
            if self.dialect == Dialect::DataCenter && req.draft {
                return Err(ForgeError::Unsupported(
                    "draft Bitbucket Data Center pull requests",
                ));
            }
            let payload = match self.dialect {
                Dialect::Cloud => serde_json::json!({
                    "title": req.title,
                    "description": req.body,
                    "source": { "branch": { "name": req.head_branch } },
                    "destination": { "branch": { "name": req.base_branch } },
                    "draft": req.draft,
                }),
                Dialect::DataCenter => serde_json::json!({
                    "title": req.title,
                    "description": req.body,
                    "fromRef": { "id": format!("refs/heads/{}", req.head_branch) },
                    "toRef": { "id": format!("refs/heads/{}", req.base_branch) },
                }),
            };
            match self.dialect {
                Dialect::Cloud => {
                    let pr: CloudPr = self.http.post_json(&url, &payload).await?;
                    let web = self.web_url(&WebUrlTarget::Subject(SubjectKey::new(
                        req.repo.clone(),
                        ItemKind::PullRequest,
                        pr.id,
                    )));
                    self.cloud_pull(&req.repo, pr, web).await
                }
                Dialect::DataCenter => {
                    let pr: DcPr = self.http.post_json(&url, &payload).await?;
                    let web = self.web_url(&WebUrlTarget::Subject(SubjectKey::new(
                        req.repo.clone(),
                        ItemKind::PullRequest,
                        pr.id,
                    )));
                    pr.into_pull_request(&req.repo, web)
                }
            }
        })
    }

    fn update_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
        body: &'a str,
    ) -> BoxFuture<'a, Result<perch_forge::UpdatedDescription, ForgeError>> {
        Box::pin(async move {
            let base = self.pr_base_url(&key.repo)?;
            if key.kind != ItemKind::PullRequest || key.number == 0 {
                return Err(ForgeError::InvalidRequest(
                    "invalid Bitbucket pull request".into(),
                ));
            }
            if self.dialect == Dialect::DataCenter {
                return Err(ForgeError::Unsupported(
                    "versioned Bitbucket Data Center description edits",
                ));
            }
            #[derive(Deserialize)]
            struct Answer {
                id: u64,
                description: String,
                updated_on: Option<Timestamp>,
            }
            let answer: Answer = self
                .http
                .put_json(
                    &format!("{base}/{}", key.number),
                    &serde_json::json!({"description": body}),
                )
                .await?;
            if answer.id != key.number {
                return Err(ForgeError::Decode(
                    "Bitbucket answered with a different pull request".into(),
                ));
            }
            Ok(perch_forge::UpdatedDescription {
                body: answer.description,
                updated_at: answer.updated_on,
            })
        })
    }

    fn merge_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
        _opts: MergeOptions,
    ) -> BoxFuture<'a, Result<MergeResult, ForgeError>> {
        Box::pin(async move {
            self.repo_parts(&key.repo)?;
            // Cloud takes no expected head. Data Center accepts a PR metadata
            // version but does not promise that it guards the Git source ref.
            Err(ForgeError::Unsupported("merging a verified Bitbucket head"))
        })
    }

    fn set_change_state<'a>(
        &'a self,
        key: &'a SubjectKey,
        action: ChangeStateAction,
    ) -> BoxFuture<'a, Result<Option<PullRequest>, ForgeError>> {
        Box::pin(async move {
            if self.dialect == Dialect::DataCenter {
                return Err(ForgeError::Unsupported(
                    "versioned Data Center state transitions",
                ));
            }
            if matches!(action, ChangeStateAction::Reopen) {
                return Err(ForgeError::Unsupported(
                    "reopening a Bitbucket Cloud pull request",
                ));
            }
            let url = format!("{}/decline", self.subject_url(key)?);
            self.http.send(Method::POST, &url, None, &[]).await?;
            Ok(None)
        })
    }

    fn set_change_draft<'a>(
        &'a self,
        key: &'a SubjectKey,
        draft: bool,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            if self.dialect == Dialect::DataCenter {
                return Err(ForgeError::Unsupported(
                    "Bitbucket Data Center draft toggle",
                ));
            }
            let url = self.subject_url(key)?;
            let bytes = serde_json::to_vec(&serde_json::json!({ "draft": draft }))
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
        _key: &'a SubjectKey,
        _reviewers: &'a [String],
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async { Err(ForgeError::Unsupported("set_requested_reviewers")) })
    }

    fn fetch_discussion<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<Discussion, ForgeError>> {
        Box::pin(async move {
            match self.dialect {
                Dialect::Cloud => self.cloud_discussion(key).await,
                Dialect::DataCenter => {
                    let pr: DcPr = self.http.get_json(&self.subject_url(key)?).await?;
                    let body_id = format!("bb:pr:{}", key.number);
                    Ok(Discussion {
                        remote_id: Some(perch_core::RemoteId::new(&body_id)),
                        handle: Some(perch_core::RemoteHandle::new(&body_id)),
                        body: pr.description.unwrap_or_default(),
                        ..Default::default()
                    })
                }
            }
        })
    }

    fn fetch_timeline<'a>(
        &'a self,
        _key: &'a SubjectKey,
        _reviews: &'a [Review],
    ) -> BoxFuture<'a, Result<Vec<PullEvent>, ForgeError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn create_conversation_comment<'a>(
        &'a self,
        key: &'a SubjectKey,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            let url = format!("{}/comments", self.subject_url(key)?);
            let payload = match self.dialect {
                Dialect::Cloud => serde_json::json!({ "content": { "raw": body } }),
                Dialect::DataCenter => serde_json::json!({ "text": body }),
            };
            let val: serde_json::Value = self.http.post_json(&url, &payload).await?;
            self.posted(key, val, body, CommentKind::Conversation, None, None)
                .await
        })
    }

    fn create_inline_comment<'a>(
        &'a self,
        key: &'a SubjectKey,
        draft: InlineCommentDraft,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            let url = format!("{}/comments", self.subject_url(key)?);
            validate_inline_draft(&draft)?;
            let payload = match self.dialect {
                Dialect::Cloud => {
                    let mut inline = serde_json::json!({ "path": draft.anchor.path });
                    if let Some(line) = draft.anchor.line {
                        let (field, other) = match draft.anchor.side {
                            Side::Left => ("from", "to"),
                            Side::Right => ("to", "from"),
                        };
                        inline[field] = line.into();
                        if let Some(opposite) = draft.anchor.opposite_line {
                            inline[other] = opposite.into();
                        }
                    }
                    serde_json::json!({"content": {"raw": draft.body}, "inline": inline})
                }
                Dialect::DataCenter => {
                    let mut anchor = serde_json::json!({"path":draft.anchor.path});
                    if let Some(line) = draft.anchor.line {
                        let (file_type, line_type) = match draft.anchor.side {
                            Side::Left => ("FROM", "REMOVED"),
                            Side::Right => ("TO", "ADDED"),
                        };
                        anchor["line"] = line.into();
                        anchor["fileType"] = file_type.into();
                        anchor["lineType"] = if draft.anchor.opposite_line.is_some() {
                            "CONTEXT"
                        } else {
                            line_type
                        }
                        .into();
                    }
                    serde_json::json!({"text": draft.body, "anchor": anchor})
                }
            };
            let val: serde_json::Value = self.http.post_json(&url, &payload).await?;
            self.posted(
                key,
                val,
                &draft.body,
                if draft.anchor.line.is_some() {
                    CommentKind::Line
                } else {
                    CommentKind::FileComment
                },
                None,
                Some(&draft.anchor),
            )
            .await
        })
    }

    fn reply_to_discussion<'a>(
        &'a self,
        discussion: &'a DiscussionHandle,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            let key = &discussion.subject;
            let parent_id = self.discussion_root(discussion)?;
            let url = format!("{}/comments", self.subject_url(key)?);
            let payload = match self.dialect {
                Dialect::Cloud => serde_json::json!({
                    "content": { "raw": body },
                    "parent": { "id": parent_id },
                }),
                Dialect::DataCenter => serde_json::json!({
                    "text": body,
                    "parent": { "id": parent_id },
                }),
            };
            let mut val: serde_json::Value = self.http.post_json(&url, &payload).await?;
            let field = match self.dialect {
                Dialect::Cloud => "inline",
                Dialect::DataCenter => "anchor",
            };
            // Bitbucket often omits the anchor on replies. Read the root to
            // retain both the file/line distinction and the original position.
            if !val[field].is_object() {
                let version = self.credential_version();
                if let Ok(parent) = self
                    .http
                    .get_json::<serde_json::Value>(&format!("{url}/{parent_id}"))
                    .await
                {
                    if self.credential_version() == version
                        && parent["id"].as_u64() == Some(parent_id)
                        && parent[field].is_object()
                    {
                        val[field] = parent[field].clone();
                    }
                }
            }
            let pos = &val[field];
            let kind = if !pos.is_object() {
                CommentKind::Conversation
            } else if pos["line"].is_u64() || pos["from"].is_u64() || pos["to"].is_u64() {
                CommentKind::Line
            } else {
                CommentKind::FileComment
            };
            self.posted(key, val, body, kind, Some(&bb_thread(key, parent_id)), None)
                .await
        })
    }

    fn update_comment<'a>(
        &'a self,
        target: &'a CommentRef,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            if target.kind == CommentKind::PullRequestBody {
                if target.comment_id.as_str() != format!("bb:pr:{}", target.subject.number) {
                    return Err(ForgeError::InvalidRequest(
                        "incorrect Bitbucket description identity".into(),
                    ));
                }
                let updated = self.update_change_request(&target.subject, body).await?;
                return Ok(PostedComment {
                    target: target.clone(),
                    data: None,
                    body: updated.body,
                    html_url: None,
                    subject_updated_at: updated.updated_at,
                });
            }
            if self.dialect == Dialect::DataCenter {
                return Err(ForgeError::Unsupported(
                    "versioned Bitbucket Data Center comment mutation",
                ));
            }
            let id = comment_number(&target.comment_id)?;
            if target.native_id.is_some_and(|n| n != id)
                || target
                    .discussion
                    .as_ref()
                    .is_some_and(|d| d.subject != target.subject)
            {
                return Err(ForgeError::InvalidRequest(
                    "inconsistent Bitbucket comment identity".into(),
                ));
            }
            let url = format!("{}/comments/{id}", self.subject_url(&target.subject)?);
            let payload = serde_json::json!({"content":{"raw":body}});
            let bytes = serde_json::to_vec(&payload)
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            let response = self
                .http
                .send(
                    Method::PUT,
                    &url,
                    Some(&bytes),
                    &[("Content-Type", "application/json")],
                )
                .await?;
            let value = serde_json::from_slice::<serde_json::Value>(&response.body)
                .ok()
                .filter(|v| v["id"].as_u64() == Some(id));
            let body = value
                .as_ref()
                .and_then(|v| v.pointer("/content/raw").or_else(|| v.get("text")))
                .and_then(|v| v.as_str())
                .unwrap_or(body)
                .to_owned();
            let html_url = value
                .as_ref()
                .and_then(|v| v.pointer("/links/html/href")?.as_str())
                .map(str::to_owned);
            Ok(PostedComment {
                target: target.clone(),
                data: None,
                body,
                html_url,
                subject_updated_at: None,
            })
        })
    }

    fn delete_comment<'a>(
        &'a self,
        target: &'a CommentRef,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            if self.dialect == Dialect::DataCenter {
                return Err(ForgeError::Unsupported(
                    "versioned Bitbucket Data Center comment mutation",
                ));
            }
            let id = comment_number(&target.comment_id)?;
            if target.kind == CommentKind::PullRequestBody
                || target.native_id.is_some_and(|n| n != id)
                || target
                    .discussion
                    .as_ref()
                    .is_some_and(|d| d.subject != target.subject)
            {
                return Err(ForgeError::InvalidRequest(
                    "inconsistent Bitbucket comment identity".into(),
                ));
            }
            let url = format!("{}/comments/{id}", self.subject_url(&target.subject)?);
            self.http.send(Method::DELETE, &url, None, &[]).await?;
            Ok(())
        })
    }

    fn set_discussion_resolved<'a>(
        &'a self,
        discussion: &'a DiscussionHandle,
        resolved: bool,
    ) -> BoxFuture<'a, Result<bool, ForgeError>> {
        Box::pin(async move {
            if self.dialect == Dialect::DataCenter {
                return Err(ForgeError::Unsupported(
                    "Bitbucket Data Center comment resolution",
                ));
            }
            let key = &discussion.subject;
            let id = self.discussion_root(discussion)?;
            let url = format!("{}/comments/{id}/resolve", self.subject_url(key)?);
            let method = if resolved {
                Method::POST
            } else {
                Method::DELETE
            };
            self.http.send(method, &url, None, &[]).await?;
            Ok(resolved)
        })
    }

    fn submit_review<'a>(
        &'a self,
        key: &'a SubjectKey,
        review: ReviewSubmission,
    ) -> BoxFuture<'a, Result<SubmittedReview, ForgeError>> {
        Box::pin(async move {
            self.subject_url(key)?;
            if self.dialect == Dialect::DataCenter && review.verdict != ReviewVerdict::Comment {
                return Err(ForgeError::Unsupported("Data Center participant verdicts"));
            }
            for draft in &review.comments {
                validate_inline_draft(draft)?;
            }
            let mut submitted = SubmittedReview::default();
            let remaining = async {
                for draft in review.comments {
                    submitted
                        .comments
                        .push(self.create_inline_comment(key, draft).await?);
                }
                if let Some(body) = review
                    .body
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    submitted.summary = Some(self.create_conversation_comment(key, body).await?);
                }
                let base = format!("{}/{}", self.pr_base_url(&key.repo)?, key.number);
                match review.verdict {
                    ReviewVerdict::Approve => {
                        self.http
                            .send(Method::POST, &format!("{base}/approve"), None, &[])
                            .await?;
                    }
                    ReviewVerdict::RequestChanges => {
                        self.http
                            .send(Method::POST, &format!("{base}/request-changes"), None, &[])
                            .await?;
                    }
                    ReviewVerdict::Comment => {}
                }
                Ok::<_, ForgeError>(())
            }
            .await;
            if let Err(e) = remaining {
                if submitted.comments.is_empty() && submitted.summary.is_none() {
                    return Err(e);
                }
                submitted.warning = Some(e.to_string());
            }
            Ok(submitted)
        })
    }

    fn validate_browse(&self, query: &BrowseQuery) -> Result<(), ForgeError> {
        if query.kind == Some(ItemKind::Issue) {
            return Err(ForgeError::Unsupported("Bitbucket issue browse"));
        }
        if query.repos.is_empty() {
            return Err(ForgeError::Unsupported(
                "Bitbucket browse requires a repository",
            ));
        }
        if query.involvement != perch_forge::Involvement::Any
            || query.text.as_deref().is_some_and(|s| !s.trim().is_empty())
        {
            return Err(ForgeError::Unsupported(
                "Bitbucket text and involvement filters",
            ));
        }
        Ok(())
    }

    fn browse<'a>(
        &'a self,
        query: &'a BrowseQuery,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BrowsePage, ForgeError>> {
        Box::pin(self.browse_prs(query, cursor))
    }

    fn mentionable_users<'a>(
        &'a self,
        _repo: &'a RepoKey,
        _prefix: &'a str,
    ) -> BoxFuture<'a, Result<Vec<MentionableUser>, ForgeError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn ci(&self) -> Option<&dyn CiForge> {
        Some(self)
    }
}

fn validate_inline_draft(draft: &InlineCommentDraft) -> Result<(), ForgeError> {
    if draft
        .anchor
        .start_line
        .is_some_and(|s| Some(s) != draft.anchor.line)
    {
        return Err(ForgeError::Unsupported("multi-line Bitbucket comment"));
    }
    Ok(())
}
