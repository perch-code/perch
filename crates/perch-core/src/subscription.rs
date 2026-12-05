//! Subscription and reaction state for an issue.

/// An issue as +1 sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueViewerState {
    pub number: u64,
    /// The description's canonical ID, which a reaction on it is keyed by.
    /// It names the description within its issue only, as a discussion's
    /// description `RemoteId` does; GitHub gives every issue the same one,
    /// so `number` is what tells issues apart.
    pub remote_id: crate::RemoteId,
    /// What the forge acts on to react to the issue or subscribe to it.
    pub handle: crate::RemoteHandle,
    pub thumbs_up: u64,
    pub viewer_thumbs_up: bool,
    /// `SUBSCRIBED`, `UNSUBSCRIBED` or `IGNORED`.
    pub viewer_subscription: String,
}
