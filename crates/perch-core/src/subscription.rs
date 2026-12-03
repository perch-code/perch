//! Subscription and reaction state for an issue.

/// An issue as +1 sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueViewerState {
    pub number: u64,
    pub node_id: String,
    pub thumbs_up: u64,
    pub viewer_thumbs_up: bool,
    /// `SUBSCRIBED`, `UNSUBSCRIBED` or `IGNORED`.
    pub viewer_subscription: String,
}
