//! Core `Forge` trait and optional capability sub-traits.
//!
//! A forge says it cannot do something in one way. An operation a forge may
//! lack lives on an optional sub-trait, reached through an accessor that
//! returns `None` when the forge lacks it. The accessor sits on `Forge`, or on
//! the sub-trait the operation extends, as `IssueForge::engagement` does.
//! Variation inside an operation the forge has, such as a review verdict, a
//! merge mode or a browse filter, is reported by a typed features struct
//! (`Forge::core_features`, or the `features` of the sub-trait involved), and
//! the operation fails with `ForgeError::Unsupported` where that struct
//! reports false. `perch_forge::capabilities` derives the wire bitflags from
//! both, so an adapter cannot declare a capability bit of its own.
//!
//! Two refusals do not come from a features flag. `browse` is a core
//! operation, so an issue browse on a forge whose `issues()` is `None` fails
//! with `Unsupported` there (see `perch_forge::validate_browse`). And a forge
//! that learns a feature from its server may report it before its probe
//! lands, so that server can still refuse it with `Unsupported` (see
//! `ReviewFeatures::request_changes`).

use std::borrow::Cow;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;

use futures_util::{stream, StreamExt};

use jiff::Timestamp;
use perch_core::{
    ChangeRefSpec, CheckKind, CheckRunState, Checks, CommentRef, CommitMessage, DiffRefs,
    Discussion, ForgeId, ForgeKind, GitProtocol, HistoryPage, HistoryStream, HistorySubject, Issue,
    IssueCloseReason, IssueComment, IssueRights, ItemKind, ItemSubject, MentionableUser,
    MergeMethod, MergeResult, Profile, PullEvent, PullRequest, PullRequestOverview, ReactionKind,
    Reactions, RemoteHandle, RemoteId, RepoKey, Review, ReviewComment, Side, SubjectKey,
    SubjectState, Thread, ThreadRef,
};
use serde::{Deserialize, Serialize};

use crate::capabilities::{
    ChangeStateFeatures, CoreFeatures, IssueFeatures, MergeFeatures, NotificationFeatures,
};
use crate::error::ForgeError;
use crate::query::{BrowsePage, BrowseQuery, Conditional};

/// Boxed `Send` future for object-safe async trait methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Recent actors keyed by repository, subject kind, and number.
pub type SubjectParticipants = Vec<((RepoKey, ItemKind, u64), Vec<perch_core::Participant>)>;
/// The notification revision considered and the associated run, if found.
pub type NotificationRun = (String, Timestamp, Option<perch_core::RunSnapshot>);

/// Target for generating a browser URL on a forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebUrlTarget {
    Repo(RepoKey),
    Subject(SubjectKey),
    Commit {
        repo: RepoKey,
        sha: String,
    },
    PullCommit {
        subject: SubjectKey,
        sha: String,
    },
    SubjectChecks(SubjectKey),
    SubjectConflicts(SubjectKey),
    FileLines {
        repo: RepoKey,
        commit: String,
        path: String,
        start_line: u32,
        line: u32,
    },
    User(String),
    Pipeline {
        repo: RepoKey,
        id: String,
    },
    Discussion {
        repo: RepoKey,
        number: u64,
    },
    Releases(RepoKey),
    Actions(RepoKey),
    SecurityAlerts(RepoKey),
}

/// What `Forge::parse_web_url` recognized from a pasted link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedForgeUrl {
    pub subject: SubjectKey,
    /// The comment the link's fragment names, as the adapter names it.
    pub comment_id: Option<RemoteId>,
}

/// Anchor for posting a new inline diff comment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffAnchor {
    pub path: String,
    pub old_path: Option<String>,
    pub side: Side,
    pub start_line: Option<u32>,
    pub line: Option<u32>,
    #[serde(default)]
    pub start_side: Option<Side>,
    /// The other side of an unchanged context line.
    #[serde(default)]
    pub opposite_line: Option<u32>,
    #[serde(default)]
    pub start_opposite_line: Option<u32>,
    pub commit_sha: String,
    /// Full diff refs (`base_sha`, `start_sha`, `head_sha`) when available
    /// (required by GitLab's Discussions API).
    pub diff_refs: Option<DiffRefs>,
}

/// Draft inline comment to post directly or as part of a review batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineCommentDraft {
    pub anchor: DiffAnchor,
    pub body: String,
}

/// Verdict attached to a submitted review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Comment,
    Approve,
    RequestChanges,
}

/// A review submission combining an optional verdict, summary body, and
/// batched inline comments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSubmission {
    pub verdict: ReviewVerdict,
    pub body: Option<String>,
    pub commit_sha: String,
    pub comments: Vec<InlineCommentDraft>,
}

/// Parameters for opening a new pull/merge request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateChangeRequest {
    pub repo: RepoKey,
    pub head_repo: Option<RepoKey>,
    pub head_branch: String,
    pub base_branch: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
}

/// Parameters for merging a pull/merge request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeOptions {
    pub head_sha: String,
    pub method: MergeMethod,
    pub commit_message: Option<CommitMessage>,
    pub auto_merge: bool,
    pub delete_source_branch: bool,
    /// Explicit consent to use the viewer's authority to bypass branch rules.
    #[serde(default)]
    pub admin_bypass: bool,
}

/// The description and subject timestamp accepted by a forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatedDescription {
    pub body: String,
    pub updated_at: Option<Timestamp>,
}

/// State transition for a pull/merge request or issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeStateAction {
    Close,
    Reopen,
}

/// Normalized viewer identity returned by `Forge::viewer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitbucket_account: Option<perch_core::BitbucketAccount>,
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

/// Parameters for creating a new issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateIssueRequest {
    pub repo: RepoKey,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
}

/// A confirmed write and its complete row when the operation returns one.
#[derive(Debug, Clone, PartialEq)]
pub struct PostedComment {
    pub target: CommentRef,
    pub body: String,
    pub html_url: Option<String>,
    pub subject_updated_at: Option<Timestamp>,
    pub data: Option<PostedCommentData>,
}

#[derive(Debug, Clone, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "one receipt per write, read once and dropped; a box buys nothing"
)]
pub enum PostedCommentData {
    Conversation(IssueComment),
    Inline(ReviewComment),
}

/// Confirmed parts of a review. Some forges return a review ID but list its
/// inline comments only on the next discussion read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SubmittedReview {
    pub target: Option<CommentRef>,
    pub review: Option<Review>,
    /// A standalone summary posted as a conversation comment.
    pub summary: Option<PostedComment>,
    /// Inline draft receipts aligned by index with `ReviewSubmission::comments`.
    /// Empty when a forge returns a native `review` ID and reconciles inline
    /// comments on the follow-up discussion read; `None` entries mark drafts
    /// that a batched publish did not persist.
    pub comments: Vec<Option<PostedComment>>,
    /// A later step failed after the server had already accepted a write.
    pub warning: Option<String>,
}

/// Result of polling notifications / To-Dos from a forge.
#[derive(Debug, Clone)]
pub struct NotificationPoll {
    pub threads: Conditional<Vec<Thread>>,
    /// Previous native IDs that now belong to a returned thread, within this account.
    pub legacy_ids: std::collections::BTreeMap<String, String>,
    pub poll_interval_secs: Option<u64>,
}

/// A subject state and, when the provider needed a full read, that same snapshot.
#[derive(Debug, Clone)]
pub struct SubjectRead {
    pub state: SubjectState,
    pub subject: Option<ItemSubject>,
}

/// Evidence from polling one exact commit.
#[derive(Debug, Clone)]
pub enum CheckProbe {
    Complete(Checks),
    /// All observed check names, kinds and states, when a lightweight endpoint reports them.
    States(HashSet<(CheckKind, String, CheckRunState)>),
    /// A validator changed and the lightweight response cannot describe the whole rollup.
    Incomplete,
}

impl CheckProbe {
    pub fn from_checks(
        checks: Checks,
        validator: Option<&str>,
    ) -> Result<Conditional<Self>, ForgeError> {
        Ok(match Conditional::from_snapshot(checks, validator)? {
            Conditional::Unchanged => Conditional::Unchanged,
            Conditional::Changed { value, validator } => Conditional::Changed {
                value: CheckProbe::Complete(value),
                validator,
            },
        })
    }

    pub fn agrees_with(&self, checks: &Checks) -> bool {
        match self {
            Self::Complete(seen) => seen == checks,
            Self::States(seen) => {
                *seen
                    == checks
                        .runs
                        .iter()
                        .map(|c| (c.kind, c.name.clone(), c.state))
                        .collect()
            }
            Self::Incomplete => false,
        }
    }
}

/// Core trait implemented by every source forge (GitHub, GitLab, Bitbucket).
/// Its required methods are what every forge does; what one may lack is on
/// the optional sub-traits at the end, and what varies inside an operation is
/// in `core_features` or the features of the sub-trait involved (such as
/// `ChangeStateFeatures::draft` for `create_change_request`).
pub trait Forge: Send + Sync {
    fn id(&self) -> &ForgeId;
    fn kind(&self) -> ForgeKind;
    fn host(&self) -> &str;

    /// What the core operations support. Computed on each call, so a server
    /// probe that lands later (see `probe_capabilities`) is reflected here.
    fn core_features(&self) -> CoreFeatures;

    // --- Identity, URLs, and Git integration ---

    fn parse_remote_url(&self, url: &str) -> Option<RepoKey>;
    fn clone_url(&self, repo: &RepoKey, protocol: GitProtocol) -> String;
    fn web_url(&self, target: &WebUrlTarget) -> String;
    fn parse_web_url(&self, url: &str) -> Option<ParsedForgeUrl>;
    /// Prefix of legacy per-account history filenames on disk, if any
    /// (e.g. `"github.history"` for the legacy implicit `github.com` account).
    fn legacy_history_prefix(&self) -> Option<&'static str> {
        None
    }
    fn change_ref_spec(
        &self,
        number: u64,
        head_sha: &str,
    ) -> Result<ChangeRefSpec, perch_core::ChangeRefError>;
    /// On a SHA-only forge the base remote may not have objects from a fork.
    fn change_ref_for_pull(
        &self,
        repo: &RepoKey,
        pull: &PullRequest,
    ) -> Result<ChangeRefSpec, perch_core::ChangeRefError> {
        let spec = self.change_ref_spec(pull.number, &pull.head_sha)?;
        if spec.primary_ref().is_some() || pull.head_ref.is_empty() {
            return Ok(spec);
        }
        let Some(source) = pull.head_repo.as_ref() else {
            return Ok(spec);
        };
        if source.host() != repo.host() {
            return Err(perch_core::ChangeRefError::ForeignSource(source.clone()));
        }
        spec.with_source(source.clone(), &pull.head_ref)
    }
    fn template_paths(&self, kind: ItemKind) -> &'static [&'static str];
    fn git_credential_username(&self) -> Option<Cow<'_, str>>;

    // --- Auth & Viewer ---

    /// Credentials for the repository-scoped Git HTTPS transport.
    fn git_http_credentials(
        &self,
    ) -> BoxFuture<'_, Result<perch_http::ResolvedCredentials, ForgeError>> {
        Box::pin(async { Ok(Default::default()) })
    }

    /// A revision is meaningful only for this forge client.
    fn credential_version(&self) -> Option<perch_http::CredentialVersion> {
        None
    }

    /// Human-readable description of where the active credential was resolved from.
    fn credential_source(&self) -> Option<String> {
        None
    }

    /// Timestamp when an active API rate limit lifts, if currently in force.
    fn rate_limited_until(&self) -> Option<Timestamp> {
        None
    }
    fn viewer(&self) -> BoxFuture<'_, Result<ViewerIdentity, ForgeError>>;
    /// Refresh any features the forge learns from its server, such as
    /// GitLab's request-changes support, after viewer credentials succeed.
    fn probe_capabilities(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
    /// A preview of the subject a pasted link names, or `None` when this
    /// forge has nothing to show for that kind of link or the subject is gone.
    fn link_preview<'a>(
        &'a self,
        target: &'a crate::preview::Target,
    ) -> BoxFuture<'a, Result<Option<crate::preview::Preview>, ForgeError>>;

    fn profile<'a>(&'a self, login: &'a str) -> BoxFuture<'a, Result<Option<Profile>, ForgeError>>;
    fn fetch_media<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, ForgeError>>;
    /// Treat a media response as private unless the transport guarantees it
    /// will never send this account's credentials to the requested origin.
    fn authenticates_media(&self, _url: &str) -> bool {
        true
    }
    fn fetch_avatar<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, ForgeError>> {
        self.fetch_media(url)
    }
    /// Whether `url` identifies a bot or app avatar that should be drawn with
    /// rounded-square geometry instead of a circle.
    fn is_app_avatar_url(&self, _url: &str) -> bool {
        false
    }

    // --- Change Requests (PR / MR) ---

    fn fetch_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<PullRequest, ForgeError>>;

    /// Invalidate the read cached before a successful push, including in-flight reads.
    fn forget_change_request(&self, _key: &SubjectKey) {}

    /// The validator belongs to the same provider connection and subject.
    fn fetch_change_request_conditional<'a>(
        &'a self,
        key: &'a SubjectKey,
        validator: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<PullRequest>, ForgeError>> {
        Box::pin(async move {
            Conditional::from_snapshot(self.fetch_change_request(key).await?, validator)
        })
    }

    /// Resolve an unqualified # reference in the repository's native issue namespace.
    fn subject_kind<'a>(
        &'a self,
        repo: &'a RepoKey,
        number: u64,
    ) -> BoxFuture<'a, Result<ItemKind, ForgeError>> {
        Box::pin(async move {
            if let Some(issues) = self.issues() {
                let key = SubjectKey::new(repo.clone(), ItemKind::Issue, number);
                issues.fetch_issue(&key).await?;
                Ok(ItemKind::Issue)
            } else {
                let key = SubjectKey::new(repo.clone(), ItemKind::PullRequest, number);
                self.fetch_change_request(&key).await?;
                Ok(ItemKind::PullRequest)
            }
        })
    }

    fn fetch_subject_states<'a>(
        &'a self,
        keys: &'a [SubjectKey],
    ) -> BoxFuture<'a, Result<Vec<(SubjectKey, SubjectRead)>, ForgeError>> {
        Box::pin(async move {
            let mut seen = HashSet::new();
            let mut unique = Vec::new();
            for key in keys {
                if key.repo.host() != self.host() {
                    return Err(ForgeError::InvalidRequest(format!(
                        "repository {} belongs to another host",
                        key.repo
                    )));
                }
                if seen.insert(key) {
                    unique.push(key.clone());
                }
            }
            let mut reads = stream::iter(unique)
                .map(|key| async move {
                    let result = match key.kind {
                        ItemKind::PullRequest => self
                            .fetch_change_request(&key)
                            .await
                            .map(ItemSubject::PullRequest),
                        ItemKind::Issue => match self.issues() {
                            Some(issues) => issues.fetch_issue(&key).await.map(ItemSubject::Issue),
                            None => return Ok(None),
                        },
                    };
                    let subject = match result {
                        Ok(subject)
                            if subject.repo() == &key.repo && subject.number() == key.number =>
                        {
                            subject
                        }
                        Ok(_) => {
                            tracing::warn!(subject = ?key, "forge returned a different subject");
                            return Ok(None);
                        }
                        Err(
                            error @ (ForgeError::Forbidden(_)
                            | ForgeError::NotFound(_)
                            | ForgeError::Decode(_)),
                        ) => {
                            tracing::warn!(subject = ?key, %error, "could not read this subject");
                            return Ok(None);
                        }
                        Err(error) => return Err(error),
                    };
                    Ok(Some((
                        key,
                        SubjectRead {
                            state: subject.subject_state(),
                            subject: Some(subject),
                        },
                    )))
                })
                .buffered(4);
            let mut states = Vec::new();
            while let Some(read) = reads.next().await {
                if let Some(read) = read? {
                    states.push(read);
                }
            }
            Ok(states)
        })
    }

    fn fetch_change_overview<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<PullRequestOverview, ForgeError>>;

    fn find_change_for_branch<'a>(
        &'a self,
        repo: &'a RepoKey,
        head_repo: &'a RepoKey,
        branch: &'a str,
        etag: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<Option<PullRequest>>, ForgeError>>;

    /// Open a change request. A `head_repo` other than `repo` fails with
    /// `Unsupported` when `CoreFeatures::cross_repo_change_request` is false,
    /// and `draft: true` does when the forge has no `change_state()` or its
    /// `ChangeStateFeatures::draft` is false.
    fn create_change_request(
        &self,
        req: CreateChangeRequest,
    ) -> BoxFuture<'_, Result<PullRequest, ForgeError>>;

    /// Replace the change request's description. Fails with `Unsupported`
    /// when `CoreFeatures::edit_description` is false.
    fn update_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
        body: &'a str,
    ) -> BoxFuture<'a, Result<UpdatedDescription, ForgeError>>;

    // --- Discussions & Comments ---

    fn fetch_discussion<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<Discussion, ForgeError>>;

    fn fetch_discussion_conditional<'a>(
        &'a self,
        key: &'a SubjectKey,
        validator: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<Discussion>, ForgeError>> {
        Box::pin(
            async move { Conditional::from_snapshot(self.fetch_discussion(key).await?, validator) },
        )
    }

    fn fetch_timeline<'a>(
        &'a self,
        key: &'a SubjectKey,
        reviews: &'a [Review],
    ) -> BoxFuture<'a, Result<Vec<PullEvent>, ForgeError>>;

    fn create_conversation_comment<'a>(
        &'a self,
        key: &'a SubjectKey,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>>;

    /// Post an inline diff comment. One anchored to a range of lines fails
    /// with `Unsupported` when `CoreFeatures::inline_multiline_comments` is
    /// false.
    fn create_inline_comment<'a>(
        &'a self,
        key: &'a SubjectKey,
        draft: InlineCommentDraft,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>>;

    /// Reply to a thread. `thread.id` is the thread's `RemoteId` and
    /// `thread.handle` is the handle a reply goes by, the thread's
    /// `RemoteThread::reply_handle` as this adapter last gave it (or the
    /// thread a receipt named). It may differ from the handle
    /// `ThreadResolutionForge::set_discussion_resolved` is given for the
    /// same thread.
    fn reply_to_discussion<'a>(
        &'a self,
        thread: &'a ThreadRef,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>>;

    /// Edit a comment. Fails with `Unsupported` when
    /// `CoreFeatures::edit_comments` is false. A description is edited
    /// through `update_change_request` or `IssueForge::update_issue`, so
    /// naming one here is a caller bug, refused as `InvalidRequest` whatever
    /// the features, as is a comment on a subject the forge never has.
    fn update_comment<'a>(
        &'a self,
        target: &'a CommentRef,
        body: &'a str,
    ) -> BoxFuture<'a, Result<PostedComment, ForgeError>>;

    /// Delete a comment. Fails with `Unsupported` when
    /// `CoreFeatures::delete_comments` is false. A description or a review
    /// is never deleted, so naming one is `InvalidRequest` whatever the
    /// features, as is a comment on a subject the forge never has.
    fn delete_comment<'a>(
        &'a self,
        target: &'a CommentRef,
    ) -> BoxFuture<'a, Result<(), ForgeError>>;

    /// Submit a review. Every forge takes a comment-only review; a verdict
    /// whose `ReviewFeatures` flag is false fails with `Unsupported`, as does
    /// an inline draft over a range of lines without
    /// `CoreFeatures::inline_multiline_comments`.
    fn submit_review<'a>(
        &'a self,
        key: &'a SubjectKey,
        review: ReviewSubmission,
    ) -> BoxFuture<'a, Result<SubmittedReview, ForgeError>>;

    // --- Browse & Mentions ---

    /// Search change requests and issues. A query that
    /// `perch_forge::validate_browse` refuses for this forge fails here
    /// with `Unsupported` too.
    fn browse<'a>(
        &'a self,
        query: &'a BrowseQuery,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BrowsePage, ForgeError>>;

    /// Refresh a background Browse view. Adapters may reuse a recent page
    /// for an expensive query. Explicit navigation and refresh use `browse`.
    fn browse_for_poll<'a>(
        &'a self,
        query: &'a BrowseQuery,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<BrowsePage, ForgeError>> {
        self.browse(query, cursor)
    }

    fn mentionable_users<'a>(
        &'a self,
        repo: &'a RepoKey,
        prefix: &'a str,
    ) -> BoxFuture<'a, Result<Vec<MentionableUser>, ForgeError>>;

    /// Up to `limit` subjects in `repo`'s native `#` namespace matching
    /// `text`, found through `browse`. Fails with `Unsupported` when
    /// `CoreFeatures::browse_text` is false.
    fn issue_references<'a>(
        &'a self,
        repo: &'a RepoKey,
        text: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<perch_core::IssueReference>, ForgeError>> {
        let kind = if self.issues().is_some() {
            ItemKind::Issue
        } else {
            ItemKind::PullRequest
        };
        self.browse_references(repo, kind, text, limit)
    }

    /// Search a single reference namespace, including GitLab's separate MR numbers.
    fn browse_references<'a>(
        &'a self,
        repo: &'a RepoKey,
        kind: ItemKind,
        text: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<perch_core::IssueReference>, ForgeError>> {
        Box::pin(async move {
            if !self.core_features().browse_text {
                return Err(ForgeError::Unsupported("browse text search"));
            }
            let query = BrowseQuery {
                repos: vec![repo.clone()],
                kind: Some(kind),
                text: (!text.is_empty()).then(|| text.into()),
                limit: Some(u32::try_from(limit).unwrap_or(u32::MAX)),
                ..Default::default()
            };
            let page = self.browse(&query, None).await?;
            Ok(page
                .hits
                .into_iter()
                .filter(|hit| &hit.repo == repo && hit.kind == kind)
                .take(limit)
                .map(|hit| perch_core::IssueReference {
                    number: hit.number,
                    state: hit.subject_state(),
                    title: hit.title,
                })
                .collect())
        })
    }

    // --- Optional Capability Sub-Traits ---
    //
    // `None` is the only way a forge says it lacks one of these operations.
    // `perch_forge::capabilities` turns each into its bit, if it has one.

    fn participants(&self) -> Option<&dyn ParticipantForge> {
        None
    }
    fn releases(&self) -> Option<&dyn ReleaseForge> {
        None
    }
    fn notifications(&self) -> Option<&dyn NotificationForge> {
        None
    }
    fn issues(&self) -> Option<&dyn IssueForge> {
        None
    }
    fn ci(&self) -> Option<&dyn CiForge> {
        None
    }
    fn reactions(&self) -> Option<&dyn ReactionForge> {
        None
    }
    fn history(&self) -> Option<&dyn HistoryForge> {
        None
    }
    fn remote_files(&self) -> Option<&dyn RemoteFileForge> {
        None
    }
    fn stars(&self) -> Option<&dyn StarForge> {
        None
    }
    fn merges(&self) -> Option<&dyn MergeForge> {
        None
    }
    fn reviewers(&self) -> Option<&dyn ReviewerForge> {
        None
    }
    fn assignees(&self) -> Option<&dyn AssigneeForge> {
        None
    }
    fn labels(&self) -> Option<&dyn LabelForge> {
        None
    }
    fn change_state(&self) -> Option<&dyn ChangeStateForge> {
        None
    }
    fn thread_resolution(&self) -> Option<&dyn ThreadResolutionForge> {
        None
    }
    fn repositories(&self) -> Option<&dyn RepositoryMetaForge> {
        None
    }
    fn merge_base(&self) -> Option<&dyn MergeBaseForge> {
        None
    }
}

/// Optional server-side merge-base lookup for commits a local checkout has not
/// fetched. It has no capability bit: the engine asks in the background and
/// stays conservative when a forge lacks it.
pub trait MergeBaseForge: Send + Sync {
    /// The merge base commit SHA of `base_sha` and `head_sha` in `repo`, or
    /// `Ok(None)` when either commit is unknown or they share no common
    /// ancestor.
    fn merge_base<'a>(
        &'a self,
        repo: &'a RepoKey,
        base_sha: &'a str,
        head_sha: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ForgeError>>;
}

/// Optional repository metadata the engine consults before cloning and when
/// finding where a fork's change requests go. It has no capability bit: the
/// engine asks for it in the background and goes on without it.
pub trait RepositoryMetaForge: Send + Sync {
    /// The root of the fork network `repo` belongs to (`repo` itself when it
    /// is not a fork).
    fn fork_root<'a>(&'a self, repo: &'a RepoKey) -> BoxFuture<'a, Result<RepoKey, ForgeError>>;

    /// Check the owning connection before following a fork to another project.
    /// Single-project endpoints may return the root directly.
    fn fork_root_within<'a>(
        &'a self,
        repo: &'a RepoKey,
        _owns: &'a (dyn Fn(&RepoKey) -> bool + Sync),
    ) -> BoxFuture<'a, Result<RepoKey, ForgeError>> {
        self.fork_root(repo)
    }

    /// The repository's size in kilobytes, as the forge counts it.
    fn repository_size_kb<'a>(
        &'a self,
        repo: &'a RepoKey,
    ) -> BoxFuture<'a, Result<u64, ForgeError>>;
}

/// Optional closing, reopening and draft toggling of change requests.
pub trait ChangeStateForge: Send + Sync {
    /// Which transitions this forge makes. A forge that makes none returns
    /// `None` from `Forge::change_state` instead.
    fn features(&self) -> ChangeStateFeatures;

    /// Close or reopen the change request, and the change request as the
    /// forge answered when it answers with one. An action whose
    /// `ChangeStateFeatures` flag is false fails with `Unsupported`.
    fn set_change_state<'a>(
        &'a self,
        key: &'a SubjectKey,
        action: ChangeStateAction,
    ) -> BoxFuture<'a, Result<Option<PullRequest>, ForgeError>>;

    /// Mark the change request a draft, or ready for review. Fails with
    /// `Unsupported` when `ChangeStateFeatures::draft` is false.
    fn set_change_draft<'a>(
        &'a self,
        key: &'a SubjectKey,
        draft: bool,
    ) -> BoxFuture<'a, Result<(), ForgeError>>;
}

/// Optional lookup of who acted last on change requests and issues.
pub trait ParticipantForge: Send + Sync {
    /// Most recent actors on change requests and issues, grouped by account.
    fn fetch_participants<'a>(
        &'a self,
        subjects: &'a [(RepoKey, ItemKind, u64)],
    ) -> BoxFuture<'a, Result<SubjectParticipants, ForgeError>>;
}

/// Optional resolving and unresolving of review threads.
pub trait ThreadResolutionForge: Send + Sync {
    /// Resolve a thread, or unresolve it. `thread.id` is the thread's
    /// `RemoteId` and `thread.handle` is the handle resolving goes by, the
    /// thread's `ThreadRemoteState::resolve_handle` as this adapter last
    /// gave it, which may differ from the one a reply goes by. Whether the
    /// thread is resolved after. A thread on a subject whose discussions are
    /// never resolvable, such as an issue, is a caller bug, refused as
    /// `InvalidRequest`.
    fn set_discussion_resolved<'a>(
        &'a self,
        thread: &'a ThreadRef,
        resolved: bool,
    ) -> BoxFuture<'a, Result<bool, ForgeError>>;
}

/// Optional merging of change requests through the forge API.
pub trait MergeForge: Send + Sync {
    /// Which merge modes `merge_change_request` accepts.
    fn features(&self) -> MergeFeatures;

    /// Merge the change request at `opts.head_sha`, or queue it to merge
    /// there once the forge's checks pass. A mode whose `MergeFeatures` flag
    /// is false fails with `Unsupported`. An option Perch never offers, such
    /// as GitLab's `MergeMethod::Rebase` or GitHub's `delete_source_branch`,
    /// is `InvalidRequest`. Any other refusal, such as a method the
    /// repository disallows, comes back as the forge's own error.
    fn merge_change_request<'a>(
        &'a self,
        key: &'a SubjectKey,
        opts: MergeOptions,
    ) -> BoxFuture<'a, Result<MergeResult, ForgeError>>;
}

/// Optional reviewer requests on change requests. A sub-trait of `Forge`
/// because the default `change_requested_reviewer` reads the change request
/// through it.
pub trait ReviewerForge: Forge {
    /// Replace the complete set of individual reviewer requests. An empty set
    /// clears them. Team requests remain untouched.
    fn set_requested_reviewers<'a>(
        &'a self,
        key: &'a SubjectKey,
        reviewers: &'a [String],
    ) -> BoxFuture<'a, Result<(), ForgeError>>;

    /// Change one requested user without discarding other requests.
    fn change_requested_reviewer<'a>(
        &'a self,
        key: &'a SubjectKey,
        login: &'a str,
        request: bool,
    ) -> BoxFuture<'a, Result<perch_core::RequestedReviewers, ForgeError>> {
        Box::pin(async move {
            if login.trim().is_empty() {
                return Err(ForgeError::InvalidRequest("empty reviewer login".into()));
            }
            let version = self.credential_version();
            let pull = self.fetch_change_request(key).await?;
            if self.credential_version() != version {
                return Err(ForgeError::Conflict(
                    "forge credentials changed during reviewer lookup".into(),
                ));
            }
            let mut users = pull.requested_reviewers;
            let had = users
                .iter()
                .any(|u| u.reviewer_id().eq_ignore_ascii_case(login));
            if request != had {
                if request {
                    users.push(perch_core::Reviewer {
                        bitbucket_account: None,
                        login: login.to_string(),
                        avatar_url: String::new(),
                    });
                } else {
                    users.retain(|u| !u.reviewer_id().eq_ignore_ascii_case(login));
                }
                let logins = users
                    .iter()
                    .map(|u| u.reviewer_id().to_owned())
                    .collect::<Vec<_>>();
                self.set_requested_reviewers(key, &logins).await?;
                let fresh = self
                    .fetch_change_request(key)
                    .await
                    .ok()
                    .filter(|_| self.credential_version() == version);
                if let Some(fresh) = fresh {
                    return Ok(perch_core::RequestedReviewers {
                        requested_reviewers: fresh.requested_reviewers,
                        review_requested: fresh.review_requested,
                        updated_at: fresh.updated_at,
                    });
                }
            }
            Ok(perch_core::RequestedReviewers {
                review_requested: if had == request {
                    pull.review_requested
                } else {
                    !users.is_empty()
                },
                requested_reviewers: users,
                updated_at: pull.updated_at,
            })
        })
    }

    /// Users eligible for the picker, or None when the viewer cannot request them.
    fn requestable_reviewers<'a>(
        &'a self,
        key: &'a SubjectKey,
        limit: usize,
    ) -> BoxFuture<'a, Result<Option<Vec<MentionableUser>>, ForgeError>>;
}

/// Optional assignees on change requests and issues.
pub trait AssigneeForge: Send + Sync {
    /// Users eligible for the picker, or None when the viewer cannot assign them.
    fn assignable_users<'a>(
        &'a self,
        key: &'a SubjectKey,
        limit: usize,
    ) -> BoxFuture<'a, Result<Option<Vec<MentionableUser>>, ForgeError>>;

    /// Assign `login`, or take them off, without discarding other assignees.
    fn change_assignee<'a>(
        &'a self,
        key: &'a SubjectKey,
        login: &'a str,
        assign: bool,
    ) -> BoxFuture<'a, Result<perch_core::Assigned, ForgeError>>;
}

/// Apply existing repository labels to issues and change requests.
pub trait LabelForge: Send + Sync {
    /// Choices for the picker, or None when the viewer cannot edit labels.
    fn available_labels<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<Option<Vec<perch_core::LabelChoice>>, ForgeError>>;

    /// Add or remove just this label and return the subject's resulting labels.
    fn change_label<'a>(
        &'a self,
        key: &'a SubjectKey,
        name: &'a str,
        add: bool,
    ) -> BoxFuture<'a, Result<Vec<perch_core::Label>, ForgeError>>;
}

/// Optional inbox / notifications / To-Dos capability.
pub trait NotificationForge: Send + Sync {
    /// What this inbox supports beyond polling and dismissing.
    fn features(&self) -> NotificationFeatures;

    fn poll_notifications<'a>(
        &'a self,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<NotificationPoll, ForgeError>>;

    /// Whether this notification needs its associated CI run looked up.
    fn wants_run(&self, _thread: &Thread) -> bool {
        false
    }
    /// Resolved and missing run lookups. Failed requests leave the revision out for retry.
    fn run_snapshots<'a>(
        &'a self,
        _rows: &'a [Thread],
    ) -> BoxFuture<'a, Result<Vec<NotificationRun>, ForgeError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// Enrich inbox rows in one account. Returned ids refer to the input rows.
    fn subject_snapshots<'a>(
        &'a self,
        _rows: &'a [Thread],
    ) -> BoxFuture<'a, Result<Vec<(String, perch_core::SubjectSnapshot)>, ForgeError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Read the latest revision before a destructive dismissal, or `None`
    /// when the inbox no longer holds `thread_id`.
    fn fetch_notification<'a>(
        &'a self,
        thread_id: &'a RemoteId,
    ) -> BoxFuture<'a, Result<Option<Thread>, ForgeError>>;

    /// Mark a notification read without dismissing it. Fails with
    /// `Unsupported` when `NotificationFeatures::unread` is false.
    fn mark_read<'a>(&'a self, thread_id: &'a RemoteId) -> BoxFuture<'a, Result<(), ForgeError>>;

    fn mark_done<'a>(&'a self, thread_id: &'a RemoteId) -> BoxFuture<'a, Result<(), ForgeError>>;

    /// Unsubscribe from future activity on `thread_id` and mark the
    /// notification done so it leaves the inbox.
    ///
    /// Forges whose `NotificationFeatures::unsubscribe` is false must return
    /// `Err(ForgeError::Unsupported(_))` without mutating notification state.
    /// Implementations that perform these as separate provider requests must
    /// return an error if either step fails; if unsubscribing succeeds and
    /// marking done fails, `ignore` returns the error so callers know the
    /// dismissal did not complete and can keep or restore the row.
    fn ignore<'a>(&'a self, thread_id: &'a RemoteId) -> BoxFuture<'a, Result<(), ForgeError>>;
}

/// A subject's issue and, when available, its conversation on the same account.
#[derive(Debug)]
pub struct IssueRead {
    pub issue: Issue,
    pub discussion: Option<Discussion>,
    /// Whether this read established the reaction counts and edit permission on the body.
    pub body_rights_authoritative: bool,
}

/// Optional native issue tracker capability.
pub trait IssueForge: Send + Sync {
    /// What this tracker supports beyond its required operations.
    fn features(&self) -> IssueFeatures;

    /// Searching issue titles and reading and changing the viewer's
    /// engagement with issues, which in-app feedback uses to find and +1 an
    /// existing report.
    fn engagement(&self) -> Option<&dyn IssueEngagementForge> {
        None
    }

    fn fetch_issue<'a>(&'a self, key: &'a SubjectKey) -> BoxFuture<'a, Result<Issue, ForgeError>>;

    fn fetch_issue_view<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<IssueRead, ForgeError>>;

    fn create_issue(&self, req: CreateIssueRequest) -> BoxFuture<'_, Result<Issue, ForgeError>>;

    /// Replace the issue's description.
    fn update_issue<'a>(
        &'a self,
        key: &'a SubjectKey,
        body: &'a str,
    ) -> BoxFuture<'a, Result<UpdatedDescription, ForgeError>>;

    /// Close the issue. A reason other than `IssueCloseReason::Completed`
    /// fails with `Unsupported` when `IssueFeatures::close_reasons` is false.
    fn close_issue<'a>(
        &'a self,
        key: &'a SubjectKey,
        reason: Option<IssueCloseReason>,
    ) -> BoxFuture<'a, Result<Issue, ForgeError>>;

    fn reopen_issue<'a>(&'a self, key: &'a SubjectKey) -> BoxFuture<'a, Result<Issue, ForgeError>>;

    fn viewer_issue_rights<'a>(
        &'a self,
        key: &'a SubjectKey,
    ) -> BoxFuture<'a, Result<IssueRights, ForgeError>>;
}

/// Optional issue search and viewer engagement, reached through
/// `IssueForge::engagement`.
pub trait IssueEngagementForge: Send + Sync {
    /// Up to `limit` open issues in `repo` whose titles match `words`.
    fn search_open_titles<'a>(
        &'a self,
        repo: &'a RepoKey,
        words: &'a [String],
        limit: u32,
    ) -> BoxFuture<'a, Result<Vec<perch_core::SearchHit>, ForgeError>>;

    /// The viewer's reactions and subscription on each of `numbers`.
    fn issue_engagement<'a>(
        &'a self,
        repo: &'a RepoKey,
        numbers: &'a [u64],
    ) -> BoxFuture<'a, Result<Vec<perch_core::IssueViewerState>, ForgeError>>;

    /// Subscribe the viewer to the issue `handle` names, and whether they
    /// are subscribed after.
    fn subscribe<'a>(
        &'a self,
        subject: &'a SubjectKey,
        handle: &'a RemoteHandle,
    ) -> BoxFuture<'a, Result<bool, ForgeError>>;
}

/// Optional CI checks / pipelines / build statuses capability.
pub trait CiForge: Send + Sync {
    fn fetch_checks<'a>(
        &'a self,
        key: &'a SubjectKey,
        head_sha: &'a str,
    ) -> BoxFuture<'a, Result<Checks, ForgeError>>;

    fn probe_checks<'a>(
        &'a self,
        key: &'a SubjectKey,
        head_sha: &'a str,
        validator: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Conditional<CheckProbe>, ForgeError>> {
        Box::pin(async move {
            let checks = self.fetch_checks(key, head_sha).await?;
            CheckProbe::from_checks(checks, validator)
        })
    }
}

/// Optional emoji reactions / award emoji capability.
pub trait ReactionForge: Send + Sync {
    fn set_reaction<'a>(
        &'a self,
        target: &'a CommentRef,
        kind: ReactionKind,
        add: bool,
    ) -> BoxFuture<'a, Result<Reactions, ForgeError>>;
}

/// Optional repository-wide history archive synchronization capability.
pub trait HistoryForge: Send + Sync {
    /// Full listings allow a worker to recheck previously archived items missing from a pass.
    fn lists_full_history(&self) -> bool {
        false
    }

    /// The current repository after a rename. Archives keep their configured key.
    fn history_repository<'a>(
        &'a self,
        repo: &'a RepoKey,
    ) -> BoxFuture<'a, Result<RepoKey, ForgeError>> {
        Box::pin(async move { Ok(repo.clone()) })
    }
    fn history_page<'a>(
        &'a self,
        repo: &'a RepoKey,
        stream: HistoryStream,
        since: Option<Timestamp>,
        next_path: Option<&'a str>,
    ) -> BoxFuture<'a, Result<HistoryPage, ForgeError>>;

    fn fetch_history_subject<'a>(
        &'a self,
        repo: &'a RepoKey,
        canonical: &'a RepoKey,
        subject: HistorySubject,
    ) -> BoxFuture<'a, Result<Option<(perch_core::ItemSubject, Discussion)>, ForgeError>>;
}

/// Optional remote file read & single-file commit capability (used for
/// applying inline code suggestions directly to the remote branch).
pub trait RemoteFileForge: Send + Sync {
    fn read_file<'a>(
        &'a self,
        repo: &'a RepoKey,
        git_ref: &'a str,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ForgeError>>;

    fn commit_file<'a>(
        &'a self,
        repo: &'a RepoKey,
        branch: &'a str,
        expected_head_sha: &'a str,
        path: &'a str,
        contents: &'a str,
        message: &'a str,
    ) -> BoxFuture<'a, Result<String, ForgeError>>;
}

/// Optional repository star capability.
pub trait StarForge: Send + Sync {
    fn is_starred<'a>(&'a self, repo: &'a RepoKey) -> BoxFuture<'a, Result<bool, ForgeError>>;
    fn add_star<'a>(&'a self, repo: &'a RepoKey) -> BoxFuture<'a, Result<(), ForgeError>>;
}

/// Published releases from the repository selected for this provider.
pub trait ReleaseForge: Send + Sync {
    fn latest<'a>(
        &'a self,
        repo: &'a RepoKey,
    ) -> BoxFuture<'a, Result<Option<perch_core::Release>, ForgeError>>;
    fn download<'a>(
        &'a self,
        repo: &'a RepoKey,
        asset: &'a perch_core::ReleaseAsset,
    ) -> BoxFuture<'a, Result<Vec<u8>, ForgeError>>;
}
