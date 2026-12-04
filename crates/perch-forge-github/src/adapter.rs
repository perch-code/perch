//! GitHub and GitHub Enterprise implementation of `perch-forge`.

use crate::browse;
use crate::client::{CommentReceipt, CreatedComment};

use std::sync::Arc;

use crate::{Error as GitHubError, GitHub, PullLookup, ReviewCommentDraft};
use jiff::Timestamp;
use perch_core::{
    ChangeRefSpec, Checks, CommentKind, CommentRef, Discussion, DiscussionHandle, ForgeId,
    ForgeKind, GitProtocol, HistoryPage, HistoryStream, HistorySubject, Issue, IssueCloseReason,
    IssueRights, ItemKind, ItemSubject, MentionableUser, MergeResult, Profile, PullEvent,
    PullRequest, PullRequestOverview, PullReviewEvent, ReactionKind, Reactions, RemoteHandle,
    RemoteId, RepoKey, Review, ReviewComment, SubjectKey, SubjectState,
};
use perch_forge::{
    BoxFuture, BrowsePage, BrowseQuery, ChangeStateAction, CheckProbe, CiForge, Conditional,
    CreateChangeRequest, CreateIssueRequest, Forge, ForgeCapabilities, ForgeError, HistoryForge,
    InlineCommentDraft, IssueForge, IssueRead, MergeOptions, NotificationForge, NotificationPoll,
    ParsedForgeUrl, PostedComment, PostedCommentData, ReactionForge, RemoteFileForge,
    ReviewSubmission, ReviewVerdict, StarForge, SubjectRead, SubmittedReview, ViewerIdentity,
    WebUrlTarget,
};

const PR_TEMPLATES: &[&str] = &[
    ".github/PULL_REQUEST_TEMPLATE.md",
    ".github/pull_request_template.md",
    "docs/PULL_REQUEST_TEMPLATE.md",
    "PULL_REQUEST_TEMPLATE.md",
];
const ISSUE_TEMPLATES: &[&str] = &[".github/ISSUE_TEMPLATE.md"];

/// Adapter exposing a [`GitHub`] client through the forge-neutral
/// `perch_forge::Forge` trait family.
pub struct GitHubForge {
    id: ForgeId,
    host: String,
    urls: Option<perch_forge::GitRemoteUrls>,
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
            urls: perch_forge::GitRemoteUrls::new(&host, None, None, None),
            host,
        }
    }

    pub fn from_config(config: &perch_core::ForgeConfig) -> Result<Self, ForgeError> {
        let client = GitHub::from_config(config)
            .map_err(|err| ForgeError::InvalidRequest(err.to_string()))?;
        Self::with_client(config, Arc::new(client))
    }

    fn with_client(
        config: &perch_core::ForgeConfig,
        client: Arc<GitHub>,
    ) -> Result<Self, ForgeError> {
        let urls = perch_forge::GitRemoteUrls::new(
            &config.connection.host,
            config.connection.web_base_path.as_deref(),
            config.connection.ssh_user.as_deref(),
            config.connection.ssh_port,
        )
        .ok_or_else(|| {
            ForgeError::InvalidRequest("invalid GitHub repository URL configuration".into())
        })?;
        let mut forge = Self::new(config.id.clone(), urls.host(), client);
        forge.urls = Some(urls);
        Ok(forge)
    }

    pub fn client(&self) -> &Arc<GitHub> {
        &self.client
    }

    fn map_err(&self, err: GitHubError) -> ForgeError {
        match err {
            GitHubError::Unconfigured => ForgeError::Unconfigured {
                forge: self.id.clone(),
            },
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
            let (mut value, complete) = self
                .client
                .read_discussion(&key.repo, key.number, revalidate)
                .await
                .map_err(|e| self.map_err(e))?;
            index_comments(key, &mut value);
            return Ok((value, complete));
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
        let repo = &key.repo;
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
                    tracing::warn!(%repo, number = key.number, %e, "could not read issue timeline");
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
                    tracing::warn!(%repo, number = key.number, %e, "could not read issue reactions");
                    (false, false)
                }
            };
            index_comments(key, &mut value);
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

    fn check_subject(&self, key: &SubjectKey) -> Result<(), ForgeError> {
        if key.repo.host() != self.host
            || key.repo.path().split('/').count() != 2
            || key.number == 0
        {
            return Err(ForgeError::InvalidRequest(
                "invalid subject for this GitHub account".into(),
            ));
        }
        Ok(())
    }

    fn check_kind(&self, key: &SubjectKey, expected: ItemKind) -> Result<(), ForgeError> {
        self.check_subject(key)?;
        if key.kind != expected {
            return Err(ForgeError::InvalidRequest(
                "incorrect GitHub subject kind".into(),
            ));
        }
        Ok(())
    }

    fn thread_ids(
        &self,
        thread: &DiscussionHandle,
    ) -> Result<(Option<u64>, Option<String>), ForgeError> {
        self.check_subject(&thread.subject)?;
        if thread.subject.kind != ItemKind::PullRequest {
            return Err(ForgeError::InvalidRequest(
                "GitHub review threads require a pull request".into(),
            ));
        }
        let disc_root = thread
            .discussion_id
            .as_ref()
            .and_then(|id| decode_thread_root(id.as_str()));
        let root = match (thread.root_comment_id.filter(|&n| n > 0), disc_root) {
            (Some(a), Some(b)) if a != b => {
                return Err(ForgeError::InvalidRequest(
                    "inconsistent GitHub review thread IDs".into(),
                ));
            }
            (a, b) => a.or(b),
        };
        let raw = thread
            .handle
            .as_ref()
            .map(RemoteHandle::as_str)
            .or_else(|| thread.discussion_id.as_ref().map(RemoteId::as_str));
        let Some(raw) = raw else {
            return Ok((root, None));
        };
        if let Some(v0) = perch_core::decode_legacy_v0(&RemoteHandle::new(raw)) {
            let v0_root = v0
                .github_id
                .as_deref()
                .and_then(parse_positive_u64)
                .or_else(|| v0.remote_id.as_deref().and_then(decode_thread_root));
            if let (Some(a), Some(b)) = (root, v0_root) {
                if a != b {
                    return Err(ForgeError::InvalidRequest(
                        "inconsistent GitHub review thread IDs".into(),
                    ));
                }
            }
            let node = v0
                .node_id
                .filter(|n| !n.is_empty())
                .map(|n| graphql_id(&n).map(str::to_owned))
                .transpose()?;
            return Ok((v0_root.or(root), node));
        }
        if let Some(id) =
            parse_prefixed_id(raw, "gh:rc:").or_else(|| parse_prefixed_id(raw, "gh:rest:"))
        {
            if root.is_some_and(|r| r != id) {
                return Err(ForgeError::InvalidRequest(
                    "inconsistent GitHub review thread IDs".into(),
                ));
            }
            return Ok((Some(id), None));
        }
        if raw.starts_with("gh:") && !raw.starts_with("gh:node:") {
            return Err(ForgeError::InvalidRequest(
                "invalid GitHub review thread ID".into(),
            ));
        }
        Ok((root, Some(graphql_id(raw)?.to_owned())))
    }

    async fn resolve_comment_node_by_id(
        &self,
        subject: &SubjectKey,
        kind: CommentKind,
        id: u64,
    ) -> Result<String, ForgeError> {
        let version = self.credential_version();
        let node = self
            .client
            .comment_node_id(subject, kind, id)
            .await
            .map_err(|e| self.map_err(e))?;
        self.client
            .check_read_credentials(version)
            .map_err(|e| self.map_err(e))?;
        Ok(graphql_id(&node)?.to_owned())
    }

    async fn comment_node(&self, target: &CommentRef) -> Result<String, ForgeError> {
        self.check_subject(&target.subject)?;
        match (target.subject.kind, target.kind) {
            (ItemKind::Issue, CommentKind::IssueBody | CommentKind::Conversation) => {}
            (ItemKind::PullRequest, kind) if kind != CommentKind::IssueBody => {}
            _ => {
                return Err(ForgeError::InvalidRequest(
                    "GitHub comment kind does not match the subject".into(),
                ))
            }
        }
        if target
            .discussion
            .as_ref()
            .is_some_and(|d| d.subject != target.subject)
        {
            return Err(ForgeError::InvalidRequest(
                "comment belongs to another discussion".into(),
            ));
        }
        let raw = target.comment_id.as_str();
        if let Some(v0) = perch_core::decode_legacy_v0(&RemoteHandle::new(raw)) {
            if let Some(node) = v0.node_id.filter(|n| !n.is_empty()) {
                return Ok(graphql_id(&node)?.to_owned());
            }
            if let Some(id) = v0.github_id.as_deref().and_then(parse_positive_u64) {
                return self
                    .resolve_comment_node_by_id(&target.subject, target.kind, id)
                    .await;
            }
            if let Some(remote) = v0.remote_id.as_deref() {
                if let Some(id) = parse_prefixed_id(remote, "gh:ic:")
                    .or_else(|| parse_prefixed_id(remote, "gh:rc:"))
                    .or_else(|| parse_prefixed_id(remote, "gh:rev:"))
                    .or_else(|| parse_prefixed_id(remote, "gh:rest:"))
                {
                    return self
                        .resolve_comment_node_by_id(&target.subject, target.kind, id)
                        .await;
                }
            }
        }
        if raw == "gh:body" {
            if !matches!(
                target.kind,
                CommentKind::IssueBody | CommentKind::PullRequestBody
            ) {
                return Err(ForgeError::InvalidRequest(
                    "gh:body target requires body comment kind".into(),
                ));
            }
            return self
                .resolve_comment_node_by_id(&target.subject, target.kind, 0)
                .await;
        }
        if let Some((expected, id)) = parse_typed_rest_id(raw)? {
            if let Some(allowed) = expected {
                if allowed != target.kind {
                    return Err(ForgeError::InvalidRequest(
                        "GitHub comment ID kind does not match target".into(),
                    ));
                }
            }
            if target.native_id.is_some_and(|n| n != id) {
                return Err(ForgeError::InvalidRequest(
                    "invalid GitHub database ID".into(),
                ));
            }
            return self
                .resolve_comment_node_by_id(&target.subject, target.kind, id)
                .await;
        }
        Ok(graphql_id(raw)?.to_owned())
    }

    fn strip_prefix<'a>(&self, id: &'a RemoteId) -> &'a str {
        let raw = id.as_str();
        raw.strip_prefix("gh:node:")
            .or_else(|| raw.strip_prefix("gh:rest:"))
            .unwrap_or(raw)
    }
}

fn parse_positive_u64(raw: &str) -> Option<u64> {
    (!raw.is_empty() && !raw.starts_with('0') && raw.bytes().all(|b| b.is_ascii_digit()))
        .then(|| raw.parse::<u64>().ok())
        .flatten()
        .filter(|&n| n > 0)
}

fn parse_prefixed_id(raw: &str, prefix: &str) -> Option<u64> {
    raw.strip_prefix(prefix).and_then(parse_positive_u64)
}

fn decode_thread_root(raw: &str) -> Option<u64> {
    parse_prefixed_id(raw, "gh:rc:").or_else(|| parse_prefixed_id(raw, "gh:rest:"))
}

fn parse_typed_rest_id(raw: &str) -> Result<Option<(Option<CommentKind>, u64)>, ForgeError> {
    let checks = [
        ("gh:ic:", Some(CommentKind::Conversation)),
        ("gh:rc:", Some(CommentKind::Line)),
        ("gh:rev:", Some(CommentKind::Review)),
        ("gh:rest:", None),
    ];
    for (prefix, kind) in checks {
        if raw.starts_with(prefix) {
            let id = parse_prefixed_id(raw, prefix)
                .ok_or_else(|| ForgeError::InvalidRequest("invalid GitHub database ID".into()))?;
            return Ok(Some((kind, id)));
        }
    }
    Ok(None)
}

fn graphql_id(raw: &str) -> Result<&str, ForgeError> {
    let id = raw.strip_prefix("gh:node:").unwrap_or(raw);
    if id.is_empty()
        || id.bytes().all(|b| b.is_ascii_digit())
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'/' | b'='))
    {
        return Err(ForgeError::InvalidRequest(
            "expected a GitHub GraphQL node ID".into(),
        ));
    }
    Ok(id)
}

fn comment_target(
    key: &SubjectKey,
    kind: CommentKind,
    node: &str,
    id: Option<u64>,
    discussion: Option<DiscussionHandle>,
) -> Option<CommentRef> {
    let native_id = id.filter(|n| *n > 0);
    let comment_id = match kind {
        CommentKind::IssueBody | CommentKind::PullRequestBody => {
            if node.is_empty() && native_id.is_none() {
                return None;
            }
            RemoteId::new("gh:body")
        }
        CommentKind::Conversation => match native_id {
            Some(id) => RemoteId::new(format!("gh:ic:{id}")),
            None if !node.is_empty() => RemoteId::new(format!("gh:node:{node}")),
            None => return None,
        },
        CommentKind::Line | CommentKind::FileComment => match native_id {
            Some(id) => RemoteId::new(format!("gh:rc:{id}")),
            None if !node.is_empty() => RemoteId::new(format!("gh:node:{node}")),
            None => return None,
        },
        CommentKind::Review => match native_id {
            Some(id) => RemoteId::new(format!("gh:rev:{id}")),
            None if !node.is_empty() => RemoteId::new(format!("gh:node:{node}")),
            None => return None,
        },
    };
    Some(CommentRef {
        subject: key.clone(),
        kind,
        comment_id,
        native_id,
        discussion,
    })
}

fn thread_handle(key: &SubjectKey, root: u64, node: Option<&str>) -> DiscussionHandle {
    let root_id = (root > 0).then_some(root);
    let node = node.filter(|n| !n.is_empty());
    DiscussionHandle {
        subject: key.clone(),
        discussion_id: root_id.map(|r| RemoteId::new(format!("gh:rc:{r}"))),
        root_comment_id: root_id,
        handle: node
            .map(RemoteHandle::new)
            .or_else(|| root_id.map(|r| RemoteHandle::new(format!("gh:rc:{r}")))),
    }
}

fn index_comments(key: &SubjectKey, read: &mut Discussion) {
    let mut insert = |node: &str, kind, id, thread| {
        if let Some(target) = comment_target(key, kind, node, id, thread) {
            let id = if node.is_empty() {
                target.comment_id.to_string()
            } else {
                node.to_owned()
            };
            read.comment_refs.insert(id, target);
        }
    };
    let place = if key.kind == ItemKind::Issue {
        CommentKind::IssueBody
    } else {
        CommentKind::PullRequestBody
    };
    insert(&read.node_id, place, None, None);
    for c in &read.comments {
        insert(&c.node_id, CommentKind::Conversation, Some(c.id), None);
    }
    for r in &read.reviews {
        insert(&r.node_id, CommentKind::Review, Some(r.id), None);
    }
    let threads: std::collections::HashMap<_, _> = read
        .review_threads
        .iter()
        .map(|t| (t.root_comment_id, t.node_id.as_str()))
        .collect();
    let roots = perch_core::discussion::review_comment_roots(&read.review_comments);
    for c in &read.review_comments {
        let root = roots[&c.id];
        let kind = if c.line.or(c.original_line).is_some() {
            CommentKind::Line
        } else {
            CommentKind::FileComment
        };
        insert(
            &c.node_id,
            kind,
            Some(c.id),
            Some(thread_handle(key, root, threads.get(&root).copied())),
        );
    }
}

fn posted_receipt(
    key: &SubjectKey,
    receipt: CommentReceipt,
    requested: &str,
    kind: CommentKind,
    thread: Option<DiscussionHandle>,
) -> Result<PostedComment, ForgeError> {
    let target = comment_target(key, kind, &receipt.node_id, Some(receipt.id), thread)
        .ok_or_else(|| ForgeError::Decode("created comment has no ID".into()))?;
    Ok(PostedComment {
        target,
        body: receipt.body.unwrap_or_else(|| requested.to_owned()),
        html_url: receipt.html_url,
        subject_updated_at: None,
        data: None,
    })
}

fn posted_inline(
    key: &SubjectKey,
    comment: ReviewComment,
    thread: DiscussionHandle,
    place: CommentKind,
) -> Result<PostedComment, ForgeError> {
    let target = comment_target(key, place, &comment.node_id, Some(comment.id), Some(thread))
        .ok_or_else(|| ForgeError::Decode("created review comment has no ID".into()))?;
    Ok(PostedComment {
        target,
        body: comment.body.clone(),
        html_url: (!comment.html_url.is_empty()).then(|| comment.html_url.clone()),
        subject_updated_at: None,
        data: Some(PostedCommentData::Inline(comment)),
    })
}

fn to_review_draft(draft: &InlineCommentDraft) -> Result<ReviewCommentDraft, ForgeError> {
    let line = draft.anchor.line.filter(|&line| line > 0).ok_or_else(|| {
        ForgeError::InvalidRequest("a GitHub batch review requires line-anchored comments".into())
    })?;
    if draft.anchor.start_line == Some(0)
        || draft.anchor.start_line.is_some_and(|s| {
            s > line && draft.anchor.start_side.unwrap_or(draft.anchor.side) == draft.anchor.side
        })
        || (draft.anchor.start_side.is_some() && draft.anchor.start_line.is_none())
    {
        return Err(ForgeError::InvalidRequest(
            "invalid inline comment range".into(),
        ));
    }
    Ok(ReviewCommentDraft {
        path: draft.anchor.path.clone(),
        line: u64::from(line),
        side: draft.anchor.side,
        start_line: draft.anchor.start_line.map(u64::from),
        start_side: draft
            .anchor
            .start_line
            .map(|_| draft.anchor.start_side.unwrap_or(draft.anchor.side)),
        body: draft.body.clone(),
    })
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

    fn additional_capabilities(&self) -> ForgeCapabilities {
        ForgeCapabilities::NOTIFICATION_UNREAD
            | ForgeCapabilities::BATCH_REVIEWS
            | ForgeCapabilities::THREAD_RESOLUTION
            | ForgeCapabilities::SUGGESTIONS
            | ForgeCapabilities::MERGE_ADMIN_BYPASS
            | ForgeCapabilities::DRAFT_TOGGLE
            | ForgeCapabilities::AUTO_MERGE
            | ForgeCapabilities::INLINE_MULTILINE_COMMENTS
            | ForgeCapabilities::REVIEW_APPROVE
            | ForgeCapabilities::REVIEW_REQUEST_CHANGES
            | ForgeCapabilities::REQUEST_REVIEWERS
            | ForgeCapabilities::ASSIGNEES
            | ForgeCapabilities::CHANGE_CLOSE
            | ForgeCapabilities::CHANGE_REOPEN
            | ForgeCapabilities::CROSS_REPO_CHANGE_REQUEST
            | ForgeCapabilities::MERGE
            | ForgeCapabilities::AUTHOR_CAN_UPDATE_CHANGE
            | ForgeCapabilities::ISSUE_CLOSE_REASONS
            | ForgeCapabilities::NOTIFICATION_UNSUBSCRIBE
            | ForgeCapabilities::BROWSE_INVOLVEMENT
            | ForgeCapabilities::BROWSE_TEXT
            | ForgeCapabilities::BROWSE_ALL_REPOS
    }

    fn parse_remote_url(&self, url: &str) -> Option<RepoKey> {
        let key = self.urls.as_ref()?.parse_remote_url(url, "")?;
        (key.path().split('/').count() == 2).then_some(key)
    }

    fn clone_url(&self, repo: &RepoKey, protocol: GitProtocol) -> String {
        self.urls
            .as_ref()
            .map(|urls| urls.clone_url(repo, protocol, ""))
            .unwrap_or_default()
    }

    fn web_url(&self, target: &WebUrlTarget) -> String {
        let Some(base) = self.urls.as_ref().map(|urls| urls.web_base()) else {
            return String::new();
        };
        match target {
            WebUrlTarget::Repo(r) => format!("{base}/{}", perch_forge::encode_url_path(r.path())),
            WebUrlTarget::Subject(s) => match s.kind {
                ItemKind::PullRequest => {
                    format!(
                        "{base}/{}/pull/{}",
                        perch_forge::encode_url_path(s.repo.path()),
                        s.number
                    )
                }
                ItemKind::Issue => {
                    format!(
                        "{base}/{}/issues/{}",
                        perch_forge::encode_url_path(s.repo.path()),
                        s.number
                    )
                }
            },
            WebUrlTarget::Commit { repo, sha } => {
                format!(
                    "{base}/{}/commit/{sha}",
                    perch_forge::encode_url_path(repo.path())
                )
            }
            WebUrlTarget::FileLines {
                repo,
                commit,
                path,
                start_line,
                line,
            } => {
                let path = perch_core::comments::encoded_file_path(path);
                let lines = if start_line == line {
                    format!("L{line}")
                } else {
                    format!("L{start_line}-L{line}")
                };
                format!(
                    "{base}/{}/blob/{commit}/{path}#{lines}",
                    perch_forge::encode_url_path(repo.path())
                )
            }
            WebUrlTarget::User(login) => format!("{base}/{login}"),
            WebUrlTarget::Pipeline { repo, id } => {
                format!(
                    "{base}/{}/actions/runs/{id}",
                    perch_forge::encode_url_path(repo.path())
                )
            }
        }
    }

    fn parse_web_url(&self, raw: &str) -> Option<ParsedForgeUrl> {
        let url = perch_forge::web::browser_url(raw)?;
        perch_forge::web::subject(self.urls.as_ref()?, self.kind(), &url)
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

    fn git_credential_username(&self) -> Option<std::borrow::Cow<'_, str>> {
        Some("x-access-token".into())
    }

    fn fork_root<'a>(&'a self, repo: &'a RepoKey) -> BoxFuture<'a, Result<RepoKey, ForgeError>> {
        Box::pin(async move {
            self.client
                .fork_root(repo)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
    fn repository_size_kb<'a>(
        &'a self,
        repo: &'a RepoKey,
    ) -> BoxFuture<'a, Result<u64, ForgeError>> {
        Box::pin(async move {
            self.client
                .repository_size_kb(repo)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn git_http_credentials(
        &self,
    ) -> BoxFuture<'_, Result<perch_forge::ResolvedCredentials, ForgeError>> {
        Box::pin(async { Ok(self.client.resolve_credentials().await?) })
    }

    fn credential_version(&self) -> Option<perch_http::CredentialVersion> {
        self.client.credential_version()
    }

    fn credential_source(&self) -> Option<String> {
        self.client.credential_source()
    }

    fn rate_limited_until(&self) -> Option<Timestamp> {
        self.client
            .rate_limited_until()
            .and_then(|sec| Timestamp::from_second(sec).ok())
    }

    fn viewer(&self) -> BoxFuture<'_, Result<ViewerIdentity, ForgeError>> {
        Box::pin(async move {
            let user = self.client.viewer().await.map_err(|e| self.map_err(e))?;
            Ok(ViewerIdentity {
                login: user.login,
                name: user.name,
                avatar_url: (!user.avatar_url.is_empty()).then_some(user.avatar_url),
            })
        })
    }

    fn link_preview<'a>(
        &'a self,
        target: &'a perch_forge::preview::Target,
    ) -> BoxFuture<'a, Result<Option<perch_forge::preview::Preview>, ForgeError>> {
        Box::pin(async move {
            self.client
                .link_preview(target)
                .await
                .map_err(|e| self.map_err(e))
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

    fn is_app_avatar_url(&self, url: &str) -> bool {
        crate::wire::model::is_app_avatar(url)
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
                .fetch_pull_request(&key.repo, key.number)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn forget_change_request(&self, key: &SubjectKey) {
        if self.check_kind(key, ItemKind::PullRequest).is_ok() {
            self.client.forget_pull_request(&key.repo, key.number);
        }
    }

    fn fetch_change_request_conditional<'a>(
        &'a self,
        key: &'a SubjectKey,
        validator: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<PullRequest>, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_pull_request_conditional(&key.repo, key.number, validator)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn subject_kind<'a>(
        &'a self,
        repo: &'a RepoKey,
        number: u64,
    ) -> BoxFuture<'a, Result<ItemKind, ForgeError>> {
        Box::pin(async move {
            self.client
                .subject_kind(repo, number)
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
                .fetch_pull_request_overview(&key.repo, key.number)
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
            if head_repo.host() != self.host || head_repo.path().split('/').count() != 2 {
                return Err(ForgeError::InvalidRequest(
                    "invalid GitHub head repository".into(),
                ));
            }
            let head_owner = head_repo.namespace().unwrap_or(head_repo.path());
            match self
                .client
                .find_pull_for_branch(repo, head_owner, branch, etag)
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
                Some(hr) => {
                    if hr.host() != self.host || hr.path().split('/').count() != 2 {
                        return Err(ForgeError::InvalidRequest(
                            "invalid GitHub head repository".into(),
                        ));
                    }
                    let owner = hr.namespace().unwrap_or(hr.path());
                    format!("{owner}:{}", req.head_branch)
                }
                None => req.head_branch,
            };
            self.client
                .create_pull_request(
                    &req.repo,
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

    fn update_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
        body: &'a str,
    ) -> BoxFuture<'a, Result<perch_forge::UpdatedDescription, ForgeError>> {
        Box::pin(async move {
            self.check_kind(key, ItemKind::PullRequest)?;
            self.client
                .update_subject_description(key, body)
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
            self.check_kind(key, ItemKind::PullRequest)?;
            if opts.head_sha.trim().is_empty() || opts.head_sha.trim() != opts.head_sha {
                return Err(ForgeError::InvalidRequest(
                    "expected merge head is empty or invalid".into(),
                ));
            }
            // GitHub's ref deletion API cannot restrict deletion to the head we merged.
            if opts.delete_source_branch {
                return Err(ForgeError::Unsupported("delete_source_branch"));
            }
            if opts.auto_merge {
                if opts.admin_bypass {
                    return Err(ForgeError::Unsupported("admin bypass with auto-merge"));
                }
                return self
                    .client
                    .enable_auto_merge(key, &opts)
                    .await
                    .map_err(|e| self.map_err(e));
            }
            let version = self.credential_version();
            // GitHub applies the actor's bypass grants to a direct merge. It has
            // no separate REST flag to disable bypass for an administrator.
            let overview = self.fetch_change_overview(key).await?;
            if overview.head_sha != opts.head_sha {
                return Err(ForgeError::Conflict("the pull request head moved".into()));
            }
            if opts.admin_bypass && !overview.viewer_can_merge_as_admin {
                return Err(ForgeError::Forbidden(
                    "no permission to bypass branch requirements".into(),
                ));
            }
            if !opts.admin_bypass && overview.merge_state == perch_core::MergeState::Blocked {
                return Err(ForgeError::Forbidden(
                    "branch requirements have not been met".into(),
                ));
            }
            if overview.mergeable != perch_core::MergeableState::Mergeable
                || matches!(
                    overview.merge_state,
                    perch_core::MergeState::Unknown
                        | perch_core::MergeState::Dirty
                        | perch_core::MergeState::Draft
                )
            {
                return Err(ForgeError::Conflict(
                    "GitHub has not confirmed that this pull request can merge".into(),
                ));
            }
            self.client
                .pin_writes(version)
                .map_err(|e| self.map_err(e))?
                .merge_pull_request(
                    &key.repo,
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
    ) -> BoxFuture<'a, Result<Option<PullRequest>, ForgeError>> {
        Box::pin(async move {
            self.check_kind(key, ItemKind::PullRequest)?;
            let answer = match action {
                ChangeStateAction::Close => {
                    self.client.close_pull_request(&key.repo, key.number).await
                }
                ChangeStateAction::Reopen => {
                    self.client.reopen_pull_request(&key.repo, key.number).await
                }
            }
            .map_err(|e| self.map_err(e))?;
            let state = match action {
                ChangeStateAction::Close => "closed",
                ChangeStateAction::Reopen => "open",
            };
            if answer.number != key.number || answer.repo != key.repo || answer.state != state {
                return Err(ForgeError::Decode(
                    "GitHub did not confirm the requested pull request state".into(),
                ));
            }
            Ok(Some(answer))
        })
    }

    fn set_change_draft<'a>(
        &'a self,
        key: &'a SubjectKey,
        draft: bool,
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            self.check_kind(key, ItemKind::PullRequest)?;
            let changed = self
                .client
                .set_pull_request_draft(&key.repo, key.number, draft)
                .await
                .map_err(|e| self.map_err(e))?;
            if changed != draft {
                return Err(ForgeError::Conflict(
                    "GitHub did not change draft state".into(),
                ));
            }
            Ok(())
        })
    }

    fn set_requested_reviewers<'a>(
        &'a self,
        key: &'a SubjectKey,
        reviewers: &'a [String],
    ) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            self.check_kind(key, ItemKind::PullRequest)?;
            let mut wanted = std::collections::BTreeMap::new();
            for user in reviewers {
                if user.is_empty() || user.trim() != user {
                    return Err(ForgeError::InvalidRequest("invalid reviewer login".into()));
                }
                wanted.insert(user.to_ascii_lowercase(), user.clone());
            }
            let version = self.credential_version();
            let pull = self.fetch_change_request(key).await?;
            let mut confirmed: std::collections::BTreeMap<_, _> = pull
                .requested_reviewers
                .into_iter()
                .map(|u| (u.login.to_ascii_lowercase(), u.login))
                .collect();
            let remove = confirmed
                .iter()
                .filter(|(k, _)| !wanted.contains_key(*k))
                .map(|(_, v)| v.clone())
                .collect::<Vec<_>>();
            let add = wanted
                .iter()
                .filter(|(k, _)| !confirmed.contains_key(*k))
                .map(|(_, v)| v.clone())
                .collect::<Vec<_>>();
            for (users, request) in [(remove, false), (add, true)] {
                if !users.is_empty() {
                    confirmed = self
                        .client
                        .pin_writes(version)
                        .map_err(|e| self.map_err(e))?
                        .set_requested_reviewers(&key.repo, key.number, &users, request)
                        .await
                        .map_err(|e| self.map_err(e))?
                        .requested_reviewers
                        .into_iter()
                        .map(|u| (u.login.to_ascii_lowercase(), u.login))
                        .collect();
                }
            }
            if confirmed.keys().ne(wanted.keys()) {
                return Err(ForgeError::Conflict(
                    "GitHub did not confirm all requested reviewers".into(),
                ));
            }
            Ok(())
        })
    }

    fn change_requested_reviewer<'a>(
        &'a self,
        key: &'a SubjectKey,
        login: &'a str,
        request: bool,
    ) -> BoxFuture<'a, Result<perch_core::RequestedReviewers, ForgeError>> {
        Box::pin(async move {
            self.check_kind(key, ItemKind::PullRequest)?;
            self.client
                .set_requested_reviewers(&key.repo, key.number, &[login.to_owned()], request)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
    fn requestable_reviewers<'a>(
        &'a self,
        key: &'a SubjectKey,
        limit: usize,
    ) -> BoxFuture<'a, Result<Option<Vec<MentionableUser>>, ForgeError>> {
        Box::pin(async move {
            self.check_kind(key, ItemKind::PullRequest)?;
            self.client
                .requestable_reviewers(&key.repo, key.number, limit)
                .await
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
        reviews: &'a [Review],
    ) -> BoxFuture<'a, Result<Vec<PullEvent>, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_timeline(&key.repo, key.number, reviews)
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
            self.check_subject(key)?;
            let comment = self
                .client
                .create_issue_comment_receipt(&key.repo, key.number, body)
                .await
                .map_err(|e| self.map_err(e))?;
            let comment = match comment {
                CreatedComment::Full(comment) => comment,
                CreatedComment::Receipt(receipt) => {
                    return posted_receipt(key, receipt, body, CommentKind::Conversation, None)
                }
            };
            let target = comment_target(
                key,
                CommentKind::Conversation,
                &comment.node_id,
                Some(comment.id),
                None,
            )
            .ok_or_else(|| ForgeError::Decode("created issue comment has no ID".into()))?;
            Ok(PostedComment {
                target,
                body: comment.body.clone(),
                html_url: (!comment.html_url.is_empty()).then(|| comment.html_url.clone()),
                subject_updated_at: None,
                data: Some(PostedCommentData::Conversation(comment)),
            })
        })
    }

    fn create_inline_comment<'a>(
        &'a self,
        key: &'a SubjectKey,
        draft: InlineCommentDraft,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            self.check_subject(key)?;
            if key.kind != ItemKind::PullRequest {
                return Err(ForgeError::InvalidRequest(
                    "inline comments require a pull request".into(),
                ));
            }
            let (kind, comment) = if draft.anchor.line.is_none() {
                if draft.anchor.start_line.is_some() || draft.anchor.start_side.is_some() {
                    return Err(ForgeError::InvalidRequest(
                        "file comment cannot have a line range".into(),
                    ));
                }
                (
                    CommentKind::FileComment,
                    self.client
                        .create_file_comment_receipt(
                            &key.repo,
                            key.number,
                            &draft.anchor.commit_sha,
                            &draft.anchor.path,
                            &draft.body,
                        )
                        .await,
                )
            } else {
                let gh_draft = to_review_draft(&draft)?;
                (
                    CommentKind::Line,
                    self.client
                        .create_review_comment_receipt(
                            &key.repo,
                            key.number,
                            &draft.anchor.commit_sha,
                            &gh_draft,
                        )
                        .await,
                )
            };
            let comment = comment.map_err(|e| self.map_err(e))?;
            match comment {
                CreatedComment::Full(comment) => {
                    let thread = thread_handle(key, comment.id, None);
                    posted_inline(key, comment, thread, kind)
                }
                CreatedComment::Receipt(receipt) => {
                    let thread = thread_handle(key, receipt.id, None);
                    posted_receipt(key, receipt, &draft.body, kind, Some(thread))
                }
            }
        })
    }

    fn reply_to_discussion<'a>(
        &'a self,
        discussion: &'a DiscussionHandle,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            let key = &discussion.subject;
            let (root, node) = self.thread_ids(discussion)?;
            let root = match (root, node.as_deref()) {
                (Some(root), _) => root,
                (None, Some(node)) => {
                    let version = self.credential_version();
                    let states = self
                        .client
                        .fetch_review_thread_states(&key.repo, key.number)
                        .await
                        .map_err(|e| self.map_err(e))?;
                    self.client
                        .check_read_credentials(version)
                        .map_err(|e| self.map_err(e))?;
                    states
                        .into_iter()
                        .find(|s| s.node_id == node && s.root_comment_id > 0)
                        .map(|s| s.root_comment_id)
                        .ok_or_else(|| ForgeError::NotFound("GitHub review thread".into()))?
                }
                (None, None) => {
                    return Err(ForgeError::InvalidRequest(
                        "missing GitHub thread identity".into(),
                    ))
                }
            };
            let comment = self
                .client
                .reply_to_review_comment_receipt(&key.repo, key.number, root, body)
                .await
                .map_err(|e| self.map_err(e))?;
            let thread = thread_handle(key, root, node.as_deref());
            let comment = match comment {
                CreatedComment::Full(comment) => comment,
                CreatedComment::Receipt(receipt) => {
                    return posted_receipt(key, receipt, body, CommentKind::Line, Some(thread))
                }
            };
            let kind = if comment.line.or(comment.original_line).is_some() {
                CommentKind::Line
            } else {
                CommentKind::FileComment
            };
            posted_inline(key, comment, thread, kind)
        })
    }

    fn update_comment<'a>(
        &'a self,
        target: &'a CommentRef,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>> {
        Box::pin(async move {
            if matches!(
                target.kind,
                CommentKind::IssueBody | CommentKind::PullRequestBody
            ) {
                return Err(ForgeError::Unsupported(
                    "use the subject description update",
                ));
            }
            let node_id = self.comment_node(target).await?;
            let edited = self
                .client
                .update_comment(&node_id, target.kind, body)
                .await
                .map_err(|e| self.map_err(e))?;
            Ok(PostedComment {
                target: target.clone(),
                data: None,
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
            let node_id = self.comment_node(target).await?;
            self.client
                .delete_comment(&node_id, target.kind)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn set_discussion_resolved<'a>(
        &'a self,
        discussion: &'a DiscussionHandle,
        resolved: bool,
    ) -> BoxFuture<'a, Result<bool, ForgeError>> {
        Box::pin(async move {
            let key = &discussion.subject;
            let (root, node) = self.thread_ids(discussion)?;
            let version = self.credential_version();
            let node = if let Some(node) = node {
                node.to_owned()
            } else {
                let root = root.ok_or_else(|| {
                    ForgeError::InvalidRequest("missing GitHub thread identity".into())
                })?;
                let states = self
                    .client
                    .fetch_review_thread_states(&key.repo, key.number)
                    .await
                    .map_err(|e| self.map_err(e))?;
                let state = states
                    .iter()
                    .find(|s| s.root_comment_id == root)
                    .ok_or_else(|| ForgeError::NotFound("GitHub review thread".into()))?;
                graphql_id(&state.node_id)?.to_owned()
            };
            self.client
                .check_read_credentials(version)
                .map_err(|e| self.map_err(e))?;
            self.client
                .set_review_thread_resolved(&node, resolved)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn submit_review<'a>(
        &'a self,
        key: &'a SubjectKey,
        review: ReviewSubmission,
    ) -> BoxFuture<'a, Result<SubmittedReview, ForgeError>> {
        Box::pin(async move {
            self.check_subject(key)?;
            if key.kind != ItemKind::PullRequest {
                return Err(ForgeError::InvalidRequest(
                    "reviews require a pull request".into(),
                ));
            }
            let event = match review.verdict {
                ReviewVerdict::Comment => PullReviewEvent::Comment,
                ReviewVerdict::Approve => PullReviewEvent::Approve,
                ReviewVerdict::RequestChanges => PullReviewEvent::RequestChanges,
            };
            let drafts: Vec<ReviewCommentDraft> = review
                .comments
                .iter()
                .map(to_review_draft)
                .collect::<Result<_, _>>()?;
            self.client
                .submit_pull_request_review(
                    &key.repo,
                    key.number,
                    &review.commit_sha,
                    review.body.as_deref().unwrap_or(""),
                    event,
                    &drafts,
                )
                .await
                .map(|review| {
                    let target = comment_target(
                        key,
                        CommentKind::Review,
                        &review.node_id,
                        Some(review.id),
                        None,
                    );
                    SubmittedReview {
                        target,
                        review: Some(review),
                        ..Default::default()
                    }
                })
                .map_err(|e| self.map_err(e))
        })
    }

    fn browse<'a>(
        &'a self,
        query: &'a BrowseQuery,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BrowsePage, ForgeError>> {
        Box::pin(async move {
            if query
                .repos
                .iter()
                .any(|repo| repo.host() != self.host() || repo.path().split('/').count() != 2)
            {
                return Err(ForgeError::InvalidRequest(
                    "repository outside this GitHub provider".into(),
                ));
            }
            let per_page = query.page_size()?;
            self.git_http_credentials().await?;
            let version = self.credential_version();
            let batches = browse::search_batches(query);
            let binding = (&self.id, &self.host, version);
            let found = perch_forge::merge_browse_pages(
                query,
                cursor,
                &binding,
                batches.len(),
                |index, native| {
                    let compiled = &batches[index];
                    async move {
                        let page = match native {
                            None => 1,
                            Some(raw) => raw
                                .parse::<u32>()
                                .ok()
                                .filter(|n| {
                                    *n > 0
                                        && n.to_string() == raw
                                        && u64::from(n - 1) * u64::from(per_page) < 1000
                                })
                                .ok_or_else(|| {
                                    ForgeError::InvalidRequest(
                                        "invalid GitHub browse cursor".into(),
                                    )
                                })?,
                        };
                        let (result, next_cursor) = self
                            .client
                            .search_page(compiled, page, per_page)
                            .await
                            .map_err(|e| self.map_err(e))?;
                        Ok(BrowsePage {
                            hits: result.hits,
                            next_cursor,
                        })
                    }
                },
            )
            .await?;
            if self.credential_version() != version {
                return Err(ForgeError::Conflict(
                    "GitHub account changed during search".into(),
                ));
            }
            Ok(found)
        })
    }

    fn assignable_users<'a>(
        &'a self,
        key: &'a SubjectKey,
        limit: usize,
    ) -> BoxFuture<'a, Result<Option<Vec<MentionableUser>>, ForgeError>> {
        Box::pin(async move {
            self.client
                .assignable_users(&key.repo, key.number, limit)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn change_assignee<'a>(
        &'a self,
        key: &'a SubjectKey,
        login: &'a str,
        assign: bool,
    ) -> BoxFuture<'a, Result<perch_core::Assigned, ForgeError>> {
        Box::pin(async move {
            self.client
                .set_assignees(&key.repo, key.number, &[login.to_owned()], assign)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn issue_references<'a>(
        &'a self,
        repo: &'a RepoKey,
        text: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<perch_core::IssueReference>, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_issue_references(repo, text, limit)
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
                .fetch_mentionable_users(repo, prefix, 25)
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
    fn supports_participants(&self) -> bool {
        true
    }
    fn participants<'a>(
        &'a self,
        subjects: &'a [(RepoKey, u64)],
    ) -> BoxFuture<'a, Result<perch_forge::SubjectParticipants, ForgeError>> {
        Box::pin(async move {
            if subjects
                .iter()
                .any(|(r, n)| r.host() != self.host || *n == 0)
            {
                return Err(ForgeError::InvalidRequest(
                    "invalid repository for participant lookup".into(),
                ));
            }
            self.client
                .look_at_participants(subjects)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
    fn releases(&self) -> Option<&dyn perch_forge::ReleaseForge> {
        Some(self)
    }
    fn stars(&self) -> Option<&dyn StarForge> {
        Some(self)
    }
}

impl crate::GitHubForge {
    async fn notification_runs(
        &self,
        rows: &[perch_core::Thread],
    ) -> Result<Vec<perch_forge::NotificationRun>, perch_forge::ForgeError> {
        use perch_core::RepoKey;
        use perch_forge::Forge;
        // One listing per branch and days, shared by the notifications that
        // fall in it, and one of the newest runs per repository; one that
        // failed is not asked for again this look.
        let mut listings: std::collections::HashMap<
            (RepoKey, String, String),
            Vec<crate::wire::workflow_runs::WorkflowRunPayload>,
        > = std::collections::HashMap::new();
        let mut failed: std::collections::HashSet<(RepoKey, String, String)> =
            std::collections::HashSet::new();
        let mut recent: std::collections::HashMap<
            RepoKey,
            Vec<crate::wire::workflow_runs::WorkflowRunPayload>,
        > = std::collections::HashMap::new();
        let mut found = Vec::new();
        for thread in rows {
            if thread.repository.key.host() != self.host() {
                return Err(perch_forge::ForgeError::InvalidRequest(
                    "notification belongs to another provider".into(),
                ));
            }
            let Some(query) = crate::wire::workflow_runs::WorkflowRunQuery::from_thread(thread)
            else {
                continue;
            };
            let created = query.created();
            let key = (query.repo.clone(), query.branch.clone(), created.clone());
            if failed.contains(&key) {
                continue;
            }
            if !listings.contains_key(&key) {
                match self
                    .client()
                    .list_workflow_runs_for_branch(&query.repo, &query.branch, &created)
                    .await
                {
                    Ok(runs) => {
                        listings.insert(key.clone(), runs);
                    }
                    Err(e) => {
                        tracing::info!(
                            error = %e,
                            repo = %query.repo,
                            branch = %query.branch,
                            "could not list the branch's workflow runs"
                        );
                        failed.insert(key);
                        continue;
                    }
                }
            }
            if !recent.contains_key(&query.repo) {
                // Without it the branch's listing is all there is to go on.
                let runs = self
                    .client()
                    .list_recent_workflow_runs(&query.repo)
                    .await
                    .unwrap_or_else(|e| {
                        tracing::info!(
                            error = %e,
                            repo = %query.repo,
                            "could not list the repository's newest workflow runs"
                        );
                        Vec::new()
                    });
                recent.insert(query.repo.clone(), runs);
            }
            let runs = listings[&key].iter().chain(recent[&query.repo].iter());
            let snapshot = query.pick(runs).map(|run| perch_core::RunSnapshot {
                html_url: run.html_url.clone(),
                at: thread.updated_at,
            });
            found.push((thread.id.clone(), thread.updated_at, snapshot));
        }
        Ok(found)
    }
}

impl NotificationForge for GitHubForge {
    fn poll_notifications<'a>(
        &'a self,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<NotificationPoll, ForgeError>> {
        Box::pin(async move {
            let list = self
                .client
                .list_threads_if_changed(cursor)
                .await
                .map_err(|e| self.map_err(e))?;
            Ok(NotificationPoll {
                legacy_ids: Default::default(),
                poll_interval_secs: Some(list.poll_interval.as_secs()),
                threads: if list.unchanged {
                    Conditional::Unchanged
                } else {
                    Conditional::Changed {
                        value: list.threads,
                        validator: list.etag,
                    }
                },
            })
        })
    }

    fn wants_run(&self, t: &perch_core::Thread) -> bool {
        crate::wire::workflow_runs::wants_run(t)
    }
    fn run_snapshots<'a>(
        &'a self,
        rows: &'a [perch_core::Thread],
    ) -> BoxFuture<'a, Result<Vec<perch_forge::NotificationRun>, ForgeError>> {
        Box::pin(self.notification_runs(rows))
    }
    fn subject_snapshots<'a>(
        &'a self,
        rows: &'a [perch_core::Thread],
    ) -> BoxFuture<'a, Result<Vec<(String, perch_core::SubjectSnapshot)>, ForgeError>> {
        Box::pin(async move {
            self.client
                .look_at_subjects(rows)
                .await
                .map_err(|e| self.map_err(e))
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
            let native_id = self.strip_prefix(thread_id);
            self.client
                .ignore_thread(native_id)
                .await
                .map_err(|e| self.map_err(e))?;
            self.client
                .mark_thread_done(native_id)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
}

impl IssueForge for GitHubForge {
    fn search_open_titles<'a>(
        &'a self,
        repo: &'a RepoKey,
        words: &'a [String],
        limit: u32,
    ) -> BoxFuture<'a, Result<Vec<perch_core::SearchHit>, ForgeError>> {
        Box::pin(async move {
            if repo.host() != self.host
                || words.is_empty()
                || words.iter().any(|w| {
                    w.is_empty()
                        || !w
                            .chars()
                            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '\''))
                })
                || !(1..=100).contains(&limit)
            {
                return Err(ForgeError::InvalidRequest(
                    "invalid issue title query".into(),
                ));
            }
            let query = format!(
                "repo:{} is:issue is:open in:title {}",
                repo.path(),
                words.join(" ")
            );
            let hits = self
                .client
                .search_issues(&query, 1, limit)
                .await
                .map_err(|e| self.map_err(e))?
                .hits;
            Ok(hits
                .into_iter()
                .filter(|h| &h.repo == repo && h.kind == ItemKind::Issue && h.is_open())
                .collect())
        })
    }
    fn issue_engagement<'a>(
        &'a self,
        repo: &'a RepoKey,
        numbers: &'a [u64],
    ) -> BoxFuture<'a, Result<Vec<perch_core::IssueViewerState>, ForgeError>> {
        Box::pin(async move {
            if repo.host() != self.host {
                return Err(ForgeError::InvalidRequest(
                    "repository belongs to another provider".into(),
                ));
            }
            self.client
                .issue_viewer_states(repo, numbers)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
    fn subscribe<'a>(
        &'a self,
        subject: &'a SubjectKey,
        handle: &'a RemoteHandle,
    ) -> BoxFuture<'a, Result<bool, ForgeError>> {
        Box::pin(async move {
            self.check_subject(subject)?;
            let node = if let Some(v0) = perch_core::decode_legacy_v0(handle) {
                let raw = v0.node_id.filter(|n| !n.is_empty()).ok_or_else(|| {
                    ForgeError::InvalidRequest("missing GitHub issue node ID".into())
                })?;
                graphql_id(&raw)?.to_owned()
            } else {
                graphql_id(handle.as_str())?.to_owned()
            };
            self.client
                .set_subscription(&node, "SUBSCRIBED")
                .await
                .map(|v| v == "SUBSCRIBED")
                .map_err(|e| self.map_err(e))
        })
    }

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
                .fetch_issue(&key.repo, key.number)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn create_issue(&self, req: CreateIssueRequest) -> BoxFuture<'_, Result<Issue, ForgeError>> {
        Box::pin(async move {
            if req.labels.is_empty() {
                self.client
                    .create_issue(&req.repo, &req.title, &req.body)
                    .await
                    .map_err(|e| self.map_err(e))
            } else {
                let labels: Vec<&str> = req.labels.iter().map(String::as_str).collect();
                self.client
                    .create_issue_labeled(&req.repo, &req.title, &req.body, &labels)
                    .await
                    .map_err(|e| self.map_err(e))
            }
        })
    }

    fn update_issue<'a>(
        &'a self,
        key: &'a SubjectKey,
        body: &'a str,
    ) -> BoxFuture<'a, Result<perch_forge::UpdatedDescription, ForgeError>> {
        Box::pin(async move {
            self.check_kind(key, ItemKind::Issue)?;
            self.client
                .update_subject_description(key, body)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn close_issue<'a>(
        &'a self,
        key: &'a SubjectKey,
        reason: Option<IssueCloseReason>,
    ) -> BoxFuture<'a, Result<Issue, ForgeError>> {
        Box::pin(async move {
            self.check_kind(key, ItemKind::Issue)?;
            self.client
                .close_issue(
                    &key.repo,
                    key.number,
                    reason.unwrap_or(IssueCloseReason::Completed),
                )
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn reopen_issue<'a>(&'a self, key: &'a SubjectKey) -> BoxFuture<'a, Result<Issue, ForgeError>> {
        Box::pin(async move {
            self.check_kind(key, ItemKind::Issue)?;
            self.client
                .reopen_issue(&key.repo, key.number)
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
                .viewer_can_close_issue(&key.repo, key.number)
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
                .fetch_commit_checks(&key.repo, head_sha)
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
                    .probe_checks(&key.repo, head_sha, previous.as_ref().unwrap_or(&empty))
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
            let node_id = self.comment_node(target).await?;
            self.client
                .set_reaction(&node_id, kind, add)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
}

impl HistoryForge for GitHubForge {
    fn history_repository<'a>(
        &'a self,
        repo: &'a RepoKey,
    ) -> BoxFuture<'a, Result<RepoKey, ForgeError>> {
        Box::pin(async move {
            self.client
                .history_repo_name(repo)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
    fn history_page<'a>(
        &'a self,
        repo: &'a RepoKey,
        stream: HistoryStream,
        since: Option<Timestamp>,
        next_path: Option<&'a str>,
    ) -> BoxFuture<'a, Result<HistoryPage, ForgeError>> {
        Box::pin(async move {
            self.client
                .history_page(repo, stream, since, next_path)
                .await
                .map_err(|e| self.map_err(e))
        })
    }

    fn fetch_history_subject<'a>(
        &'a self,
        repo: &'a RepoKey,
        canonical: &'a RepoKey,
        subject: HistorySubject,
    ) -> BoxFuture<'a, Result<Option<(ItemSubject, Discussion)>, ForgeError>> {
        Box::pin(async move {
            self.client
                .fetch_history_subject(repo, canonical, subject)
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
            match self.client.file_text(repo, git_ref, path).await {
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
                    repo,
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
                .fetch_star(repo)
                .await
                .map_err(|e| self.map_err(e))?;
            Ok(starred)
        })
    }

    fn add_star<'a>(&'a self, repo: &'a RepoKey) -> BoxFuture<'a, Result<(), ForgeError>> {
        Box::pin(async move {
            let (node_id, starred) = self
                .client
                .fetch_star(repo)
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

impl perch_forge::ReleaseForge for GitHubForge {
    fn latest<'a>(
        &'a self,
        repo: &'a RepoKey,
    ) -> BoxFuture<'a, Result<Option<perch_core::Release>, ForgeError>> {
        Box::pin(async move {
            if repo.host() != self.host {
                return Err(ForgeError::InvalidRequest(
                    "repository belongs to another provider".into(),
                ));
            }
            self.client
                .latest_release(repo)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
    fn download<'a>(
        &'a self,
        repo: &'a RepoKey,
        asset: &'a perch_core::ReleaseAsset,
    ) -> BoxFuture<'a, Result<Vec<u8>, ForgeError>> {
        Box::pin(async move {
            if repo.host() != self.host {
                return Err(ForgeError::InvalidRequest(
                    "repository belongs to another provider".into(),
                ));
            }
            self.client
                .download_release_asset(asset)
                .await
                .map_err(|e| self.map_err(e))
        })
    }
}
