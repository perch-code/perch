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
    ChangeRefSpec, Check, CheckKind, CheckRunState, CheckState, Checks, CommentRef, Discussion,
    ForgeConfig, ForgeId, ForgeKind, GitProtocol, IssueComment, ItemKind, MentionableUser,
    MergeMethod, MergeMethods, MergeResult, MergeState, MergeableState, Profile, PullEvent,
    PullRequest, PullRequestOverview, RemoteId, RepoKey, ReviewComment, ReviewThreadState,
    SearchHit, Side, SubjectKey,
};
use perch_forge::{
    AuthScheme, BoxFuture, BrowsePage, BrowseQuery, ChangeStateAction, CiForge, Conditional,
    CreateChangeRequest, Forge, ForgeCapabilities, ForgeError, HttpClient, InlineCommentDraft,
    MergeOptions, ParsedForgeUrl, PostedComment, ReviewSubmission, ReviewVerdict, ViewerIdentity,
    WebUrlTarget,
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
        Ok(Self {
            id: config.id.clone(),
            dialect,
            host,
            api_base,
            http,
        })
    }

    fn repo_parts<'a>(&self, repo: &'a RepoKey) -> Result<(&'a str, &'a str), ForgeError> {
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

    fn strip_prefix<'a>(&self, id: &'a RemoteId) -> &'a str {
        id.as_str()
            .strip_prefix("bb:comment:")
            .unwrap_or(id.as_str())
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

    fn capabilities(&self) -> ForgeCapabilities {
        // Bitbucket has no native unified inbox notifications API, no emoji
        // reactions, and no stars — proving capability-gated UI/engine paths.
        ForgeCapabilities::THREAD_RESOLUTION
            | ForgeCapabilities::CI_CHECKS
            | ForgeCapabilities::DRAFT_TOGGLE
    }

    fn parse_remote_url(&self, raw: &str) -> Option<RepoKey> {
        let raw = raw.trim();
        let (authority, path) = if let Some((_, rest)) = raw.split_once("://") {
            rest.split_once('/')?
        } else if raw.starts_with('/') || raw.starts_with('.') {
            return None;
        } else {
            raw.split_once(':')?
        };
        let without_user = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = without_user
            .split_once(':')
            .map_or(without_user, |(h, _)| h);
        if !host.eq_ignore_ascii_case(&self.host) {
            return None;
        }
        // Data Center HTTPS/SSH URLs often carry a `/scm/` prefix before `PROJECT/repo`.
        let cleaned = path
            .trim_start_matches('/')
            .strip_prefix("scm/")
            .unwrap_or(path);
        RepoKey::new(&self.host, cleaned).ok()
    }

    fn clone_url(&self, repo: &RepoKey, protocol: GitProtocol) -> String {
        match (self.dialect, protocol) {
            (Dialect::Cloud, GitProtocol::Ssh) => format!("git@{}:{}.git", self.host, repo.path()),
            (Dialect::Cloud, GitProtocol::Https) => {
                format!("https://{}/{}.git", self.host, repo.path())
            }
            (Dialect::DataCenter, GitProtocol::Ssh) => {
                format!("ssh://git@{}:7999/{}.git", self.host, repo.path())
            }
            (Dialect::DataCenter, GitProtocol::Https) => {
                format!("https://{}/scm/{}.git", self.host, repo.path())
            }
        }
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

    fn git_credential_username(&self) -> &'static str {
        "x-token-auth"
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
                viewer_permission: None,
                allowed_merge_methods: MergeMethods {
                    merge: true,
                    squash: true,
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

    fn merge_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
        opts: MergeOptions,
    ) -> BoxFuture<'a, Result<MergeResult, ForgeError>> {
        Box::pin(async move {
            let url = format!("{}/{}/merge", self.pr_base_url(&key.repo)?, key.number);
            let strategy = match opts.method {
                MergeMethod::Squash => "squash",
                MergeMethod::Merge | MergeMethod::Rebase => "merge_commit",
            };
            let payload = serde_json::json!({
                "merge_strategy": strategy,
                "close_source_branch": opts.delete_source_branch,
            });
            let _: serde_json::Value = self.http.post_json(&url, &payload).await?;
            Ok(MergeResult {
                merged: true,
                sha: Some(opts.head_sha),
                message: "Merged".into(),
            })
        })
    }

    fn set_change_state<'a>(
        &'a self,
        key: &'a SubjectKey,
        action: ChangeStateAction,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            let suffix = match action {
                ChangeStateAction::Close => "decline",
                ChangeStateAction::Reopen => "reopen",
            };
            let url = format!("{}/{}/{suffix}", self.pr_base_url(&key.repo)?, key.number);
            self.http.send(Method::POST, &url, None, &[]).await?;
            Ok(())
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

            let body = match self.dialect {
                Dialect::Cloud => {
                    let pr: CloudPr = self.http.get_json(&pr_url).await?;
                    let page: CloudCommentsPage =
                        self.http.get_json(&comments_url).await.unwrap_or_default();
                    for c in page.values {
                        let author = c
                            .user
                            .and_then(|u| u.username.or(u.nickname))
                            .unwrap_or_default();
                        let text = c.content.map(|x| x.raw).unwrap_or_default();
                        let created_at =
                            parse_ts(c.created_on.as_deref()).unwrap_or_else(Timestamp::now);
                        if let Some(inline) = c.inline {
                            let is_left = inline.to.is_none() && inline.from.is_some();
                            let side = if is_left { Side::Left } else { Side::Right };
                            let line = if is_left { inline.from } else { inline.to };
                            review_threads.push(ReviewThreadState {
                                node_id: format!("bb:comment:{}", c.id),
                                root_comment_id: c.id,
                                resolved: c.resolution.is_some(),
                                outdated: false,
                                can_resolve: true,
                            });
                            review_comments.push(ReviewComment {
                                id: c.id,
                                node_id: format!("bb:comment:{}", c.id),
                                in_reply_to_id: None,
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
            let id = val["id"].as_u64().unwrap_or(0);
            Ok(PostedComment {
                id: RemoteId::new(format!("bb:comment:{id}")),
                discussion_id: None,
                body: body.to_string(),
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
            let url = format!("{}/{}/comments", self.pr_base_url(&key.repo)?, key.number);
            let payload = match self.dialect {
                Dialect::Cloud => {
                    let mut inline = serde_json::json!({ "path": draft.anchor.path });
                    match draft.anchor.side {
                        Side::Left => inline["from"] = serde_json::json!(draft.anchor.line),
                        Side::Right => inline["to"] = serde_json::json!(draft.anchor.line),
                    }
                    serde_json::json!({
                        "content": { "raw": draft.body },
                        "inline": inline,
                    })
                }
                Dialect::DataCenter => {
                    let (file_type, line_type) = match draft.anchor.side {
                        Side::Left => ("FROM", "REMOVED"),
                        Side::Right => ("TO", "ADDED"),
                    };
                    serde_json::json!({
                        "text": draft.body,
                        "anchor": {
                            "path": draft.anchor.path,
                            "line": draft.anchor.line,
                            "lineType": line_type,
                            "fileType": file_type,
                        }
                    })
                }
            };
            let val: serde_json::Value = self.http.post_json(&url, &payload).await?;
            let id = val["id"].as_u64().unwrap_or(0);
            Ok(PostedComment {
                id: RemoteId::new(format!("bb:comment:{id}")),
                discussion_id: Some(RemoteId::new(format!("bb:comment:{id}"))),
                body: draft.body,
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
            let parent_id: u64 = self.strip_prefix(discussion_id).parse().unwrap_or(0);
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
            let val: serde_json::Value = self.http.post_json(&url, &payload).await?;
            let id = val["id"].as_u64().unwrap_or(0);
            Ok(PostedComment {
                id: RemoteId::new(format!("bb:comment:{id}")),
                discussion_id: Some(discussion_id.clone()),
                body: body.to_string(),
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
            let id = self.strip_prefix(&target.comment_id);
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
            let id = self.strip_prefix(&target.comment_id);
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
        key: &'a SubjectKey,
        discussion_id: &'a RemoteId,
        resolved: bool,
    ) -> BoxFuture<'a, Result<bool, ForgeError>> {
        Box::pin(async move {
            let id = self.strip_prefix(discussion_id);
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
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            for draft in review.comments {
                self.create_inline_comment(key, draft).await?;
            }
            if let Some(body) = review
                .body
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                self.create_conversation_comment(key, body).await?;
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
            Ok(())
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
