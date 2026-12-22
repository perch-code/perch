//! Forge abstraction layer: capability-based traits, multi-forge registry,
//! structured browse queries, and shared corporate-ready HTTP/auth transport.

pub mod capabilities;
pub mod driver;
pub mod error;
mod git_remote;
pub mod preview;
pub mod query;
pub mod registry;
pub mod traits;
pub mod web;

pub use capabilities::{
    capabilities, validate_browse, ChangeStateFeatures, CoreFeatures, ForgeAuthStatus,
    ForgeCapabilities, ForgeSnapshot, ForgeSummary, IssueFeatures, MergeFeatures,
    NotificationFeatures, ReviewFeatures,
};
pub use driver::{CheckThreadInfo, ForgeDriver, ForgeDriverRegistry};
pub use error::ForgeError;
pub use git_remote::{decode_url_path, encode_url_path, GitRemoteUrls};
pub use perch_http::{
    AccessHeaderProvider, AuthScheme, CredentialVersion, HttpClient, HttpError, HttpResponse,
    ResolvedCredentials, ResolvedTokenSource, SecretString, TokenProvider, MAX_MEDIA_BYTES,
};
pub use web::{dialect, WebDialect};
mod browse_merge;
pub use browse_merge::merge_browse_pages;
pub use query::{BrowsePage, BrowseQuery, BrowseSort, Conditional, FilterState, Involvement};
pub use registry::ForgeRegistry;
pub use traits::{
    AssigneeForge, BoxFuture, ChangeStateAction, ChangeStateForge, CheckProbe, CiForge,
    CreateChangeRequest, CreateIssueRequest, DiffAnchor, Forge, HistoryForge, InlineCommentDraft,
    IssueEngagementForge, IssueForge, IssueRead, LabelForge, MergeBaseForge, MergeForge,
    MergeOptions, NotificationForge, NotificationPoll, NotificationRun, ParsedForgeUrl,
    ParticipantForge, PostedComment, PostedCommentData, ReactionForge, ReleaseForge,
    RemoteFileForge, RepositoryMetaForge, ReviewSubmission, ReviewVerdict, ReviewerForge,
    StarForge, SubjectParticipants, SubjectRead, SubmittedReview, ThreadResolutionForge,
    UpdatedDescription, ViewerIdentity, WebUrlTarget,
};
