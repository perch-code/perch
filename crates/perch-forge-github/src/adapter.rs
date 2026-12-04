//! GitHub and GitHub Enterprise implementation of `perch-forge`.

use crate::browse;

use std::sync::Arc;

use crate::{Error as GitHubError, GitHub, PullLookup, ReviewCommentDraft};
use jiff::Timestamp;
use perch_core::{
    ChangeRefSpec, Checks, CommentRef, Discussion, ForgeId, ForgeKind, GitProtocol, HistoryPage,
    HistoryStream, HistorySubject, Issue, IssueCloseReason, IssueRights, ItemKind, ItemSubject,
    MentionableUser, MergeResult, Profile, PullEvent, PullRequest, PullRequestOverview,
    PullReviewEvent, ReactionKind, Reactions, RemoteId, RepoKey, SubjectKey, SubjectState,
};
use perch_forge::{
    BoxFuture, BrowsePage, BrowseQuery, ChangeStateAction, CheckProbe, CiForge, Conditional,
    CreateChangeRequest, CreateIssueRequest, Forge, ForgeCapabilities, ForgeError, HistoryForge,
    InlineCommentDraft, IssueForge, IssueRead, MergeOptions, NotificationForge, NotificationPoll,
    ParsedForgeUrl, PostedComment, ReactionForge, RemoteFileForge, ReviewSubmission, ReviewVerdict,
    StarForge, SubjectRead, ViewerIdentity, WebUrlTarget,
};

const PR_TEMPLATES: &[&str] = &[
    ".github/PULL_REQUEST_TEMPLATE.md",
    ".github/pull_request_template.md",
    "PULL_REQUEST_TEMPLATE.md",
];
const ISSUE_TEMPLATES: &[&str] = &[".github/ISSUE_TEMPLATE.md"];

/// Adapter exposing a [`GitHub`] client through the forge-neutral
/// `perch_forge::Forge` trait family.
pub struct GitHubForge {
    id: ForgeId,
    host: String,
    client: Arc<GitHub>,
}

struct IssueConversation {
    value: Discussion,
    complete: bool,
    body_rights_authoritative: bool,
}

impl GitHubForge {
    pub fn new(id: ForgeId, host: impl Into<String>, client: Arc<GitHub>) -> Self {
        let host = host.into().to_ascii_lowercase();
        Self {
            id,
            client: Arc::new(client.for_provider(&host)),
            host,
        }
    }

    pub fn from_config(config: &perch_core::ForgeConfig) -> Result<Self, ForgeError> {
        let client = GitHub::from_config(config)
            .map_err(|err| ForgeError::InvalidRequest(err.to_string()))?;
        Ok(Self::new(config.id.clone(), &config.host, Arc::new(client)))
    }

    pub fn client(&self) -> &Arc<GitHub> {
        &self.client
    }

    fn map_err(&self, err: GitHubError) -> ForgeError {
        match err {
            GitHubError::Unauthorized => ForgeError::Unauthorized {
                forge: self.id.clone(),
            },
            GitHubError::AccessExpired { host, remediation } => ForgeError::AccessExpired {
                forge: self.id.clone(),
                host,
                remediation,
            },
            GitHubError::RateLimited {
                reset_epoch,
                retry_after_secs,
            } => ForgeError::RateLimited {
                forge: self.id.clone(),
                reset_epoch,
                retry_after_secs,
            },
            GitHubError::Status { status: 403, body } => ForgeError::Forbidden(body),
            GitHubError::Status { status: 404, body } => ForgeError::NotFound(body),
            GitHubError::Status { status: 409, body } => ForgeError::Conflict(body),
            GitHubError::Status { status, body } => ForgeError::Status { status, body },
            GitHubError::Network(msg) => ForgeError::Network(msg),
            GitHubError::InvalidRequest(msg) => ForgeError::InvalidRequest(msg),
            GitHubError::Decode(msg) => ForgeError::Decode(msg),
            GitHubError::Graphql(msg) => ForgeError::Graphql(msg),
            GitHubError::HistorySubjectUnavailable => {
                ForgeError::NotFound("history subject unavailable".into())
            }
        }
    }

    async fn read_discussion(
        &self,
        key: &SubjectKey,
        revalidate: bool,
    ) -> Result<(Discussion, bool), ForgeError> {
        if key.kind == ItemKind::PullRequest {
            return self
                .client
                .read_discussion(key.repo.as_str(), key.number, revalidate)
                .await
                .map_err(|e| self.map_err(e));
        }
        let (_, conversation) = self.read_issue(key, revalidate).await?;
        let conversation = conversation?;
        Ok((conversation.value, conversation.complete))
    }

    /// The issue itself can open even when a comments or timeline endpoint is unavailable.
    async fn read_issue(
        &self,
        key: &SubjectKey,
        revalidate: bool,
    ) -> Result<(Issue, Result<IssueConversation, ForgeError>), ForgeError> {
        let version = self.credential_version();
        let repo = key.repo.as_str();
        let (issue, comments, events) = tokio::join!(
            self.client.fetch_issue(repo, key.number),
            self.client.fetch_issue_comments(repo, key.number),
            self.client.read_timeline(repo, key.number, &[], revalidate),
        );
        let issue = issue.map_err(|e| self.map_err(e))?;
        let conversation = async {
            let comments = comments.map_err(|e| self.map_err(e))?;
            let (events, timeline_complete) = match events {
                Ok(answer) => answer,
                Err(e) if revalidate => return Err(self.map_err(e)),
                Err(e) => {
                    tracing::warn!(repo, number = key.number, %e, "could not read issue timeline");
                    (Vec::new(), false)
                }
            };
            let mut value = Discussion {
                node_id: issue.node_id.clone(),
                opened_at: issue.created_at,
                body: issue.body.clone(),
                comments,
                events,
                ..Default::default()
            };
            let (nodes_complete, body_rights_authoritative) = match self
                .client
                .fill_discussion_nodes(&mut value)
                .await
            {
                Ok(false) if revalidate && !value.node_id.is_empty() => {
                    return Err(ForgeError::Decode(
                        "GitHub omitted the issue body node".into(),
                    ));
                }
                Ok(body_read) => (body_read || value.node_id.is_empty(), body_read),
                Err(e) if revalidate => return Err(self.map_err(e)),
                Err(e) => {
                    tracing::warn!(repo, number = key.number, %e, "could not read issue reactions");
                    (false, false)
                }
            };
            Ok(IssueConversation {
                value,
                complete: timeline_complete && nodes_complete,
                body_rights_authoritative,
            })
        }
        .await;
        self.client
            .check_read_credentials(version)
            .map_err(|e| self.map_err(e))?;
        Ok((issue, conversation))
    }

    fn strip_prefix<'a>(&self, id: &'a RemoteId) -> &'a str {
        let raw = id.as_str();
        raw.strip_prefix("gh:node:")
            .or_else(|| raw.strip_prefix("gh:rest:"))
            .unwrap_or(raw)
    }
}

fn to_review_draft(draft: &InlineCommentDraft) -> ReviewCommentDraft {
    ReviewCommentDraft {
        path: draft.anchor.path.clone(),
        line: u64::from(draft.anchor.line),
        side: draft.anchor.side,
        start_line: draft.anchor.start_line.map(u64::from),
        start_side: draft.anchor.start_line.map(|_| draft.anchor.side),
        body: draft.body.clone(),
    }
}

impl Forge for GitHubForge {
    fn id(&self) -> &ForgeId {
        &self.id
    }

    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn host(&self) -> &str {
        &self.host
    }

    fn capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities::NOTIFICATIONS
            | ForgeCapabilities::BATCH_REVIEWS
            | ForgeCapabilities::THREAD_RESOLUTION
            | ForgeCapabilities::SUGGESTIONS
            | ForgeCapabilities::REACTIONS
            | ForgeCapabilities::ISSUES
            | ForgeCapabilities::CI_CHECKS
            | ForgeCapabilities::MERGE_ADMIN_BYPASS
            | ForgeCapabilities::DRAFT_TOGGLE
            | ForgeCapabilities::STARS
            | ForgeCapabilities::HISTORY_SYNC
            | ForgeCapabilities::REMOTE_FILE_COMMIT
    }

    fn parse_remote_url(&self, url: &str) -> Option<RepoKey> {
        let url = url.trim();
        let (authority, path) = if let Some((_, rest)) = url.split_once("://") {
            rest.split_once('/')?
        } else if url.starts_with('/') || url.starts_with('.') {
            return None;
        } else {
            url.split_once(':')?
        };
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, h)| h)
            .split_once(':')
            .map_or(
                authority.rsplit_once('@').map_or(authority, |(_, h)| h),
                |(h, _)| h,
            );
        if !host.eq_ignore_ascii_case(&self.host) {
            return None;
        }
        let key = RepoKey::new(&self.host, path).ok()?;
        // GitHub repositories always have exactly two segments: owner/repo.
        if key.path().split('/').count() != 2 {
            return None;
        }
        Some(key)
    }

    fn clone_url(&self, repo: &RepoKey, protocol: GitProtocol) -> String {
        match protocol {
            GitProtocol::Ssh => format!("git@{}:{}.git", self.host, repo.path()),
            GitProtocol::Https => format!("https://{}/{}.git", self.host, repo.path()),
        }
    }

    fn web_url(&self, target: &WebUrlTarget) -> String {
        match target {
            WebUrlTarget::Repo(r) => format!("https://{}/{}", self.host, r.path()),
            WebUrlTarget::Subject(s) => match s.kind {
                ItemKind::PullRequest => {
                    format!("https://{}/{}/pull/{}", self.host, s.repo.path(), s.number)
                }
                ItemKind::Issue => {
                    format!(
                        "https://{}/{}/issues/{}",
                        self.host,
                        s.repo.path(),
                        s.number
                    )
                }
            },
            WebUrlTarget::Commit { repo, sha } => {
                format!("https://{}/{}/commit/{sha}", self.host, repo.path())
            }
            WebUrlTarget::User(login) => format!("https://{}/{login}", self.host),
            WebUrlTarget::Pipeline { repo, id } => {
                format!("https://{}/{}/actions/runs/{id}", self.host, repo.path())
            }
        }
    }

    fn parse_web_url(&self, raw: &str) -> Option<ParsedForgeUrl> {
        let parsed = url::Url::parse(raw.trim()).ok()?;
        let host = parsed.host_str()?.trim_start_matches("www.");
        if !host.eq_ignore_ascii_case(&self.host) {
            return None;
        }
        let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
        let [owner, repo, what, number, ..] = segments.as_slice() else {
            return None;
        };
        let kind = match *what {
            "pull" | "pulls" => ItemKind::PullRequest,
            "issues" => ItemKind::Issue,
            _ => return None,
        };
        let number = number.parse::<u64>().ok().filter(|n| *n > 0)?;
        let repo_key = RepoKey::new(&self.host, &format!("{owner}/{repo}")).ok()?;
        let comment_id = parsed.fragment().and_then(|frag| {
            frag.strip_prefix("issuecomment-")
                .or_else(|| frag.strip_prefix("discussion_r"))
                .map(|id| RemoteId::new(format!("gh:rest:{id}")))
        });
        Some(ParsedForgeUrl {
            subject: SubjectKey::new(repo_key, kind, number),
            comment_id,
        })
    }

    fn change_ref_spec(
        &self,
        number: u64,
        head_sha: &str,
    ) -> Result<ChangeRefSpec, perch_core::ChangeRefError> {
        ChangeRefSpec::github(number, head_sha)
    }

    fn template_paths(&self, kind: ItemKind) -> &'static [&'static str] {
        match kind {
            ItemKind::PullRequest => PR_TEMPLATES,
            ItemKind::Issue => ISSUE_TEMPLATES,
        }
    }

    fn git_credential_username(&self) -> &'static str {
        "x-access-token"
    }

    fn credential_version(&self) -> Option<perch_http::CredentialVersion> {
        self.client.credential_version()
    }

    fn viewer(&self) -> BoxFuture<'_, Result<ViewerIdentity, ForgeError>> {
        Box::pin(async move {
            let user = self.client.viewer().await.map_err(|e| self.map_err(e))?;
            Ok(ViewerIdentity {
                login: user.login,
                name: None,
                avatar_url: (!user.avatar_url.is_empty()).then_some(user.avatar_url),
            })
        })
    }

    fn profile<'a>(&'a self, login: &'a str) -> BoxFuture<'a, Result<Option<Profile>, ForgeError>> {
        Box::pin(async move {
            self.client
                .profile(login)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn fetch_avatar<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_avatar(url)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn authenticates_media(&self, url: &str) -> bool {
        self.client.authenticates_media(url)
    }

    fn fetch_media<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_picture(url)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn fetch_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<PullRequest, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_pull_request(key.repo.as_str(), key.number)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn fetch_change_request_conditional<'a>(
        &'a self,
        key: &'a SubjectKey,
        validator: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<PullRequest>, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_pull_request_conditional(key.repo.as_str(), key.number, validator)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn fetch_subject_states<'a>(
        &'a self,
        keys: &'a [SubjectKey],
    ) -> BoxFuture<'a, Result<Vec<(SubjectKey, SubjectRead)>, ForgeError>> {
        Box::pin(async move {
            let mut seen = std::collections::HashSet::new();
            let mut subjects = Vec::new();
            for key in keys {
                if key.repo.host() != self.host || key.repo.path().split('/').count() != 2 {
                    return Err(ForgeError::InvalidRequest(format!(
                        "unexpected GitHub repository {}",
                        key.repo
                    )));
                }
                let pair = (key.repo.clone(), key.number);
                if seen.insert(pair.clone()) {
                    subjects.push(pair);
                }
            }
            let mut found = Vec::new();
            let requested: std::collections::HashSet<_> = keys.iter().collect();
            for batch in subjects.chunks(50) {
                for ((repo, number), state) in self
                    .client
                    .look_at_states(batch)
                    .await
                    .map_err(|e| self.map_err(e))?
                {
                    let kind = match state {
                        SubjectState::IssueOpen
                        | SubjectState::IssueClosed
                        | SubjectState::IssueNotPlanned => ItemKind::Issue,
                        _ => ItemKind::PullRequest,
                    };
                    let key = SubjectKey::new(repo, kind, number);
                    if requested.contains(&key) {
                        found.push((
                            key,
                            SubjectRead {
                                state,
                                subject: None,
                            },
                        ));
                    }
                }
            }
            Ok(found)
        })
    }

    fn fetch_change_overview<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<PullRequestOverview, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_pull_request_overview(key.repo.as_str(), key.number)
                .await
                .map_err(|e| self.map_err(e))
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
            let head_owner = head_repo.namespace().unwrap_or(head_repo.path());
            match self
                .client
                .find_pull_for_branch(repo.as_str(), head_owner, branch, etag)
                .await
                .map_err(|e| self.map_err(e))?
            {
                PullLookup::Unchanged => Ok(Conditional::Unchanged),
                PullLookup::Answer { pull, etag } => Ok(Conditional::Changed {
                    value: pull.map(|p| *p),
                    validator: etag,
                }),
            }
        })
    }

    fn create_change_request(
        &self,
        req: CreateChangeRequest,
    ) -> BoxFuture<'_, Result<PullRequest, ForgeError>> {
        Box::pin(async move {
            let head = match &req.head_repo {
                Some(hr) if hr != &req.repo => {
                    let owner = hr.namespace().unwrap_or(hr.path());
                    format!("{owner}:{}", req.head_branch)
                }
                _ => req.head_branch,
            };
            self.client
                .create_pull_request(
                    req.repo.as_str(),
                    &head,
                    &req.base_branch,
                    &req.title,
                    &req.body,
                    req.draft,
                )
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn merge_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
        opts: MergeOptions,
    ) -> BoxFuture<'a, Result<MergeResult, ForgeError>> {
        Box::pin(async move {
            self.client
                .merge_pull_request(
                    key.repo.as_str(),
                    key.number,
                    &opts.head_sha,
                    opts.method,
                    opts.commit_message.as_ref(),
                )
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn set_change_state<'a>(
        &'a self,
        key: &'a SubjectKey,
        action: ChangeStateAction,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            match action {
                ChangeStateAction::Close => self
                    .client
                    .close_pull_request(key.repo.as_str(), key.number)
                    .await
                    .map(|_| ())
                    .map_err(|e| self.map_err(e)),
                ChangeStateAction::Reopen => self
                    .client
                    .reopen_pull_request(key.repo.as_str(), key.number)
                    .await
                    .map(|_| ())
                    .map_err(|e| self.map_err(e)),
            }
        })
    }

    fn set_change_draft<'a>(
        &'a self,
        key: &'a SubjectKey,
        draft: bool,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            self.client
                .set_pull_request_draft(key.repo.as_str(), key.number, draft)
                .await
                .map(|_| ())
                .map_err(|e| self.map_err(e))
        })
    }

    fn set_requested_reviewers<'a>(
        &'a self,
        key: &'a SubjectKey,
        reviewers: &'a [String],
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            self.client
                .set_requested_reviewers(key.repo.as_str(), key.number, reviewers, true)
                .await
                .map(|_| ())
                .map_err(|e| self.map_err(e))
        })
    }

    fn fetch_discussion<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<Discussion, ForgeError>> {
        Box::pin(async move { Ok(self.read_discussion(key, false).await?.0) })
    }

    fn fetch_discussion_conditional<'a>(
        &'a self,
        key: &'a SubjectKey,
        validator: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<Discussion>, ForgeError>> {
        Box::pin(async move {
            let (discussion, complete) = self.read_discussion(key, validator.is_some()).await?;
            if complete {
                Conditional::from_snapshot(discussion, validator)
            } else {
                Ok(Conditional::Changed {
                    value: discussion,
                    validator: None,
                })
            }
        })
    }

    fn fetch_timeline<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<Vec<PullEvent>, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_timeline(key.repo.as_str(), key.number, &[])
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn create_conversation_comment<'a>(
        &'a self,
        key: &'a SubjectKey,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            let comment = self
                .client
                .create_issue_comment(key.repo.as_str(), key.number, body)
                .await
                .map_err(|e| self.map_err(e))?;
            Ok(PostedComment {
                id: RemoteId::new(if !comment.node_id.is_empty() {
                    format!("gh:node:{}", comment.node_id)
                } else {
                    format!("gh:rest:{}", comment.id)
                }),
                discussion_id: None,
                body: comment.body,
                html_url: (!comment.html_url.is_empty()).then_some(comment.html_url),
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
            let gh_draft = to_review_draft(&draft);
            let comment = self
                .client
                .create_review_comment(
                    key.repo.as_str(),
                    key.number,
                    &draft.anchor.commit_sha,
                    &gh_draft,
                )
                .await
                .map_err(|e| self.map_err(e))?;
            Ok(PostedComment {
                id: RemoteId::new(if !comment.node_id.is_empty() {
                    format!("gh:node:{}", comment.node_id)
                } else {
                    format!("gh:rest:{}", comment.id)
                }),
                discussion_id: Some(RemoteId::new(format!("gh:rest:{}", comment.id))),
                body: comment.body,
                html_url: (!comment.html_url.is_empty()).then_some(comment.html_url),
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
            let root_id: u64 = self
                .strip_prefix(discussion_id)
                .parse()
                .map_err(|_| {
                    ForgeError::InvalidRequest(format!(
                        "GitHub review comment reply requires numeric root comment id, got {discussion_id}"
                    ))
                })?;
            let comment = self
                .client
                .reply_to_review_comment(key.repo.as_str(), key.number, root_id, body)
                .await
                .map_err(|e| self.map_err(e))?;
            Ok(PostedComment {
                id: RemoteId::new(if !comment.node_id.is_empty() {
                    format!("gh:node:{}", comment.node_id)
                } else {
                    format!("gh:rest:{}", comment.id)
                }),
                discussion_id: Some(discussion_id.clone()),
                body: comment.body,
                html_url: (!comment.html_url.is_empty()).then_some(comment.html_url),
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
            let node_id = self.strip_prefix(&target.comment_id);
            let edited = self
                .client
                .update_comment(node_id, target.kind, body)
                .await
                .map_err(|e| self.map_err(e))?;
            Ok(PostedComment {
                id: target.comment_id.clone(),
                discussion_id: target.discussion_id.clone(),
                body: edited.body,
                html_url: None,
                subject_updated_at: edited.updated_at,
            })
        })
    }

    fn delete_comment<'a>(
        &'a self,
        target: &'a CommentRef,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            let node_id = self.strip_prefix(&target.comment_id);
            self.client
                .delete_comment(node_id, target.kind)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn set_discussion_resolved<'a>(
        &'a self,
        _key: &'a SubjectKey,
        discussion_id: &'a RemoteId,
        resolved: bool,
    ) -> BoxFuture<'a, Result<bool, ForgeError>> {
        Box::pin(async move {
            let node_id = self.strip_prefix(discussion_id);
            self.client
                .set_review_thread_resolved(node_id, resolved)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn submit_review<'a>(
        &'a self,
        key: &'a SubjectKey,
        review: ReviewSubmission,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            let event = match review.verdict {
                ReviewVerdict::Comment => PullReviewEvent::Comment,
                ReviewVerdict::Approve => PullReviewEvent::Approve,
                ReviewVerdict::RequestChanges => PullReviewEvent::RequestChanges,
            };
            let drafts: Vec<ReviewCommentDraft> =
                review.comments.iter().map(to_review_draft).collect();
            self.client
                .submit_pull_request_review(
                    key.repo.as_str(),
                    key.number,
                    &review.commit_sha,
                    review.body.as_deref().unwrap_or(""),
                    event,
                    &drafts,
                )
                .await
                .map(|_| ())
                .map_err(|e| self.map_err(e))
        })
    }

    fn browse<'a>(
        &'a self,
        query: &'a BrowseQuery,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BrowsePage, ForgeError>> {
        Box::pin(async move {
            let compiled = browse::compile_search_query(query);
            let page: u32 = cursor.and_then(|c| c.parse().ok()).unwrap_or(1);
            let per_page = if query.limit == 0 {
                30
            } else {
                query.limit.min(100)
            };
            self.client
                .search_issues(&compiled, page, per_page)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn mentionable_users<'a>(
        &'a self,
        repo: &'a RepoKey,
        prefix: &'a str,
    ) -> BoxFuture<'a, Result<Vec<MentionableUser>, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_mentionable_users(repo.as_str(), prefix, 25)
                .await
                .map_err(|e| self.map_err(e))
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
    fn history(&self) -> Option<&dyn HistoryForge> {
        Some(self)
    }
    fn remote_files(&self) -> Option<&dyn RemoteFileForge> {
        Some(self)
    }
    fn stars(&self) -> Option<&dyn StarForge> {
        Some(self)
    }
}

impl NotificationForge for GitHubForge {
    fn poll_notifications<'a>(
        &'a self,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<NotificationPoll>, ForgeError>> {
        Box::pin(async move {
            let list = self
                .client
                .list_threads_if_changed(cursor)
                .await
                .map_err(|e| self.map_err(e))?;
            if list.unchanged {
                return Ok(Conditional::Unchanged);
            }
            Ok(Conditional::Changed {
                value: NotificationPoll {
                    threads: list.threads,
                    cursor: list.etag.clone(),
                    poll_interval_secs: Some(list.poll_interval.as_secs()),
                },
                validator: list.etag,
            })
        })
    }

    fn fetch_notification<'a>(
        &'a self,
        thread_id: &'a RemoteId,
    ) -> BoxFuture<'a, Result<Option<perch_core::Thread>, ForgeError>> {
        Box::pin(async move {
            let thread = self
                .client
                .fetch_thread(self.strip_prefix(thread_id))
                .await
                .map_err(|e| self.map_err(e))?;
            Ok(Some(thread))
        })
    }

    fn mark_read<'a>(&'a self, thread_id: &'a RemoteId) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            self.client
                .mark_thread_read(self.strip_prefix(thread_id))
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn mark_done<'a>(&'a self, thread_id: &'a RemoteId) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            self.client
                .mark_thread_done(self.strip_prefix(thread_id))
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn ignore<'a>(&'a self, thread_id: &'a RemoteId) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            self.client
                .ignore_thread(self.strip_prefix(thread_id))
                .await
                .map_err(|e| self.map_err(e))
        })
    }
}

impl IssueForge for GitHubForge {
    fn fetch_issue_view<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<IssueRead, ForgeError>> {
        Box::pin(async move {
            let (mut issue, conversation) = self.read_issue(key, false).await?;
            let mut body_rights_authoritative = false;
            let discussion = match conversation {
                Ok(read) => {
                    body_rights_authoritative = read.body_rights_authoritative;
                    if body_rights_authoritative {
                        issue.reactions = read.value.reactions.clone();
                        issue.viewer_can_update = read.value.viewer_can_update;
                    }
                    Some(read.value)
                }
                Err(e) => {
                    tracing::warn!(repo = %key.repo, number = key.number, %e, "could not read issue conversation");
                    None
                }
            };
            Ok(IssueRead {
                issue,
                discussion,
                body_rights_authoritative,
            })
        })
    }

    fn fetch_issue<'a>(&'a self, key: &'a SubjectKey) -> BoxFuture<'a, Result<Issue, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_issue(key.repo.as_str(), key.number)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn create_issue(&self, req: CreateIssueRequest) -> BoxFuture<'_, Result<Issue, ForgeError>> {
        Box::pin(async move {
            if req.labels.is_empty() {
                self.client
                    .create_issue(req.repo.as_str(), &req.title, &req.body)
                    .await
                    .map_err(|e| self.map_err(e))
            } else {
                let labels: Vec<&str> = req.labels.iter().map(String::as_str).collect();
                self.client
                    .create_issue_labeled(req.repo.as_str(), &req.title, &req.body, &labels)
                    .await
                    .map_err(|e| self.map_err(e))
            }
        })
    }

    fn close_issue<'a>(
        &'a self,
        key: &'a SubjectKey,
        reason: Option<IssueCloseReason>,
    ) -> BoxFuture<'a, Result<Issue, ForgeError>> {
        Box::pin(async move {
            self.client
                .close_issue(
                    key.repo.as_str(),
                    key.number,
                    reason.unwrap_or(IssueCloseReason::Completed),
                )
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn reopen_issue<'a>(&'a self, key: &'a SubjectKey) -> BoxFuture<'a, Result<Issue, ForgeError>> {
        Box::pin(async move {
            self.client
                .reopen_issue(key.repo.as_str(), key.number)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn viewer_issue_rights<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<IssueRights, ForgeError>> {
        Box::pin(async move {
            self.client
                .viewer_can_close_issue(key.repo.as_str(), key.number)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
}

impl CiForge for GitHubForge {
    fn fetch_checks<'a>(
        &'a self,
        key: &'a SubjectKey,
        head_sha: &'a str,
    ) -> BoxFuture<'a, Result<Checks, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_commit_checks(key.repo.as_str(), head_sha)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn probe_checks<'a>(
        &'a self,
        key: &'a SubjectKey,
        head_sha: &'a str,
        validator: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<CheckProbe>, ForgeError>> {
        Box::pin(async move {
            crate::client::validate_commit_oid(head_sha).map_err(|e| self.map_err(e))?;
            let version = self.credential_version();
            let full = || async {
                let checks = self.fetch_checks(key, head_sha).await?;
                CheckProbe::from_checks(checks, validator)
            };
            let result = if validator.is_some_and(|v| v.starts_with("sha256:")) {
                full().await?
            } else {
                let previous =
                    validator.and_then(|raw| serde_json::from_str::<crate::CheckTags>(raw).ok());
                let empty = crate::CheckTags::default();
                let probe = self
                    .client
                    .probe_checks(
                        key.repo.as_str(),
                        head_sha,
                        previous.as_ref().unwrap_or(&empty),
                    )
                    .await
                    .map_err(|e| self.map_err(e))?;
                if probe.needs_full_rollup {
                    full().await?
                } else if previous.as_ref() == Some(&probe.tags) {
                    Conditional::Unchanged
                } else {
                    let tags = serde_json::to_string(&probe.tags)
                        .map_err(|e| ForgeError::Decode(e.to_string()))?;
                    Conditional::Changed {
                        value: probe
                            .seen
                            .map_or(CheckProbe::Incomplete, CheckProbe::States),
                        validator: Some(tags),
                    }
                }
            };
            self.client
                .check_read_credentials(version)
                .map_err(|e| self.map_err(e))?;
            Ok(result)
        })
    }
}

impl ReactionForge for GitHubForge {
    fn set_reaction<'a>(
        &'a self,
        target: &'a CommentRef,
        kind: ReactionKind,
        add: bool,
    ) -> BoxFuture<'a, Result<Reactions, ForgeError>> {
        Box::pin(async move {
            let node_id = self.strip_prefix(&target.comment_id);
            self.client
                .set_reaction(node_id, kind, add)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
}

impl HistoryForge for GitHubForge {
    fn history_page<'a>(
        &'a self,
        repo: &'a RepoKey,
        stream: HistoryStream,
        since: Option<Timestamp>,
        next_path: Option<&'a str>,
    ) -> BoxFuture<'a, Result<HistoryPage, ForgeError>> {
        Box::pin(async move {
            self.client
                .history_page(repo.as_str(), stream, since, next_path)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn fetch_history_subject<'a>(
        &'a self,
        repo: &'a RepoKey,
        subject: HistorySubject,
    ) -> BoxFuture<'a, Result<Option<(ItemSubject, Discussion)>, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_history_subject(repo.as_str(), repo.as_str(), subject)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
}

impl RemoteFileForge for GitHubForge {
    fn read_file<'a>(
        &'a self,
        repo: &'a RepoKey,
        git_ref: &'a str,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ForgeError>> {
        Box::pin(async move {
            match self.client.file_text(repo.as_str(), git_ref, path).await {
                Ok(Ok(text)) => Ok(Some(text)),
                Ok(Err(crate::Unreadable::Missing))
                | Err(GitHubError::Status { status: 404, .. }) => Ok(None),
                Ok(Err(unreadable)) => Err(ForgeError::Decode(format!("{unreadable:?}"))),
                Err(e) => Err(self.map_err(e)),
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
            let (headline, body) = message.split_once('\n').unwrap_or((message, ""));
            self.client
                .commit_file(
                    repo.as_str(),
                    branch,
                    expected_head_sha,
                    path,
                    contents,
                    headline.trim(),
                    body.trim(),
                )
                .await
                .map_err(|e| self.map_err(e))
        })
    }
}

impl StarForge for GitHubForge {
    fn is_starred<'a>(&'a self, repo: &'a RepoKey) -> BoxFuture<'a, Result<bool, ForgeError>> {
        Box::pin(async move {
            let (_, starred) = self
                .client
                .fetch_star(repo.as_str())
                .await
                .map_err(|e| self.map_err(e))?;
            Ok(starred)
        })
    }

    fn add_star<'a>(&'a self, repo: &'a RepoKey) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            let (node_id, starred) = self
                .client
                .fetch_star(repo.as_str())
                .await
                .map_err(|e| self.map_err(e))?;
            if starred {
                return Ok(());
            }
            self.client
                .add_star(&node_id)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
}
