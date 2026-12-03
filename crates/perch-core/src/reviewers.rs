//! Requested reviewers for a pull request.

use crate::Reviewer;

/// The most people GitHub lets be requested to review one pull request.
pub const MAX_REVIEWERS: usize = 15;

/// The requested reviewers GitHub answered a change with, whether any
/// review request (including teams) remains pending, and when the pull
/// request last changed by its clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestedReviewers {
    pub requested_reviewers: Vec<Reviewer>,
    pub review_requested: bool,
    pub updated_at: Option<jiff::Timestamp>,
}
