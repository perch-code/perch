//! Forge abstraction layer: capability-based traits, multi-forge registry,
//! structured browse queries, and shared corporate-ready HTTP/auth transport.

pub mod auth;
pub mod capabilities;
pub mod error;
pub mod http;
pub mod query;
pub mod registry;
pub mod traits;

pub use auth::{AccessHeaderProvider, SecretString, TokenProvider};
pub use capabilities::{ForgeAuthStatus, ForgeCapabilities, ForgeSummary};
pub use error::ForgeError;
pub use http::{ForgeHttpClient, HttpResponse, TokenScheme};
pub use query::{BrowsePage, BrowseQuery, BrowseSort, Conditional, FilterState, Involvement};
pub use registry::ForgeRegistry;
pub use traits::{
    BoxFuture, ChangeStateAction, CiForge, CreateChangeRequest, CreateIssueRequest, DiffAnchor,
    Forge, HistoryForge, InlineCommentDraft, IssueForge, MergeOptions, NotificationForge,
    NotificationPoll, ParsedForgeUrl, PostedComment, ReactionForge, RemoteFileForge,
    ReviewSubmission, ReviewVerdict, StarForge, ViewerIdentity, WebUrlTarget,
};
