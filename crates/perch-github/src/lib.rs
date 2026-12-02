//! GitHub notifications: model, REST client, and local cache.
//!
//! This crate has no UI dependencies and never will. Data and IO stay
//! separable from the Floem layer so both can be tested on their own.

pub mod auth;
pub mod client;
pub mod commits;
pub mod link_preview;
pub mod releases;
mod responses;
mod subjects;

pub use perch_core::*;
pub use perch_core::{
    activity, assignees, cache, comments, config, config_edit, discussion, history, items,
    mentions, model, pulls, reactions, references, reviewers, reviews, search, subscription,
    timeline, users, workflow_runs,
};

pub use auth::{resolve_token, Token, TokenSource};
pub use client::{
    CheckProbe, CheckTags, EditedComment, Error, GitHub, HistoryPage, HistoryStream,
    HistorySubject, ListResult, PullLookup,
};
pub use commits::Unreadable;
pub use link_preview::{GitHubLink, GitHubPreview};
pub use releases::{Release, ReleaseAsset};
