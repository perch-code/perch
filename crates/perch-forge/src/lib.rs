//! Forge abstraction layer: capability-based traits, multi-forge registry,
//! structured browse queries, and shared corporate-ready HTTP/auth transport.

pub mod capabilities;
pub mod error;
pub mod query;
pub mod registry;
pub mod traits;

pub use capabilities::{ForgeAuthStatus, ForgeCapabilities, ForgeSummary};
pub use error::ForgeError;
pub use perch_http::{
    AccessHeaderProvider, AuthScheme, CredentialVersion, HttpClient, HttpError, HttpResponse,
    SecretString, TokenProvider, MAX_MEDIA_BYTES,
};
pub use query::{BrowsePage, BrowseQuery, BrowseSort, Conditional, FilterState, Involvement};
pub use registry::ForgeRegistry;
pub use traits::{
    BoxFuture, ChangeStateAction, CheckProbe, CiForge, CreateChangeRequest, CreateIssueRequest,
    DiffAnchor, Forge, HistoryForge, InlineCommentDraft, IssueForge, IssueRead, MergeOptions,
    NotificationForge, NotificationPoll, ParsedForgeUrl, PostedComment, PostedCommentData,
    ReactionForge, RemoteFileForge, ReviewSubmission, ReviewVerdict, StarForge, SubjectRead,
    SubmittedReview, ViewerIdentity, WebUrlTarget,
};
