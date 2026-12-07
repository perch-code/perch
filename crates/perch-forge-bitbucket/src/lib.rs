//! Bitbucket Cloud (REST 2.0) and Bitbucket Data Center (REST 1.0)
//! implementation of `perch-forge`.
//!
//! Cloud fetches pull request heads by commit SHA, with branch transport for
//! forks. Data Center serves named pull request refs and can sit behind an
//! authenticated access proxy.

mod cloud;
mod common;
mod datacenter;
mod dc_lifecycle;
mod dc_repository;
mod dc_reviews;
mod extended;

use cloud::{CloudPr, CloudUser};
use common::parse_ts;
use datacenter::DcPr;
use http::Method;
use jiff::Timestamp;
use perch_core::BitbucketAccount;
use perch_core::{
    ChangeRefSpec, Check, CheckKind, CheckRunState, CheckState, Checks, CommentKind, CommentRef,
    Discussion, ForgeConfig, ForgeId, ForgeKind, GitProtocol, IssueComment, ItemKind,
    MentionableUser, MergeMethods, MergeState, MergeableState, Profile, PullEvent, PullRequest,
    PullRequestOverview, RemoteId, RepoKey, Review, ReviewComment, ReviewThreadState, SearchHit,
    Side, SubjectKey, ThreadRef,
};
use perch_forge::{
    AuthScheme, BoxFuture, BrowsePage, BrowseQuery, ChangeStateAction, ChangeStateFeatures,
    ChangeStateForge, CiForge, Conditional, CoreFeatures, CreateChangeRequest, Forge, ForgeError,
    HttpClient, InlineCommentDraft, MergeForge, ParsedForgeUrl, PostedComment, PostedCommentData,
    ReviewFeatures, ReviewSubmission, ReviewVerdict, SubmittedReview, ThreadResolutionForge,
    ViewerIdentity, WebUrlTarget,
};
use serde::Deserialize;

const PR_TEMPLATES: &[&str] = &[".bitbucket/PULL_REQUEST_TEMPLATE.md"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialect {
    Cloud,
    DataCenter,
}

/// Bitbucket Cloud or Bitbucket Data Center provider implementing `Forge`.
///
/// Core features and optional traits reflect the configured dialect. Data
/// Center probes its server version for draft and automatic merge support.
pub struct BitbucketForge {
    id: ForgeId,
    dialect: Dialect,
    host: String,
    api_base: String,
    plain_http: bool,
    dc_review_lock: tokio::sync::Mutex<()>,
    dc_feature_level: std::sync::atomic::AtomicU8,
    git_username: Option<String>,
    urls: perch_forge::GitRemoteUrls,
    http: HttpClient,
    cloud_profiles: std::sync::Mutex<cloud::CloudProfiles>,
    cloud_memberships:
        tokio::sync::Mutex<std::collections::HashMap<String, cloud::WorkspaceMembers>>,
    cloud_browse_epoch: std::sync::atomic::AtomicU64,
    cloud_browse_pages: tokio::sync::Mutex<std::collections::VecDeque<common::CachedCloudBrowse>>,
    cloud_accessible_repos: tokio::sync::Mutex<Option<cloud::CloudAccessibleRepos>>,
    cached_cloud_viewer: tokio::sync::Mutex<
        Option<(
            Option<perch_forge::CredentialVersion>,
            Option<BitbucketAccount>,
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
                .or((dialect == Dialect::DataCenter)
                    .then_some(perch_forge::web::BITBUCKET_DC_SSH_PORT)),
        )
        .ok_or_else(|| {
            ForgeError::InvalidRequest("invalid Bitbucket repository URL configuration".into())
        })?;
        config
            .connection
            .auth
            .validate(config.connection.kind)
            .map_err(ForgeError::InvalidRequest)?;
        let plain_http = config.connection.uses_plain_http();
        let web = perch_forge::web::dialect(config.connection.kind).web_base(&urls, plain_http);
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
        let http = if dialect == Dialect::DataCenter {
            http.with_bitbucket_dc_permissions()
        } else {
            http
        };
        Ok(Self {
            id: config.id.clone(),
            dialect,
            host,
            api_base,
            plain_http,
            dc_review_lock: Default::default(),
            dc_feature_level: std::sync::atomic::AtomicU8::new(2),
            git_username,
            urls,
            http,
            cloud_profiles: Default::default(),
            cloud_memberships: Default::default(),
            cloud_browse_epoch: std::sync::atomic::AtomicU64::new(0),
            cloud_browse_pages: Default::default(),
            cloud_accessible_repos: Default::default(),
            cached_cloud_viewer: Default::default(),
        })
    }

    async fn cloud_viewer_account(&self) -> Option<BitbucketAccount> {
        if self.dialect != Dialect::Cloud {
            return None;
        }
        self.http.resolve_credentials().await.ok()?;
        let mut guard = self.cached_cloud_viewer.lock().await;
        let version = self.credential_version();
        if let Some((cached_ver, account)) = guard.as_ref() {
            if *cached_ver == version {
                return account.clone();
            }
        }
        let account = match self
            .http
            .get_json::<CloudUser>(&format!("{}/user", self.api_base))
            .await
            .map_err(ForgeError::from)
        {
            Ok(user) => Some(user.account),
            Err(ForgeError::Forbidden(_) | ForgeError::NotFound(_)) => None,
            Err(_) => return None,
        };
        if self.credential_version() != version {
            return None;
        }
        *guard = Some((version, account.clone()));
        account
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
            .map(|(owner, slug)| {
                let encode = |part: &str| match self.dialect {
                    Dialect::Cloud => perch_forge::encode_url_path(&part.to_ascii_lowercase()),
                    Dialect::DataCenter => perch_forge::encode_url_path(part),
                };
                (encode(owner), encode(slug))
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

    /// One struct serves Cloud and Data Center, so what it supports is
    /// decided by the configured dialect at runtime rather than by type.
    fn core_features(&self) -> CoreFeatures {
        match self.dialect {
            Dialect::Cloud => CoreFeatures {
                browse_involvement: true,
                browse_mentions: false,
                browse_assigned: false,
                browse_text: true,
                browse_all_repos: true,
                cross_repo_change_request: true,
                author_can_update_change: true,
                inline_multiline_comments: true,
                suggestions: true,
                edit_description: true,
                edit_comments: true,
                delete_comments: true,
                review: ReviewFeatures {
                    approve: true,
                    request_changes: true,
                    batch: false,
                },
            },
            Dialect::DataCenter => CoreFeatures {
                browse_involvement: true,
                browse_mentions: false,
                browse_assigned: false,
                browse_text: true,
                browse_all_repos: true,
                cross_repo_change_request: true,
                author_can_update_change: true,
                inline_multiline_comments: false,
                suggestions: true,
                edit_description: true,
                edit_comments: true,
                delete_comments: true,
                review: ReviewFeatures {
                    approve: true,
                    request_changes: true,
                    batch: true,
                },
            },
        }
    }

    fn parse_remote_url(&self, raw: &str) -> Option<RepoKey> {
        perch_forge::web::dialect(self.kind()).parse_remote_url(&self.urls, raw)
    }

    fn clone_url(&self, repo: &RepoKey, protocol: GitProtocol) -> String {
        perch_forge::web::dialect(self.kind()).clone_url(
            &self.urls,
            repo,
            protocol,
            self.plain_http,
        )
    }

    fn web_url(&self, target: &WebUrlTarget) -> String {
        perch_forge::web::dialect(self.kind()).web_url(&self.urls, self.plain_http, target)
    }

    fn parse_web_url(&self, raw: &str) -> Option<ParsedForgeUrl> {
        let url = perch_forge::web::browser_url(raw)?;
        let subject = perch_forge::web::dialect(self.kind()).parse_web_url(&self.urls, &url)?;
        let fragment = url.fragment().and_then(|f| f.strip_prefix("comment-"));
        let query = (self.kind() == ForgeKind::BitbucketDataCenter)
            .then(|| url.query_pairs().find(|(key, _)| key == "commentId"))
            .flatten();
        let comment_id = query
            .as_ref()
            .map(|(_, value)| value.as_ref())
            .or(fragment)
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|&id| id > 0)
            .map(|id| perch_core::RemoteId::new(format!("bb:comment:{id}")));
        Some(ParsedForgeUrl {
            subject,
            comment_id,
        })
    }

    fn change_ref_spec(
        &self,
        number: u64,
        head_sha: &str,
    ) -> Result<ChangeRefSpec, perch_core::ChangeRefError> {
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

    fn probe_capabilities(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if self.dialect == Dialect::DataCenter {
                self.probe_dc_version().await;
            }
        })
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
                    self.remember_cloud_users(None, std::iter::once(&u));
                    let avatar_url = u.avatar();
                    let account = u.account;
                    if self.credential_version() == version {
                        *self.cached_cloud_viewer.lock().await =
                            Some((version, Some(account.clone())));
                    }
                    Ok(ViewerIdentity {
                        bitbucket_account: Some(account),
                        login: u
                            .username
                            .or(u.nickname)
                            .filter(|s| !s.trim().is_empty())
                            .ok_or_else(|| {
                                ForgeError::Decode("Bitbucket user has no login".into())
                            })?,
                        name: u.display_name,
                        avatar_url,
                    })
                }
                Dialect::DataCenter => self.dc_viewer().await,
            }
        })
    }

    fn profile<'a>(&'a self, login: &'a str) -> BoxFuture<'a, Result<Option<Profile>, ForgeError>> {
        Box::pin(async move {
            match self.dialect {
                Dialect::Cloud => self.cloud_profile(login).await,
                Dialect::DataCenter => self.dc_profile(login).await,
            }
        })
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
                let preview = match self.dialect {
                    Dialect::Cloud => self.cloud_preview(target).await,
                    Dialect::DataCenter => self.dc_preview(target).await,
                };
                return match preview {
                    Err(ForgeError::NotFound(_)) => Ok(None),
                    other => other,
                };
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
                    let mut pull = self.cloud_pull(&key.repo, pr, web).await?;
                    self.cloud_diffstat(&mut pull).await?;
                    Ok(pull)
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
            match self.dialect {
                Dialect::Cloud => self.cloud_overview(key).await,
                Dialect::DataCenter => self.dc_overview(key).await,
            }
        })
    }

    fn find_change_for_branch<'a>(
        &'a self,
        repo: &'a RepoKey,
        head_repo: &'a RepoKey,
        branch: &'a str,
        etag: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<Option<PullRequest>>, ForgeError>> {
        Box::pin(async move {
            self.repo_parts(head_repo)?;
            let pull = match self.dialect {
                Dialect::Cloud => self.cloud_find_change(repo, head_repo, branch).await?,
                Dialect::DataCenter => self.dc_find_change(repo, head_repo, branch).await?,
            };
            Conditional::from_snapshot(pull, etag)
        })
    }

    fn create_change_request(
        &self,
        req: CreateChangeRequest,
    ) -> BoxFuture<'_, Result<PullRequest, ForgeError>> {
        Box::pin(async move {
            let url = self.pr_base_url(&req.repo)?;
            if !self.core_features().cross_repo_change_request
                && req.head_repo.as_ref().is_some_and(|head| head != &req.repo)
            {
                return Err(ForgeError::Unsupported(
                    "creating cross-repository Bitbucket pull requests",
                ));
            }
            if req.draft && !ChangeStateForge::features(self).draft {
                return Err(ForgeError::Unsupported(
                    "draft Bitbucket Data Center pull requests",
                ));
            }
            let payload = match self.dialect {
                Dialect::Cloud => {
                    let mut source = serde_json::json!({"branch":{"name":req.head_branch}});
                    if let Some(head) = req.head_repo.as_ref().filter(|h| *h != &req.repo) {
                        self.repo_parts(head)?;
                        source["repository"] = serde_json::json!({"full_name":head.path()});
                    }
                    serde_json::json!({"title":req.title,"description":req.body,"source":source,"destination":{"branch":{"name":req.base_branch}},"draft":req.draft})
                }
                Dialect::DataCenter => self.dc_create_payload(&req)?,
            };
            match self.dialect {
                Dialect::Cloud => {
                    let pr: CloudPr = self.http.post_json(&url, &payload).await?;
                    self.invalidate_cloud_browse_cache().await;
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
            if self.dialect == Dialect::DataCenter {
                return self.dc_update_description(key, body).await;
            }
            let version = self.cloud_credentials().await?;
            let answer = self
                .cloud_update_pr(key, serde_json::json!({"description":body}), version)
                .await?;
            Ok(perch_forge::UpdatedDescription {
                body: answer.description.unwrap_or_default(),
                updated_at: answer.updated_on.as_deref().and_then(|v| v.parse().ok()),
            })
        })
    }

    fn fetch_discussion<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<Discussion, ForgeError>> {
        Box::pin(async move {
            match self.dialect {
                Dialect::Cloud => self.cloud_discussion(key).await,
                Dialect::DataCenter => self.dc_discussion(key).await,
            }
        })
    }

    fn fetch_timeline<'a>(
        &'a self,
        key: &'a SubjectKey,
        _reviews: &'a [Review],
    ) -> BoxFuture<'a, Result<Vec<PullEvent>, ForgeError>> {
        Box::pin(async move {
            match self.dialect {
                Dialect::Cloud => self.cloud_timeline(key).await,
                Dialect::DataCenter => self.dc_timeline(key).await,
            }
        })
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
            self.validate_inline_draft(&draft)?;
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
                    if let Some(start) = draft.anchor.start_line {
                        let start_side = draft.anchor.start_side.unwrap_or(draft.anchor.side);
                        let (field, other) = match start_side {
                            Side::Left => ("start_from", "start_to"),
                            Side::Right => ("start_to", "start_from"),
                        };
                        inline[field] = start.into();
                        if let Some(opposite) = draft.anchor.start_opposite_line {
                            inline[other] = opposite.into();
                        }
                    }
                    serde_json::json!({"content": {"raw": draft.body}, "inline": inline})
                }
                Dialect::DataCenter => Self::dc_inline_payload(&draft),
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
        thread: &'a ThreadRef,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            let key = &thread.subject;
            let parent_id = self.discussion_root(thread)?;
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
            self.posted(key, val, body, kind, Some(parent_id), None)
                .await
        })
    }

    fn update_comment<'a>(
        &'a self,
        target: &'a CommentRef,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            // A description is edited through `update_change_request`.
            // Bitbucket has no issues, and its reviews are verdicts without a
            // summary comment. Each is a caller bug on either dialect, so it
            // is refused before contacting the server.
            if matches!(
                target.kind,
                CommentKind::PullRequestBody | CommentKind::IssueBody | CommentKind::Review
            ) {
                return Err(ForgeError::InvalidRequest(
                    "Bitbucket has no such comment to edit".into(),
                ));
            }
            let subject = self.subject_url(&target.subject)?;
            if self.dialect == Dialect::DataCenter {
                return self.dc_edit_comment(target, body).await;
            }
            let id = self.target_comment(target)?;
            let url = format!("{subject}/comments/{id}");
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
            if !matches!(
                target.kind,
                CommentKind::Conversation | CommentKind::Line | CommentKind::FileComment
            ) {
                return Err(ForgeError::InvalidRequest(
                    "only a Bitbucket comment is deleted, never a description".into(),
                ));
            }
            // A comment on anything but a pull request is a caller bug on
            // either dialect and are refused before contacting the server.
            let subject = self.subject_url(&target.subject)?;
            if self.dialect == Dialect::DataCenter {
                return self.dc_delete_comment(target).await;
            }
            let id = self.target_comment(target)?;
            let url = format!("{subject}/comments/{id}");
            self.http.send(Method::DELETE, &url, None, &[]).await?;
            Ok(())
        })
    }

    fn submit_review<'a>(
        &'a self,
        key: &'a SubjectKey,
        review: ReviewSubmission,
    ) -> BoxFuture<'a, Result<SubmittedReview, ForgeError>> {
        Box::pin(async move {
            self.subject_url(key)?;
            let verdicts = self.core_features().review;
            let supported = match review.verdict {
                ReviewVerdict::Comment => true,
                ReviewVerdict::Approve => verdicts.approve,
                ReviewVerdict::RequestChanges => verdicts.request_changes,
            };
            if !supported {
                return Err(ForgeError::Unsupported("Data Center participant verdicts"));
            }
            for draft in &review.comments {
                self.validate_inline_draft(draft)?;
            }
            if self.dialect == Dialect::DataCenter {
                return self.dc_submit_review(key, review).await;
            }
            let mut submitted = SubmittedReview::default();
            let remaining = async {
                for draft in review.comments {
                    submitted
                        .comments
                        .push(Some(self.create_inline_comment(key, draft).await?));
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
                if !submitted.comments.iter().any(Option::is_some) && submitted.summary.is_none() {
                    return Err(e);
                }
                submitted.warning = Some(e.to_string());
            }
            self.invalidate_cloud_browse_cache().await;
            Ok(submitted)
        })
    }

    fn browse<'a>(
        &'a self,
        query: &'a BrowseQuery,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BrowsePage, ForgeError>> {
        Box::pin(self.browse_prs(query, cursor, false))
    }

    fn browse_for_poll<'a>(
        &'a self,
        query: &'a BrowseQuery,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BrowsePage, ForgeError>> {
        Box::pin(self.browse_prs(query, cursor, true))
    }

    fn mentionable_users<'a>(
        &'a self,
        repo: &'a RepoKey,
        prefix: &'a str,
    ) -> BoxFuture<'a, Result<Vec<MentionableUser>, ForgeError>> {
        Box::pin(async move {
            match self.dialect {
                Dialect::Cloud => self.cloud_users(repo, prefix, 100).await,
                Dialect::DataCenter => self.dc_users(repo, prefix, 100).await,
            }
        })
    }

    fn ci(&self) -> Option<&dyn CiForge> {
        Some(self)
    }

    fn merges(&self) -> Option<&dyn MergeForge> {
        Some(self)
    }
    fn remote_files(&self) -> Option<&dyn perch_forge::RemoteFileForge> {
        Some(self)
    }
    fn reviewers(&self) -> Option<&dyn perch_forge::ReviewerForge> {
        Some(self)
    }
    fn repositories(&self) -> Option<&dyn perch_forge::RepositoryMetaForge> {
        Some(self)
    }
    fn participants(&self) -> Option<&dyn perch_forge::ParticipantForge> {
        Some(self)
    }
    fn history(&self) -> Option<&dyn perch_forge::HistoryForge> {
        Some(self)
    }

    fn change_state(&self) -> Option<&dyn ChangeStateForge> {
        (ChangeStateForge::features(self) != ChangeStateFeatures::default()).then_some(self as _)
    }

    fn thread_resolution(&self) -> Option<&dyn ThreadResolutionForge> {
        Some(self)
    }
}

impl ChangeStateForge for BitbucketForge {
    fn features(&self) -> ChangeStateFeatures {
        match self.dialect {
            // Cloud's API declines a pull request but has no way to reopen one.
            Dialect::Cloud => ChangeStateFeatures {
                close: true,
                reopen: false,
                draft: true,
            },
            Dialect::DataCenter => ChangeStateFeatures {
                close: true,
                reopen: true,
                draft: self.dc_draft_supported(),
            },
        }
    }

    fn set_change_state<'a>(
        &'a self,
        key: &'a SubjectKey,
        action: ChangeStateAction,
    ) -> BoxFuture<'a, Result<Option<PullRequest>, ForgeError>> {
        Box::pin(async move {
            let features = ChangeStateForge::features(self);
            let (supported, refusal) = match action {
                ChangeStateAction::Close => (
                    features.close,
                    "closing a Bitbucket Data Center pull request",
                ),
                ChangeStateAction::Reopen => {
                    (features.reopen, "reopening a Bitbucket pull request")
                }
            };
            if !supported {
                return Err(ForgeError::Unsupported(refusal));
            }
            if self.dialect == Dialect::DataCenter {
                return self.dc_state(key, action).await.map(Some);
            }
            debug_assert!(matches!(action, ChangeStateAction::Close));
            let url = format!("{}/decline", self.subject_url(key)?);
            self.http.send(Method::POST, &url, None, &[]).await?;
            self.invalidate_cloud_browse_cache().await;
            Ok(None)
        })
    }

    fn set_change_draft<'a>(
        &'a self,
        key: &'a SubjectKey,
        draft: bool,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            if !ChangeStateForge::features(self).draft {
                return Err(ForgeError::Unsupported(
                    "Bitbucket Data Center draft toggle",
                ));
            }
            if self.dialect == Dialect::DataCenter {
                self.dc_update_pr(key, serde_json::json!({"draft":draft}))
                    .await?;
                return Ok(());
            }
            let version = self.cloud_credentials().await?;
            self.cloud_update_pr(key, serde_json::json!({"draft":draft}), version)
                .await?;
            Ok(())
        })
    }
}

impl ThreadResolutionForge for BitbucketForge {
    fn set_discussion_resolved<'a>(
        &'a self,
        thread: &'a ThreadRef,
        resolved: bool,
    ) -> BoxFuture<'a, Result<bool, ForgeError>> {
        Box::pin(async move {
            if self.dialect == Dialect::DataCenter {
                return self.dc_resolve(thread, resolved).await;
            }
            let key = &thread.subject;
            let id = self.discussion_root(thread)?;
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
}

impl BitbucketForge {
    pub(crate) async fn invalidate_cloud_browse_cache(&self) {
        self.cloud_browse_epoch
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.cloud_browse_pages.lock().await.clear();
    }

    /// Refuse a comment anchored to a range of lines unless
    /// `CoreFeatures::inline_multiline_comments` reports it (Bitbucket Data
    /// Center supports single-line inline comments only).
    fn validate_inline_draft(&self, draft: &InlineCommentDraft) -> Result<(), ForgeError> {
        if !self.core_features().inline_multiline_comments
            && draft
                .anchor
                .start_line
                .is_some_and(|s| Some(s) != draft.anchor.line)
        {
            return Err(ForgeError::Unsupported("multi-line Bitbucket comment"));
        }
        Ok(())
    }
}
