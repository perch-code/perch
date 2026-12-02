//! Forge-neutral domain models, configuration, and shared types for Perch.
//!
//! This crate has no UI or HTTP client dependencies and never will.

pub mod activity;
pub mod assignees;
pub mod cache;
pub mod comments;
pub mod config;
pub mod config_edit;
pub mod discussion;
pub mod history;
pub mod id;
pub mod items;
pub mod mentions;
pub mod model;
pub mod pulls;
pub mod reactions;
pub mod references;
pub mod reviewers;
pub mod reviews;
pub mod search;
pub mod subscription;
pub mod timeline;
pub mod users;
pub mod workflow_runs;

pub use activity::{ActivityEvent, ActivityOutcome, ItemActivity};
pub use assignees::{Assigned, MAX_ASSIGNEES};
pub use cache::{
    history_subject_id, history_subject_id_for_kind, notifications_cursor_key, Cache, CacheError,
    CacheOpen, DescriptionRewriteRecord, DraftRow, Reconciled, RunContext, RunEventAppend,
    StoredReveals, WorkGrantRecord, HISTORY_SUBJECT_ID_PREFIX, NOTIFICATIONS_CURSOR_PREFIX,
    NOTIFICATIONS_LAST_MODIFIED_KEY,
};
pub use comments::{
    Anchor, Author, CommentMessage, CommentThread, NewRunEvent, RevisionContext, RunEvent,
    RunEventRecord, RunHistoryCursor, RunHistoryFilter, RunHistoryPage, RunLabels, RunMode,
    RunOwner, RunPurpose, RunRecord, RunStatus, RunStep, RunSummary, RunUsage, Side,
    TerminalReason, ThreadOrigin,
};
pub use config::{
    append_repo, is_local, is_repo_path, remove_repo, split_model_speed, with_requested_speed,
    AgentConfig, AgentProviderConfig, Approvals, ApprovalsTable, CodexConfig, Config, DeclaredRepo,
    ForgeAccessConfig, ForgeAuthConfig, ForgeConfig, ForgeProviderConfig, ForgeSection,
    ForgeTlsConfig, GeminiConfig, OpenCodeConfig, PromptKind, PromptsConfig, RemoteConfig,
    RepoConfig, RepoLsp, RepoWork, WorkDefaults, CLAUDE_CODE, CODEX, CODEX_DEFAULT_MODEL,
    DEFAULT_ISSUE_DRAFT_PROMPT, DEFAULT_ISSUE_SUMMARY_PROMPT, DEFAULT_PR_DESCRIPTION_PROMPT,
    DEFAULT_PR_SUMMARY_PROMPT, GEMINI, LOCAL_OWNER, OPENCODE,
};
pub use config_edit::{
    is_client_key, present_keys, write_settings, AgentBackend, KnowledgeSetting, RepoSetting,
    Setting, Written, CLIENT_TABLES,
};
pub use discussion::{
    CommentPlace, Discussion, IssueComment, PullReviewEvent, Review, ReviewComment,
    ReviewCommentDraft, ReviewThreadState,
};
pub use history::{HistoryPage, HistoryStream, HistorySubject};
pub use id::{
    ChangeRefSpec, CommentKind, CommentRef, DiffRefs, DiscussionRef, ForgeId, ForgeKind,
    GitProtocol, RemoteId, RepoKey, RepoKeyError, SubjectKey, GITHUB_COM, LOCAL_HOST,
};
pub use items::{
    Checkout as ItemCheckout, Diverged, Divergence, Issue, IssueCloseReason, IssueRights, Item,
    Label, Subject as ItemSubject, SubjectKind as ItemKind,
};
pub use mentions::MentionableUser;
pub use model::{
    is_app_avatar, Participant, Reason, Repository, RunSnapshot, Subject, SubjectKind,
    SubjectSnapshot, SubjectState, Thread,
};
pub use pulls::{
    CheckStatus, CommitMessage, MergeMethod, MergeMethods, MergeResult, MergeState, MergeableState,
    PullRequest, PullRequestOverview, RepositoryPermission, ReviewDecision, Reviewer,
};
pub use reactions::{ReactionGroup, ReactionKind, Reactions};
pub use references::IssueReference;
pub use reviewers::{RequestedReviewers, MAX_REVIEWERS};
pub use reviews::{
    AnchorMapping, AnchorMappingMethod, AnchorMappingStatus, DeletedReviewHistory, Finding,
    FindingAuditAction, FindingAuditEntry, FindingDisposition, FindingSeverity, FindingTarget,
    FindingVerification, NewFinding, NewObservation, NewReviewerAttempt, Observation,
    ObservationKind, ReconciledObservation, ReviewAdmission, ReviewAnchor, ReviewEvidence,
    ReviewEvidenceSpan, ReviewGroup, ReviewGroupStatus, ReviewIngestion, ReviewIngestionResult,
    ReviewIngestionState, ReviewPreference, ReviewResultKind, ReviewSnapshot, ReviewThreadMessage,
    ReviewVerificationInput, ReviewerAttempt, ReviewerOutputSave, ReviewerPhase,
    StoredReviewerOutput, MAX_REVIEW_VERIFICATION_FINDINGS,
};
pub use search::{SearchHit, SearchPage};
pub use subscription::IssueViewerState;
pub use timeline::{PullEvent, PullEventKind, Reference};
pub use users::Profile;
pub use workflow_runs::{
    announced_verdict, Check, CheckKind, CheckRunState, CheckState, Checks, WorkflowRunPayload,
    WorkflowRunQuery,
};
