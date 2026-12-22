//! Forge-neutral domain models, configuration, and shared types for Perch.
//!
//! This crate has no UI or HTTP client dependencies and never will.

pub mod activity;
pub mod assignees;
pub mod comments;
pub mod config;
pub mod config_edit;
mod credentials;
pub use credentials::WriteOnlyToken;
pub mod discussion;
pub mod history;
pub mod id;
pub mod items;
pub mod mentions;
pub mod model;
pub mod pulls;
pub mod reactions;
pub mod references;
pub mod releases;
pub mod reviewers;
pub mod reviews;
pub mod routing;
pub mod search;
pub use releases::{Release, ReleaseAsset};
pub mod subscription;
pub mod timeline;
pub mod users;
pub mod workflow_runs;

pub use activity::{ActivityEvent, ActivityOutcome, ItemActivity};
pub use assignees::{Assigned, MAX_ASSIGNEES};
pub use comments::{
    Anchor, Author, CommentMessage, CommentThread, NewRunEvent, RemoteThread, RevisionContext,
    RunEvent, RunEventRecord, RunHistoryCursor, RunHistoryFilter, RunHistoryPage, RunLabels,
    RunMode, RunOwner, RunPurpose, RunRecord, RunStatus, RunStep, RunSummary, RunUsage, Side,
    TerminalReason, ThreadOrigin, ThreadRemoteState,
};
pub use config::{
    append_repo, is_local, is_repo_path, remove_repo, split_model_speed, validate_knowledge_dir,
    validate_knowledge_repos, with_requested_speed, AgentConfig, AgentProviderConfig, Approvals,
    ApprovalsTable, BuiltinForgeValidationRules, ClientConfig, ClientForgeSection, CodexConfig,
    Config, DeclaredRepo, ForgeAccessConfig, ForgeAuthConfig, ForgeConfig, ForgeConnectionConfig,
    ForgeProviderConfig, ForgeRouteConfig, ForgeSection, ForgeTlsConfig, ForgeValidationRules,
    GeminiConfig, LoadedConfig, OpenCodeConfig, PromptKind, PromptsConfig, RawConfig,
    RawKnowledgeSource, RemoteConfig, RepoConfig, RepoLsp, RepoWork, WorkDefaults, CLAUDE_CODE,
    CODEX, CODEX_DEFAULT_MODEL, DEFAULT_ISSUE_DRAFT_PROMPT, DEFAULT_ISSUE_SUMMARY_PROMPT,
    DEFAULT_PR_DESCRIPTION_PROMPT, DEFAULT_PR_SUMMARY_PROMPT, GEMINI, LOCAL_OWNER, OPENCODE,
};
pub use config_edit::{
    is_client_key, present_keys, write_settings, AgentBackend, KnowledgeSetting, RepoSetting,
    Setting, Written, CLIENT_TABLES,
};
pub use discussion::{
    CommentPlace, Discussion, IssueComment, PullReviewEvent, Review, ReviewComment,
    ReviewThreadState, RowRef,
};
pub use history::{HistoryPage, HistoryStream, HistorySubject};
pub use id::{
    parse_user_repo_input, ChangeRefError, ChangeRefSpec, CommentKind, CommentRef, DiffRefs,
    ForgeDescriptor, ForgeId, ForgeIdError, ForgeKind, GitProtocol, HostSpec, MentionSyntax,
    RemoteHandle, RemoteId, RepoInputError, RepoKey, RepoKeyError, SubjectKey, ThreadRef,
    GITHUB_COM, GITLAB_COM, LOCAL_HOST,
};
pub use items::{
    Checkout as ItemCheckout, Diverged, Divergence, Issue, IssueCloseReason, IssueRights, Item,
    Label, LabelChoice, Subject as ItemSubject, SubjectKind as ItemKind,
};
pub use mentions::MentionableUser;
pub use model::{
    merge_account_threads, Participant, Reason, Repository, RunSnapshot, Subject, SubjectKind,
    SubjectSnapshot, SubjectState, Thread,
};
pub use pulls::{
    CheckStatus, CommitMessage, MergeMethod, MergeMethods, MergeResult, MergeState, MergeableState,
    PullRequest, PullRequestOverview, RepositoryPermission, ReviewDecision, Reviewer,
};
pub use reactions::{ReactionGroup, ReactionKind, Reactions};
pub use references::{IssueReference, ScopedReference};
pub use reviewers::{RequestedReviewers, MAX_REVIEWERS};
pub use reviews::{
    format_finding_message, stored_severity_label, AnchorMapping, AnchorMappingMethod,
    AnchorMappingStatus, DeletedReviewHistory, Finding, FindingAuditAction, FindingAuditEntry,
    FindingDisposition, FindingSeverity, FindingTarget, FindingVerification, NewFinding,
    NewObservation, NewReviewerAttempt, Observation, ObservationKind, ReconciledObservation,
    ReviewAdmission, ReviewAnchor, ReviewEvidence, ReviewEvidenceSpan, ReviewGroup,
    ReviewGroupStatus, ReviewIngestion, ReviewIngestionResult, ReviewIngestionState,
    ReviewPreference, ReviewResultKind, ReviewSnapshot, ReviewThreadMessage,
    ReviewVerificationInput, ReviewerAttempt, ReviewerOutputSave, ReviewerPhase,
    StoredReviewerOutput, MAX_REVIEW_VERIFICATION_FINDINGS,
};
pub use routing::ForgeRoutes;
pub use search::{SearchHit, SearchPage};
pub use subscription::IssueViewerState;
pub use timeline::{PullEvent, PullEventKind, Reference};
pub use users::{AccountIdentity, BitbucketAccount, Profile};
pub use workflow_runs::{Check, CheckKind, CheckRunState, CheckState, Checks};
