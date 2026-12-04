//! Bitbucket Cloud (REST 2.0) and Bitbucket Data Center (REST 1.0)
//! implementation of `perch-forge`.
//!
//! Validates the forge abstraction against degraded capabilities (no native
//! notifications inbox, no emoji reactions, no repository stars) and two
//! distinct REST dialects (`bitbucket.org/workspace/repo` with SHA-only ref
//! fallback vs self-hosted Data Center `/projects/PROJ/repos/repo` with
//! `refs/pull-requests/<n>/from` and corporate Access proxy support).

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
    urls: perch_forge::GitRemoteUrls,
    http: HttpClient,
}

impl BitbucketForge {
    pub fn from_config(config: &ForgeConfig) -> Result<Self, ForgeError> {
        let dialect = match config.kind {
            ForgeKind::BitbucketCloud => Dialect::Cloud,
            ForgeKind::BitbucketDataCenter => Dialect::DataCenter,
            other => {
                return Err(ForgeError::InvalidRequest(format!(
                    "BitbucketForge requires bitbucket_cloud or bitbucket_data_center, got {other:?}"
                )));
            }
        };
        let host = config.host.trim().to_ascii_lowercase();
        let api_base = config
            .api_url
            .as_deref()
            .map(|u| u.trim_end_matches('/').to_string())
            .unwrap_or_else(|| match dialect {
                Dialect::Cloud => "https://api.bitbucket.org/2.0".into(),
                Dialect::DataCenter => format!("https://{host}/rest/api/1.0"),
            });
        let http = HttpClient::new(
            config,
            AuthScheme::Bearer,
            &[&format!("https://{host}"), &api_base],
        )?;
        let urls = perch_forge::GitRemoteUrls::new(
            &host,
            config.web_base_path.as_deref(),
            config.ssh_user.as_deref(),
            config
                .ssh_port
                .or((dialect == Dialect::DataCenter).then_some(7999)),
        )
        .ok_or_else(|| {
            ForgeError::InvalidRequest("invalid Bitbucket repository URL configuration".into())
        })?;
        Ok(Self {
            id: config.id.clone(),
            dialect,
            host,
            api_base,
            urls,
            http,
        })
    }

    fn https_clone_prefix(&self) -> &'static str {
        match self.dialect {
            Dialect::Cloud => "",
            Dialect::DataCenter => "scm/",
        }
    }

    fn repo_parts<'a>(&self, repo: &'a RepoKey) -> Result<(&'a str, &'a str), ForgeError> {
        if repo.host() != self.host {
            return Err(ForgeError::InvalidRequest(
                "repository belongs to another Bitbucket host".into(),
            ));
        }
        repo.path()
            .split_once('/')
            .filter(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('/'))
            .ok_or_else(|| {
                ForgeError::InvalidRequest(format!(
                    "Bitbucket repository path must be `<workspace_or_project>/<repo>`: {}",
                    repo.path()
                ))
            })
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

    /// Cloud pull requests abbreviate source commit hashes. Git needs the
    /// unambiguous object ID, including when the source lives on a fork.
    async fn cloud_pull(
        &self,
        repo: &RepoKey,
        pr: CloudPr,
        web: String,
    ) -> Result<PullRequest, ForgeError> {
        let mut pull = pr.into_pull_request(repo, web)?;
        let head = &pull.head_sha;
        if !head.is_empty() && ChangeRefSpec::sha_only(head).is_err() {
            if !(4..64).contains(&head.len()) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ForgeError::Decode(
                    "invalid Bitbucket source commit hash".into(),
                ));
            }
            let (ws, slug) = self.repo_parts(pull.head_repo.as_ref().unwrap_or(repo))?;
            let commit: CloudCommit = self
                .http
                .get_json(&format!(
                    "{}/repositories/{ws}/{slug}/commit/{head}",
                    self.api_base
                ))
                .await?;
            if ChangeRefSpec::sha_only(&commit.hash).is_err()
                || !commit
                    .hash
                    .get(..head.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(head))
            {
                return Err(ForgeError::Decode(
                    "Bitbucket commit lookup did not match the source commit".into(),
                ));
            }
            pull.head_sha = commit.hash;
        }
        Ok(pull)
    }

    fn discussion_root(&self, thread: &DiscussionHandle) -> Result<u64, ForgeError> {
        self.repo_parts(&thread.subject.repo)?;
        let id = thread
            .discussion_id
            .as_ref()
            .map(comment_number)
            .transpose()?;
        match (id, thread.root_comment_id) {
            (Some(a), Some(b)) if a != b => Err(ForgeError::InvalidRequest(
                "inconsistent Bitbucket thread IDs".into(),
            )),
            (Some(id), _) | (_, Some(id)) if id > 0 => Ok(id),
            _ => Err(ForgeError::InvalidRequest(
                "missing Bitbucket thread root".into(),
            )),
        }
    }

    async fn posted(
        &self,
        key: &SubjectKey,
        mut value: serde_json::Value,
        requested: &str,
        kind: CommentKind,
        thread: Option<&DiscussionHandle>,
        anchor: Option<&perch_forge::DiffAnchor>,
    ) -> Result<PostedComment, ForgeError> {
        let id = value["id"].as_u64().filter(|&id| id > 0).ok_or_else(|| {
            ForgeError::Decode("Bitbucket created comment has no database ID".into())
        })?;
        if comment_date(&value).is_none() {
            let url = format!(
                "{}/{}/comments/{id}",
                self.pr_base_url(&key.repo)?,
                key.number
            );
            let version = self.credential_version();
            if let Ok(mut full) = self.http.get_json::<serde_json::Value>(&url).await {
                if self.credential_version() == version && full["id"].as_u64() == Some(id) {
                    // Reply anchors may have been inherited from their root.
                    for field in ["inline", "anchor"] {
                        if !full[field].is_object() && value[field].is_object() {
                            full[field] = value[field].clone();
                        }
                    }
                    value = full;
                }
            }
        }
        let node = format!("bb:comment:{id}");
        let inline = matches!(kind, CommentKind::Line | CommentKind::FileComment);
        let root = thread.and_then(|d| d.root_comment_id).unwrap_or(id);
        let discussion = Some(thread.cloned().unwrap_or_else(|| bb_thread(key, root)));
        let target = CommentRef {
            subject: key.clone(),
            comment_id: RemoteId::new(&node),
            native_id: Some(id),
            kind,
            discussion,
        };
        let body = value
            .pointer("/content/raw")
            .or_else(|| value.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or(requested)
            .to_owned();
        let html_url = value
            .pointer("/links/html/href")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        let user = value
            .pointer("/user/username")
            .or_else(|| value.pointer("/user/nickname"))
            .or_else(|| value.pointer("/author/user/slug"))
            .or_else(|| value.pointer("/author/slug"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        let avatar = value
            .pointer("/user/links/avatar/href")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        let updated_at = value["updated_on"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .or_else(|| {
                value["updatedDate"]
                    .as_i64()
                    .and_then(|v| Timestamp::from_millisecond(v).ok())
            });
        let data = comment_date(&value).map(|created_at| {
            if inline {
                let position = &value["inline"];
                let line = anchor
                    .and_then(|a| a.line.map(u64::from))
                    .or_else(|| position["to"].as_u64())
                    .or_else(|| position["from"].as_u64())
                    .or_else(|| value.pointer("/anchor/line").and_then(|v| v.as_u64()));
                let side = anchor.map(|a| a.side).unwrap_or_else(|| {
                    if (position["from"].is_u64() && !position["to"].is_u64())
                        || value.pointer("/anchor/fileType").and_then(|v| v.as_str())
                            == Some("FROM")
                    {
                        Side::Left
                    } else {
                        Side::Right
                    }
                });
                let path = anchor
                    .map(|a| a.path.as_str())
                    .or_else(|| position["path"].as_str())
                    .or_else(|| value.pointer("/anchor/path").and_then(|v| v.as_str()))
                    .unwrap_or("");
                PostedCommentData::Inline(ReviewComment {
                    id,
                    node_id: node,
                    user,
                    user_avatar_url: avatar,
                    body: body.clone(),
                    path: path.into(),
                    line,
                    original_line: line,
                    side,
                    start_side: None,
                    start_line: None,
                    original_start_line: None,
                    created_at,
                    updated_at,
                    html_url: html_url.clone().unwrap_or_default(),
                    commit_id: anchor.map(|a| a.commit_sha.clone()).unwrap_or_default(),
                    original_commit_id: String::new(),
                    in_reply_to_id: (root != id).then_some(root),
                    pull_request_review_id: None,
                    diff_hunk: String::new(),
                    reactions: Default::default(),
                    viewer_can_delete: true,
                    viewer_can_update: true,
                })
            } else {
                PostedCommentData::Conversation(IssueComment {
                    id,
                    node_id: node,
                    user,
                    user_avatar_url: avatar,
                    body: body.clone(),
                    created_at,
                    updated_at,
                    html_url: html_url.clone().unwrap_or_default(),
                    reactions: Default::default(),
                    viewer_can_delete: true,
                    viewer_can_update: true,
                })
            }
        });
        Ok(PostedComment {
            target,
            body,
            html_url,
            subject_updated_at: None,
            data,
        })
    }
}

fn comment_number(id: &RemoteId) -> Result<u64, ForgeError> {
    id.as_str()
        .strip_prefix("bb:comment:")
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0)
        .ok_or_else(|| ForgeError::InvalidRequest("expected a numeric Bitbucket comment ID".into()))
}
fn bb_thread(key: &SubjectKey, root: u64) -> DiscussionHandle {
    DiscussionHandle {
        subject: key.clone(),
        discussion_id: Some(RemoteId::new(format!("bb:comment:{root}"))),
        root_comment_id: Some(root),
    }
}
fn comment_date(row: &serde_json::Value) -> Option<Timestamp> {
    row["created_on"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| {
            row["createdDate"]
                .as_i64()
                .and_then(|v| Timestamp::from_millisecond(v).ok())
        })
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

    fn capabilities(&self) -> ForgeCapabilities {
        // Bitbucket has no native unified inbox notifications API, no emoji
        // reactions, and no stars — proving capability-gated UI/engine paths.
        ForgeCapabilities::THREAD_RESOLUTION
            | ForgeCapabilities::CI_CHECKS
            | ForgeCapabilities::DRAFT_TOGGLE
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
        match (self.dialect, target) {
            (Dialect::Cloud, WebUrlTarget::Repo(r)) => {
                format!("https://{}/{}", self.host, r.path())
            }
            (Dialect::DataCenter, WebUrlTarget::Repo(r)) => {
                if let Some((proj, slug)) = r.path().split_once('/') {
                    format!("https://{}/projects/{proj}/repos/{slug}", self.host)
                } else {
                    format!("https://{}/{}", self.host, r.path())
                }
            }
            (Dialect::Cloud, WebUrlTarget::Subject(s)) => {
                format!(
                    "https://{}/{}/pull-requests/{}",
                    self.host,
                    s.repo.path(),
                    s.number
                )
            }
            (Dialect::DataCenter, WebUrlTarget::Subject(s)) => {
                if let Some((proj, slug)) = s.repo.path().split_once('/') {
                    format!(
                        "https://{}/projects/{proj}/repos/{slug}/pull-requests/{}",
                        self.host, s.number
                    )
                } else {
                    format!(
                        "https://{}/{}/pull-requests/{}",
                        self.host,
                        s.repo.path(),
                        s.number
                    )
                }
            }
            (_, WebUrlTarget::Commit { repo, sha }) => {
                format!("https://{}/{}/commits/{sha}", self.host, repo.path())
            }
            (
                dialect,
                WebUrlTarget::FileLines {
                    repo,
                    commit,
                    path,
                    start_line,
                    line,
                },
            ) => {
                let path = perch_core::comments::encoded_file_path(path);
                let base = self.web_url(&WebUrlTarget::Repo(repo.clone()));
                let range = if start_line == line {
                    line.to_string()
                } else {
                    format!("{start_line}-{line}")
                };
                match dialect {
                    Dialect::Cloud => format!("{base}/src/{commit}/{path}#lines-{range}"),
                    Dialect::DataCenter => format!("{base}/browse/{path}?at={commit}#{range}"),
                }
            }
            (_, WebUrlTarget::User(login)) => format!("https://{}/{login}", self.host),
            (_, WebUrlTarget::Pipeline { repo, id }) => {
                format!(
                    "https://{}/{}/pipelines/results/{id}",
                    self.host,
                    repo.path()
                )
            }
        }
    }

    fn parse_web_url(&self, raw: &str) -> Option<ParsedForgeUrl> {
        let parsed = url::Url::parse(raw.trim()).ok()?;
        let host = parsed.host_str()?;
        if !host.eq_ignore_ascii_case(&self.host) {
            return None;
        }
        let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
        let (repo_path, number) = match segments.as_slice() {
            // Data Center: /projects/{PROJ}/repos/{slug}/pull-requests/{id}
            ["projects", proj, "repos", slug, "pull-requests", num, ..] => {
                (format!("{proj}/{slug}"), *num)
            }
            // Cloud: /{workspace}/{slug}/pull-requests/{id}
            [ws, slug, "pull-requests", num, ..] => (format!("{ws}/{slug}"), *num),
            _ => return None,
        };
        let number = number.parse::<u64>().ok().filter(|n| *n > 0)?;
        let repo = RepoKey::new(&self.host, &repo_path).ok()?;
        Some(ParsedForgeUrl {
            subject: SubjectKey::new(repo, ItemKind::PullRequest, number),
            comment_id: None,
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
        (self.dialect == Dialect::Cloud).then(|| "x-token-auth".into())
    }

    fn git_http_credentials(
        &self,
    ) -> BoxFuture<'_, Result<perch_forge::ResolvedCredentials, ForgeError>> {
        Box::pin(async { Ok(self.http.resolve_credentials().await?) })
    }

    fn credential_version(&self) -> Option<perch_forge::CredentialVersion> {
        self.http.credential_version()
    }

    fn viewer(&self) -> BoxFuture<'_, Result<ViewerIdentity, ForgeError>> {
        Box::pin(async move {
            match self.dialect {
                Dialect::Cloud => {
                    let u: CloudUser = self
                        .http
                        .get_json(&format!("{}/user", self.api_base))
                        .await?;
                    Ok(ViewerIdentity {
                        login: u.username.or(u.nickname).unwrap_or_default(),
                        name: u.display_name,
                        avatar_url: None,
                    })
                }
                Dialect::DataCenter => {
                    let u: DcUser = self
                        .http
                        .get_json(&format!("{}/users/current", self.api_base))
                        .await?;
                    Ok(ViewerIdentity {
                        login: u.slug.or(u.name).unwrap_or_default(),
                        name: u.display_name,
                        avatar_url: None,
                    })
                }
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
            let url = format!("{}/{}", self.pr_base_url(&key.repo)?, key.number);
            let web = self.web_url(&WebUrlTarget::Subject(key.clone()));
            match self.dialect {
                Dialect::Cloud => {
                    let pr: CloudPr = self.http.get_json(&url).await?;
                    self.cloud_pull(&key.repo, pr, web).await
                }
                Dialect::DataCenter => {
                    let pr: DcPr = self.http.get_json(&url).await?;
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
            let checks = self
                .fetch_checks(key, &pr.head_sha)
                .await
                .unwrap_or_else(|_| Checks {
                    state: CheckState::Unknown,
                    url: None,
                    runs: Vec::new(),
                });
            Ok(PullRequestOverview {
                head_sha: pr.head_sha,
                mergeable: MergeableState::Mergeable,
                merge_state: MergeState::Clean,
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
                cross_repository: false,
                maintainer_can_modify: true,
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
                    "draft": req.draft,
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
            let suffix = match action {
                ChangeStateAction::Close => "decline",
                ChangeStateAction::Reopen if self.dialect == Dialect::Cloud => {
                    return Err(ForgeError::Unsupported(
                        "reopening a Bitbucket Cloud pull request",
                    ))
                }
                ChangeStateAction::Reopen => "reopen",
            };
            let url = format!("{}/{}/{suffix}", self.pr_base_url(&key.repo)?, key.number);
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
            let url = format!("{}/{}", self.pr_base_url(&key.repo)?, key.number);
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
            let pr_url = format!("{}/{}", self.pr_base_url(&key.repo)?, key.number);
            let comments_url = format!("{pr_url}/comments");
            let mut comments = Vec::new();
            let mut review_comments = Vec::new();
            let mut review_threads = Vec::new();
            let mut comment_refs = std::collections::BTreeMap::new();

            let body = match self.dialect {
                Dialect::Cloud => {
                    let pr: CloudPr = self.http.get_json(&pr_url).await?;
                    let page: CloudCommentsPage = self.http.get_json(&comments_url).await?;
                    let parents: std::collections::HashMap<_, _> = page
                        .values
                        .iter()
                        .filter_map(|c| c.parent.as_ref().map(|p| (c.id, p.id)))
                        .collect();
                    let anchors: std::collections::HashMap<_, _> = page
                        .values
                        .iter()
                        .filter_map(|c| c.inline.clone().map(|a| (c.id, a)))
                        .collect();
                    for c in page.values {
                        let mut root = c.id;
                        let mut seen = std::collections::HashSet::new();
                        while let Some(&parent) = parents.get(&root) {
                            if !seen.insert(root) || parent == 0 {
                                return Err(ForgeError::Decode(
                                    "invalid Bitbucket comment parent".into(),
                                ));
                            }
                            root = parent;
                        }
                        let node = format!("bb:comment:{}", c.id);
                        let author = c
                            .user
                            .and_then(|u| u.username.or(u.nickname))
                            .unwrap_or_default();
                        let text = c.content.map(|x| x.raw).unwrap_or_default();
                        let created_at =
                            parse_ts(c.created_on.as_deref()).unwrap_or_else(Timestamp::now);
                        if let Some(inline) = c.inline.or_else(|| anchors.get(&root).cloned()) {
                            let is_left = inline.to.is_none() && inline.from.is_some();
                            let side = if is_left { Side::Left } else { Side::Right };
                            let line = if is_left { inline.from } else { inline.to };
                            let kind = if line.is_some() {
                                CommentKind::Line
                            } else {
                                CommentKind::FileComment
                            };
                            comment_refs.insert(
                                node.clone(),
                                CommentRef {
                                    subject: key.clone(),
                                    discussion: Some(bb_thread(key, root)),
                                    comment_id: RemoteId::new(&node),
                                    native_id: Some(c.id),
                                    kind,
                                },
                            );
                            if root == c.id {
                                review_threads.push(ReviewThreadState {
                                    node_id: format!("bb:comment:{}", c.id),
                                    root_comment_id: c.id,
                                    resolved: c.resolution.is_some(),
                                    outdated: false,
                                    can_resolve: true,
                                });
                            }
                            review_comments.push(ReviewComment {
                                id: c.id,
                                node_id: format!("bb:comment:{}", c.id),
                                in_reply_to_id: (root != c.id).then_some(root),
                                pull_request_review_id: None,
                                path: inline.path,
                                line,
                                original_line: line,
                                start_line: None,
                                original_start_line: None,
                                side,
                                start_side: None,
                                commit_id: String::new(),
                                original_commit_id: String::new(),
                                user: author,
                                user_avatar_url: String::new(),
                                body: text,
                                diff_hunk: String::new(),
                                created_at,
                                updated_at: None,
                                html_url: String::new(),
                                reactions: Default::default(),
                                viewer_can_update: false,
                                viewer_can_delete: false,
                            });
                        } else {
                            comment_refs.insert(
                                node.clone(),
                                CommentRef {
                                    subject: key.clone(),
                                    discussion: Some(bb_thread(key, root)),
                                    comment_id: RemoteId::new(&node),
                                    native_id: Some(c.id),
                                    kind: CommentKind::Conversation,
                                },
                            );
                            comments.push(IssueComment {
                                id: c.id,
                                node_id: format!("bb:comment:{}", c.id),
                                user: author,
                                user_avatar_url: String::new(),
                                body: text,
                                created_at,
                                updated_at: None,
                                html_url: String::new(),
                                reactions: Default::default(),
                                viewer_can_update: false,
                                viewer_can_delete: false,
                            });
                        }
                    }
                    pr.description.unwrap_or_default()
                }
                Dialect::DataCenter => {
                    let pr: DcPr = self.http.get_json(&pr_url).await?;
                    pr.description.unwrap_or_default()
                }
            };

            Ok(Discussion {
                comment_refs,
                node_id: format!("bb:pr:{}", key.number),
                body,
                opened_at: None,
                reactions: Default::default(),
                viewer_can_update: false,
                comments,
                reviews: Vec::new(),
                review_comments,
                review_threads,
                events: Vec::new(),
            })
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
            let url = format!("{}/{}/comments", self.pr_base_url(&key.repo)?, key.number);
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
            let url = format!("{}/{}/comments", self.pr_base_url(&key.repo)?, key.number);
            if draft
                .anchor
                .start_line
                .is_some_and(|s| Some(s) != draft.anchor.line)
            {
                return Err(ForgeError::Unsupported("multi-line Bitbucket comment"));
            }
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
            let url = format!("{}/{}/comments", self.pr_base_url(&key.repo)?, key.number);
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
            let id = comment_number(&target.comment_id)?;
            let url = format!(
                "{}/{}/comments/{id}",
                self.pr_base_url(&target.subject.repo)?,
                target.subject.number
            );
            let payload = match self.dialect {
                Dialect::Cloud => serde_json::json!({ "content": { "raw": body } }),
                Dialect::DataCenter => serde_json::json!({ "text": body }),
            };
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
            let id = comment_number(&target.comment_id)?;
            let url = format!(
                "{}/{}/comments/{id}",
                self.pr_base_url(&target.subject.repo)?,
                target.subject.number
            );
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
            let key = &discussion.subject;
            let id = self.discussion_root(discussion)?;
            let url = format!(
                "{}/{}/comments/{id}/resolve",
                self.pr_base_url(&key.repo)?,
                key.number
            );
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

    fn browse<'a>(
        &'a self,
        query: &'a BrowseQuery,
        _cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BrowsePage, ForgeError>> {
        Box::pin(async move {
            let Some(repo) = query.repos.first() else {
                return Ok(BrowsePage {
                    hits: Vec::new(),
                    more: false,
                });
            };
            let url = self.pr_base_url(repo)?;
            let hits = match self.dialect {
                Dialect::Cloud => {
                    let page: CloudPrPage = self.http.get_json(&url).await?;
                    page.values
                        .into_iter()
                        .map(|pr| {
                            let web = self.web_url(&WebUrlTarget::Subject(SubjectKey::new(
                                repo.clone(),
                                ItemKind::PullRequest,
                                pr.id,
                            )));
                            pr.into_search_hit(repo, web)
                        })
                        .collect()
                }
                Dialect::DataCenter => {
                    let page: DcPrPage = self.http.get_json(&url).await?;
                    page.values
                        .into_iter()
                        .map(|pr| {
                            let web = self.web_url(&WebUrlTarget::Subject(SubjectKey::new(
                                repo.clone(),
                                ItemKind::PullRequest,
                                pr.id,
                            )));
                            pr.into_search_hit(repo, web)
                        })
                        .collect()
                }
            };
            Ok(BrowsePage { hits, more: false })
        })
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

impl CiForge for BitbucketForge {
    fn fetch_checks<'a>(
        &'a self,
        key: &'a SubjectKey,
        head_sha: &'a str,
    ) -> BoxFuture<'a, Result<Checks, ForgeError>> {
        Box::pin(async move {
            if key.repo.host() != self.host {
                return Err(ForgeError::InvalidRequest(format!(
                    "repository {} belongs to another host",
                    key.repo
                )));
            }
            ChangeRefSpec::sha_only(head_sha)
                .map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
            let (ws, slug) = self.repo_parts(&key.repo)?;
            let url = match self.dialect {
                Dialect::Cloud => {
                    format!(
                        "{}/repositories/{ws}/{slug}/commit/{head_sha}/statuses",
                        self.api_base
                    )
                }
                Dialect::DataCenter => {
                    let base = self
                        .api_base
                        .trim_end_matches("/rest/api/1.0")
                        .trim_end_matches('/');
                    format!("{base}/rest/build-status/1.0/commits/{head_sha}")
                }
            };
            let page: BuildStatusPage = self.http.get_json(&url).await?;
            let runs: Vec<Check> = page
                .values
                .into_iter()
                .map(|s| {
                    let state = match s.state.to_ascii_uppercase().as_str() {
                        "SUCCESSFUL" => CheckRunState::Success,
                        "FAILED" => CheckRunState::Failure,
                        "STOPPED" => CheckRunState::Cancelled,
                        "INPROGRESS" => CheckRunState::Pending,
                        _ => CheckRunState::Unknown,
                    };
                    Check {
                        name: s.name.unwrap_or(s.key),
                        workflow: None,
                        event: None,
                        state,
                        kind: CheckKind::StatusContext,
                        description: s.description,
                        url: s.url,
                        started_at: None,
                        completed_at: None,
                    }
                })
                .collect();
            let state = if runs.iter().any(|r| r.state == CheckRunState::Failure) {
                CheckState::Failing {
                    workflow: runs
                        .iter()
                        .find(|r| r.state == CheckRunState::Failure)
                        .map(|r| r.name.clone())
                        .unwrap_or_else(|| "build".into()),
                }
            } else if runs.iter().any(|r| r.state == CheckRunState::Pending) {
                CheckState::Running
            } else if !runs.is_empty() && runs.iter().all(|r| r.state == CheckRunState::Success) {
                CheckState::Passing
            } else {
                CheckState::Unknown
            };
            Ok(Checks {
                state,
                url: None,
                runs,
            })
        })
    }
}

#[derive(Debug, Deserialize)]
struct CloudUser {
    username: Option<String>,
    nickname: Option<String>,
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DcUser {
    slug: Option<String>,
    name: Option<String>,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CloudRepository {
    full_name: String,
}

#[derive(Debug, Deserialize)]
struct CloudBranchRef {
    repository: Option<CloudRepository>,
    branch: CloudBranchName,
    commit: Option<CloudCommit>,
}

#[derive(Debug, Deserialize)]
struct CloudBranchName {
    name: String,
}

#[derive(Debug, Deserialize)]
struct CloudCommit {
    hash: String,
}

#[derive(Debug, Deserialize)]
struct CloudPr {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    draft: bool,
    author: Option<CloudUser>,
    source: Option<CloudBranchRef>,
    destination: Option<CloudBranchRef>,
    updated_on: Option<String>,
}

impl CloudPr {
    fn into_pull_request(
        self,
        repo: &RepoKey,
        html_url: String,
    ) -> Result<PullRequest, ForgeError> {
        let merged = self.state.eq_ignore_ascii_case("MERGED");
        let state = if self.state.eq_ignore_ascii_case("OPEN") {
            "open".into()
        } else {
            "closed".into()
        };
        let head_repo = self
            .source
            .as_ref()
            .and_then(|source| source.repository.as_ref())
            .map(|source| RepoKey::new(repo.host(), &source.full_name))
            .transpose()
            .map_err(|error| ForgeError::Decode(error.to_string()))?;
        Ok(PullRequest {
            number: self.id,
            title: self.title,
            html_url,
            author_login: self
                .author
                .and_then(|u| u.username.or(u.nickname))
                .unwrap_or_default(),
            author_avatar_url: String::new(),
            head_sha: self
                .source
                .as_ref()
                .and_then(|s| s.commit.as_ref().map(|c| c.hash.clone()))
                .unwrap_or_default(),
            head_ref: self.source.map(|s| s.branch.name).unwrap_or_default(),
            base_sha: self
                .destination
                .as_ref()
                .and_then(|d| d.commit.as_ref().map(|c| c.hash.clone()))
                .unwrap_or_default(),
            base_ref: self.destination.map(|d| d.branch.name).unwrap_or_default(),
            draft: self.draft,
            merged,
            state,
            repo: repo.clone(),
            diff_refs: None,
            head_repo,
            additions: 0,
            deletions: 0,
            changed_files: 0,
            review_requested: false,
            checks: None,
            review_decision: None,
            updated_at: parse_ts(self.updated_on.as_deref()),
            merged_at: None,
            merged_by: None,
            closed_at: None,
            requested_reviewers: Vec::new(),
            milestone: None,
            labels: Vec::new(),
            assignees: Vec::new(),
        })
    }

    fn into_search_hit(self, repo: &RepoKey, html_url: String) -> SearchHit {
        SearchHit {
            repo: repo.clone(),
            kind: ItemKind::PullRequest,
            number: self.id,
            title: self.title,
            state: if self.state.eq_ignore_ascii_case("OPEN") {
                "open".into()
            } else {
                "closed".into()
            },
            state_reason: None,
            draft: self.draft,
            merged: self.state.eq_ignore_ascii_case("MERGED"),
            author_login: self
                .author
                .and_then(|u| u.username.or(u.nickname))
                .unwrap_or_default(),
            author_avatar_url: String::new(),
            updated_at: parse_ts(self.updated_on.as_deref()).unwrap_or_else(Timestamp::now),
            html_url,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct CloudPrPage {
    #[serde(default)]
    values: Vec<CloudPr>,
}

#[derive(Debug, Default, Deserialize)]
struct CloudCommentsPage {
    #[serde(default)]
    values: Vec<CloudComment>,
}

#[derive(Debug, Deserialize)]
struct CloudComment {
    id: u64,
    parent: Option<CloudParent>,
    user: Option<CloudUser>,
    content: Option<CloudContent>,
    inline: Option<CloudInline>,
    resolution: Option<serde_json::Value>,
    created_on: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CloudContent {
    #[serde(default)]
    raw: String,
}

#[derive(Debug, Deserialize)]
struct CloudParent {
    id: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct CloudInline {
    path: String,
    from: Option<u64>,
    to: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct DcProject {
    key: String,
}

#[derive(Debug, Deserialize)]
struct DcRepository {
    slug: String,
    project: DcProject,
}

#[derive(Debug, Deserialize)]
struct DcRef {
    repository: Option<DcRepository>,
    #[serde(rename = "displayId", default)]
    display_id: String,
    #[serde(rename = "latestCommit", default)]
    latest_commit: String,
}

#[derive(Debug, Deserialize)]
struct DcAuthor {
    user: DcUser,
}

#[derive(Debug, Deserialize)]
struct DcPr {
    id: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    draft: bool,
    author: Option<DcAuthor>,
    #[serde(rename = "fromRef")]
    from_ref: Option<DcRef>,
    #[serde(rename = "toRef")]
    to_ref: Option<DcRef>,
}

impl DcPr {
    fn into_pull_request(
        self,
        repo: &RepoKey,
        html_url: String,
    ) -> Result<PullRequest, ForgeError> {
        let merged = self.state.eq_ignore_ascii_case("MERGED");
        let state = if self.state.eq_ignore_ascii_case("OPEN") {
            "open".into()
        } else {
            "closed".into()
        };
        let head_repo = self
            .from_ref
            .as_ref()
            .and_then(|r| r.repository.as_ref())
            .map(|source| {
                RepoKey::new(
                    repo.host(),
                    &format!("{}/{}", source.project.key, source.slug),
                )
            })
            .transpose()
            .map_err(|e| ForgeError::Decode(e.to_string()))?;
        Ok(PullRequest {
            number: self.id,
            title: self.title,
            html_url,
            author_login: self
                .author
                .and_then(|a| a.user.slug.or(a.user.name))
                .unwrap_or_default(),
            author_avatar_url: String::new(),
            head_sha: self
                .from_ref
                .as_ref()
                .map(|r| r.latest_commit.clone())
                .unwrap_or_default(),
            head_ref: self.from_ref.map(|r| r.display_id).unwrap_or_default(),
            base_sha: self
                .to_ref
                .as_ref()
                .map(|r| r.latest_commit.clone())
                .unwrap_or_default(),
            base_ref: self.to_ref.map(|r| r.display_id).unwrap_or_default(),
            draft: self.draft,
            merged,
            state,
            repo: repo.clone(),
            diff_refs: None,
            head_repo,
            additions: 0,
            deletions: 0,
            changed_files: 0,
            review_requested: false,
            checks: None,
            review_decision: None,
            updated_at: None,
            merged_at: None,
            merged_by: None,
            closed_at: None,
            requested_reviewers: Vec::new(),
            milestone: None,
            labels: Vec::new(),
            assignees: Vec::new(),
        })
    }

    fn into_search_hit(self, repo: &RepoKey, html_url: String) -> SearchHit {
        SearchHit {
            repo: repo.clone(),
            kind: ItemKind::PullRequest,
            number: self.id,
            title: self.title,
            state: if self.state.eq_ignore_ascii_case("OPEN") {
                "open".into()
            } else {
                "closed".into()
            },
            state_reason: None,
            draft: self.draft,
            merged: self.state.eq_ignore_ascii_case("MERGED"),
            author_login: self
                .author
                .and_then(|a| a.user.slug.or(a.user.name))
                .unwrap_or_default(),
            author_avatar_url: String::new(),
            updated_at: Timestamp::now(),
            html_url,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct DcPrPage {
    #[serde(default)]
    values: Vec<DcPr>,
}

#[derive(Debug, Default, Deserialize)]
struct BuildStatusPage {
    #[serde(default)]
    values: Vec<BuildStatus>,
}

#[derive(Debug, Deserialize)]
struct BuildStatus {
    #[serde(default)]
    key: String,
    name: Option<String>,
    #[serde(default)]
    state: String,
    description: Option<String>,
    url: Option<String>,
}

fn parse_ts(raw: Option<&str>) -> Option<Timestamp> {
    raw.and_then(|s| s.parse().ok())
}
