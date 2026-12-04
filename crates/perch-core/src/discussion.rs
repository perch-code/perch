//! Pull request and issue discussions.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::comments::Side;
use crate::reactions::Reactions;
use crate::timeline::PullEvent;

/// The verdict attached to a submitted pull-request review.
///
/// Keep the spelling used by the app–engine protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PullReviewEvent {
    Comment,
    Approve,
    RequestChanges,
}

impl PullReviewEvent {
    /// A summary is optional only for an approval. GitHub rejects empty
    /// comment and change-request reviews with a 422, so catch those before
    /// spending a request or triggering abuse-rate-limit accounting.
    pub fn requires_body(self) -> bool {
        matches!(self, Self::Comment | Self::RequestChanges)
    }
}

fn deserialize_opt_non_empty_handle<'de, D>(
    deserializer: D,
) -> Result<Option<crate::RemoteHandle>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw: Option<String> = Option::deserialize(deserializer)?;
    Ok(raw.filter(|s| !s.is_empty()).map(crate::RemoteHandle::new))
}

/// Canonical view key for a remote description, comment, review, or thread:
/// prefers the forge's opaque handle and falls back to its canonical `RemoteId`.
pub fn target_key<'a>(
    remote_id: Option<&'a crate::RemoteId>,
    handle: Option<&'a crate::RemoteHandle>,
) -> Option<&'a str> {
    handle
        .map(crate::RemoteHandle::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            remote_id
                .map(crate::RemoteId::as_str)
                .filter(|s| !s.is_empty())
        })
}

/// True when `needle` is non-empty and matches either `handle` or `remote_id`.
pub fn matches_target(
    remote_id: Option<&crate::RemoteId>,
    handle: Option<&crate::RemoteHandle>,
    needle: &str,
) -> bool {
    !needle.is_empty()
        && (handle.is_some_and(|h| h.as_str() == needle)
            || remote_id.is_some_and(|id| id.as_str() == needle))
}

/// Everything said on one pull request, as the forge lists it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Discussion {
    /// Canonical forge-scoped ID of the description body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<crate::RemoteId>,
    /// Forge-private opaque handle for the description body.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "node_id",
        deserialize_with = "deserialize_opt_non_empty_handle"
    )]
    pub handle: Option<crate::RemoteHandle>,
    /// When the pull request was opened.
    pub opened_at: Option<Timestamp>,
    /// The pull request's description, as written.
    pub body: String,
    /// The reactions on the description.
    #[serde(default)]
    pub reactions: Reactions,
    /// Whether GitHub lets the reader edit the description. Read with
    /// the reactions; false until they are.
    #[serde(default)]
    pub viewer_can_update: bool,
    /// The conversation tab, in time order.
    pub comments: Vec<IssueComment>,
    /// Each review's verdict and summary.
    pub reviews: Vec<Review>,
    /// Comments on lines of the diff, each belonging to a review.
    pub review_comments: Vec<ReviewComment>,
    /// What was done to the pull request or issue, as the forge's timeline
    /// lists it, with the opening the timeline has no line for.
    pub events: Vec<PullEvent>,
    /// What the forge says of each review or conversation thread: resolved or
    /// not, outdated or not.
    #[serde(default)]
    pub review_threads: Vec<ReviewThreadState>,
}

impl Discussion {
    /// View key for this discussion description.
    pub fn target_key(&self) -> Option<&str> {
        target_key(self.remote_id.as_ref(), self.handle.as_ref())
    }

    /// True when `needle` matches this discussion description's handle or `RemoteId`.
    pub fn matches_target(&self, needle: &str) -> bool {
        matches_target(self.remote_id.as_ref(), self.handle.as_ref(), needle)
    }

    /// Resolve a comment, review, or description selected in this subject directly
    /// from its `remote_id`, `handle`, and thread state.
    pub fn comment_ref(
        &self,
        subject: &crate::SubjectKey,
        target_id: &str,
        place: CommentPlace,
    ) -> Option<crate::CommentRef> {
        use crate::{CommentRef, DiscussionHandle};
        if target_id.is_empty() {
            return None;
        }
        match place {
            CommentPlace::IssueBody | CommentPlace::PullRequestBody => {
                let expected = match subject.kind {
                    crate::ItemKind::PullRequest => CommentPlace::PullRequestBody,
                    crate::ItemKind::Issue => CommentPlace::IssueBody,
                };
                if place != expected || !self.matches_target(target_id) {
                    return None;
                }
                Some(CommentRef {
                    subject: subject.clone(),
                    discussion: None,
                    comment_id: self.remote_id.clone().or_else(|| {
                        self.handle
                            .as_ref()
                            .map(|h| crate::RemoteId::new(h.as_str()))
                    })?,
                    handle: self.handle.clone(),
                    native_id: None,
                    kind: place,
                })
            }
            CommentPlace::Conversation => {
                let c = self.comments.iter().find(|c| c.matches_target(target_id))?;
                let discussion = self
                    .review_threads
                    .iter()
                    .find(|s| s.root_comment_id == c.id || s.note_ids.contains(&c.id))
                    .map(|state| {
                        let root_comment =
                            self.comments.iter().find(|n| n.id == state.root_comment_id);
                        DiscussionHandle {
                            subject: subject.clone(),
                            discussion_id: state
                                .remote_id
                                .clone()
                                .or_else(|| root_comment.and_then(|n| n.remote_id.clone())),
                            handle: state.handle.clone().or_else(|| {
                                state
                                    .remote_id
                                    .as_ref()
                                    .map(|id| crate::RemoteHandle::new(id.as_str()))
                            }),
                            root_comment_id: (state.root_comment_id > 0)
                                .then_some(state.root_comment_id),
                        }
                    });
                Some(CommentRef {
                    subject: subject.clone(),
                    discussion,
                    comment_id: c
                        .remote_id
                        .clone()
                        .or_else(|| (c.id > 0).then(|| crate::RemoteId::new(c.id.to_string())))
                        .or_else(|| c.handle.as_ref().map(|h| crate::RemoteId::new(h.as_str())))?,
                    handle: c.handle.clone(),
                    native_id: (c.id > 0).then_some(c.id),
                    kind: CommentPlace::Conversation,
                })
            }
            CommentPlace::Review => {
                let r = self.reviews.iter().find(|r| r.matches_target(target_id))?;
                Some(CommentRef {
                    subject: subject.clone(),
                    discussion: None,
                    comment_id: r
                        .remote_id
                        .clone()
                        .or_else(|| (r.id > 0).then(|| crate::RemoteId::new(r.id.to_string())))
                        .or_else(|| r.handle.as_ref().map(|h| crate::RemoteId::new(h.as_str())))?,
                    handle: r.handle.clone(),
                    native_id: (r.id > 0).then_some(r.id),
                    kind: CommentPlace::Review,
                })
            }
            CommentPlace::Line | CommentPlace::FileComment => {
                let c = self
                    .review_comments
                    .iter()
                    .find(|c| c.matches_target(target_id))?;
                let kind = if c.line.or(c.original_line).is_some() {
                    CommentPlace::Line
                } else {
                    CommentPlace::FileComment
                };
                let roots = review_comment_roots(&self.review_comments);
                let root = roots.get(&c.id).copied().unwrap_or(c.id);
                let discussion = (root > 0).then(|| {
                    let state = self
                        .review_threads
                        .iter()
                        .find(|s| s.root_comment_id == root);
                    let root_comment = self.review_comments.iter().find(|rc| rc.id == root);
                    let discussion_id = state
                        .and_then(|s| s.remote_id.clone())
                        .or_else(|| root_comment.and_then(|rc| rc.remote_id.clone()));
                    let handle = state.and_then(|s| s.handle.clone());
                    DiscussionHandle {
                        subject: subject.clone(),
                        discussion_id,
                        handle,
                        root_comment_id: Some(root),
                    }
                });
                Some(CommentRef {
                    subject: subject.clone(),
                    discussion,
                    comment_id: c
                        .remote_id
                        .clone()
                        .or_else(|| (c.id > 0).then(|| crate::RemoteId::new(c.id.to_string())))
                        .or_else(|| c.handle.as_ref().map(|h| crate::RemoteId::new(h.as_str())))?,
                    handle: c.handle.clone(),
                    native_id: (c.id > 0).then_some(c.id),
                    kind,
                })
            }
        }
    }

    /// The opaque handle strings of everything here a reaction can be queried
    /// for in GraphQL: the body, each comment, and each review with a summary.
    pub fn reactable_ids(&self) -> Vec<String> {
        fn handle_str(h: &Option<crate::RemoteHandle>) -> Option<&str> {
            h.as_ref()
                .map(crate::RemoteHandle::as_str)
                .filter(|s| !s.is_empty())
        }
        let reviews = self
            .reviews
            .iter()
            .filter(|r| !r.body.trim().is_empty())
            .filter_map(|r| handle_str(&r.handle));
        handle_str(&self.handle)
            .into_iter()
            .chain(self.comments.iter().filter_map(|c| handle_str(&c.handle)))
            .chain(reviews)
            .chain(
                self.review_comments
                    .iter()
                    .filter_map(|c| handle_str(&c.handle)),
            )
            .map(str::to_owned)
            .collect()
    }

    /// Put the reactions read for a node on whatever here has that id.
    /// Whether anything did. An empty id names nothing, not the entries
    /// an older build kept without one.
    pub fn set_reactions(&mut self, node_id: &str, reactions: &Reactions) -> bool {
        self.each_node(node_id, |n| *n.reactions = reactions.clone())
    }

    /// Mark whether the reader may delete the comment with this node id,
    /// in the conversation or on a line. An empty id names nothing.
    pub fn set_deletable(&mut self, node_id: &str, deletable: bool) {
        self.each_node(node_id, |n| {
            if let Some(d) = n.viewer_can_delete {
                *d = deletable;
            }
        });
    }

    /// Mark whether the reader may edit what has this node id: the
    /// description, a comment in the conversation or on a line, or a
    /// review's summary. An empty id names nothing.
    pub fn set_updatable(&mut self, node_id: &str, updatable: bool) {
        self.each_node(node_id, |n| *n.viewer_can_update = updatable);
    }

    /// Put `body` on what has this node id: the description, a review's
    /// summary, or a comment. Whether anything did.
    pub fn set_body(&mut self, node_id: &str, body: &str) -> bool {
        self.each_node(node_id, |n| *n.body = body.to_string())
    }

    /// Where what has this target key is: the description, which this calls
    /// a pull request's (an issue's is the caller's to know), a review's
    /// summary, or a comment in the conversation or on a line. `None`
    /// for an empty id or one nothing here has.
    pub fn place_of(&self, target_id: &str) -> Option<CommentPlace> {
        if target_id.is_empty() {
            return None;
        }
        if self.matches_target(target_id) {
            Some(CommentPlace::PullRequestBody)
        } else if self.reviews.iter().any(|r| r.matches_target(target_id)) {
            Some(CommentPlace::Review)
        } else if self.comments.iter().any(|c| c.matches_target(target_id)) {
            Some(CommentPlace::Conversation)
        } else if let Some(c) = self
            .review_comments
            .iter()
            .find(|c| c.matches_target(target_id))
        {
            if c.line.or(c.original_line).is_some() {
                Some(CommentPlace::Line)
            } else {
                Some(CommentPlace::FileComment)
            }
        } else {
            None
        }
    }

    /// Run `f` on everything here matching this handle or `RemoteId`.
    fn each_node(&mut self, target_id: &str, mut f: impl FnMut(NodeMut<'_>)) -> bool {
        if target_id.is_empty() {
            return false;
        }
        let mut found = false;
        if self.matches_target(target_id) {
            f(NodeMut {
                body: &mut self.body,
                reactions: &mut self.reactions,
                viewer_can_update: &mut self.viewer_can_update,
                viewer_can_delete: None,
            });
            found = true;
        }
        for c in &mut self.comments {
            if c.matches_target(target_id) {
                f(NodeMut {
                    body: &mut c.body,
                    reactions: &mut c.reactions,
                    viewer_can_update: &mut c.viewer_can_update,
                    viewer_can_delete: Some(&mut c.viewer_can_delete),
                });
                found = true;
            }
        }
        for r in &mut self.reviews {
            if r.matches_target(target_id) {
                f(NodeMut {
                    body: &mut r.body,
                    reactions: &mut r.reactions,
                    viewer_can_update: &mut r.viewer_can_update,
                    viewer_can_delete: None,
                });
                found = true;
            }
        }
        for c in &mut self.review_comments {
            if c.matches_target(target_id) {
                f(NodeMut {
                    body: &mut c.body,
                    reactions: &mut c.reactions,
                    viewer_can_update: &mut c.viewer_can_update,
                    viewer_can_delete: Some(&mut c.viewer_can_delete),
                });
                found = true;
            }
        }
        found
    }

    /// Everything here with its reactions, keyed by [`target_key`], for the view.
    pub fn reactions_by_id(&self) -> impl Iterator<Item = (&str, &Reactions)> {
        self.target_key()
            .map(|k| (k, &self.reactions))
            .into_iter()
            .chain(
                self.comments
                    .iter()
                    .filter_map(|c| c.target_key().map(|k| (k, &c.reactions))),
            )
            .chain(
                self.reviews
                    .iter()
                    .filter_map(|r| r.target_key().map(|k| (k, &r.reactions))),
            )
            .chain(
                self.review_comments
                    .iter()
                    .filter_map(|c| c.target_key().map(|k| (k, &c.reactions))),
            )
    }
}

/// What a read or an edit changes on one node of a discussion, borrowed.
struct NodeMut<'a> {
    body: &'a mut String,
    reactions: &'a mut Reactions,
    viewer_can_update: &'a mut bool,
    /// `None` for the description and a review, which are never deleted.
    viewer_can_delete: Option<&'a mut bool>,
}

/// A review thread as GitHub keeps it: whether someone resolved it, and
/// whether the lines it was left on are gone from the head. Keyed by the
/// thread's first comment, which is the only id the REST list shares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewThreadState {
    /// Canonical forge-scoped ID of this thread (root comment's `RemoteId`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<crate::RemoteId>,
    /// Forge-private opaque handle used when replying to or resolving this thread.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "node_id",
        deserialize_with = "deserialize_opt_non_empty_handle"
    )]
    pub handle: Option<crate::RemoteHandle>,
    pub root_comment_id: u64,
    /// Conversation note IDs belonging to this thread (e.g. GitLab MR threads).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note_ids: Vec<u64>,
    pub resolved: bool,
    pub outdated: bool,
    /// Whether the forge lets the reader resolve the thread and unresolve it.
    #[serde(default)]
    pub can_resolve: bool,
}

impl ReviewThreadState {
    pub fn target_key(&self) -> Option<&str> {
        target_key(self.remote_id.as_ref(), self.handle.as_ref())
    }

    pub fn matches_target(&self, needle: &str) -> bool {
        matches_target(self.remote_id.as_ref(), self.handle.as_ref(), needle)
    }
}

/// Where something the reader can edit or delete was written, which
/// names the mutations that do it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CommentPlace {
    /// In the conversation: an issue comment.
    Conversation,
    /// On a line of a pull request's diff: a review comment.
    Line,
    /// On a whole file in a change request.
    FileComment,
    /// A pull request's description. Edited, never deleted.
    PullRequestBody,
    /// An issue's description. Edited, never deleted.
    IssueBody,
    /// A review's summary. Edited, never deleted.
    Review,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IssueComment {
    pub id: u64,
    /// Canonical forge-scoped ID of this comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<crate::RemoteId>,
    /// Forge-private opaque handle used for mutations and reactions on this comment.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "node_id",
        deserialize_with = "deserialize_opt_non_empty_handle"
    )]
    pub handle: Option<crate::RemoteHandle>,
    pub user: String,
    /// The author's avatar, for the issue view.
    pub user_avatar_url: String,
    pub body: String,
    pub created_at: Timestamp,
    pub updated_at: Option<Timestamp>,
    pub html_url: String,
    #[serde(default)]
    pub reactions: Reactions,
    /// Whether GitHub lets the reader delete the comment: its author
    /// may, and so may anyone with write access to the repository. Read
    /// with the reactions; false until they are, and on a row an older
    /// build kept.
    #[serde(default)]
    pub viewer_can_delete: bool,
    /// Whether GitHub lets the reader edit the comment, which goes as
    /// deleting does: read with the reactions, false until they are.
    #[serde(default)]
    pub viewer_can_update: bool,
}

impl IssueComment {
    pub fn target_key(&self) -> Option<&str> {
        target_key(self.remote_id.as_ref(), self.handle.as_ref())
    }

    pub fn matches_target(&self, needle: &str) -> bool {
        matches_target(self.remote_id.as_ref(), self.handle.as_ref(), needle)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub id: u64,
    /// Canonical forge-scoped ID of this review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<crate::RemoteId>,
    /// Forge-private opaque handle used for mutations and reactions on this review.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "node_id",
        deserialize_with = "deserialize_opt_non_empty_handle"
    )]
    pub handle: Option<crate::RemoteHandle>,
    pub user: String,
    /// The reviewer's picture, which a reviewer who only approved has
    /// nowhere else. Empty on a row an older build kept.
    #[serde(default)]
    pub user_avatar_url: String,
    pub body: String,
    /// `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED`, `PENDING`.
    pub state: String,
    /// Absent on a pending review.
    pub submitted_at: Option<Timestamp>,
    pub html_url: String,
    /// The reactions on the summary.
    #[serde(default)]
    pub reactions: Reactions,
    /// Whether GitHub lets the reader edit the summary. Read with the
    /// reactions, which are read only for a review with a summary.
    #[serde(default)]
    pub viewer_can_update: bool,
}

impl Review {
    pub fn target_key(&self) -> Option<&str> {
        target_key(self.remote_id.as_ref(), self.handle.as_ref())
    }

    pub fn matches_target(&self, needle: &str) -> bool {
        matches_target(self.remote_id.as_ref(), self.handle.as_ref(), needle)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewComment {
    pub id: u64,
    /// Canonical forge-scoped ID of this review comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_id: Option<crate::RemoteId>,
    /// Forge-private opaque handle used for mutations and reactions on this comment.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "node_id",
        deserialize_with = "deserialize_opt_non_empty_handle"
    )]
    pub handle: Option<crate::RemoteHandle>,
    pub pull_request_review_id: Option<u64>,
    pub in_reply_to_id: Option<u64>,
    pub user: String,
    /// The author's avatar. Empty on a row an older build kept.
    #[serde(default)]
    pub user_avatar_url: String,
    pub body: String,
    pub path: String,
    /// The line on the head side, or on the base side for a removed line.
    pub line: Option<u64>,
    pub original_line: Option<u64>,
    /// The first line of a range, when the comment is on more than one.
    #[serde(default)]
    pub start_line: Option<u64>,
    #[serde(default)]
    pub original_start_line: Option<u64>,
    /// The hunk the comment was left on, as GitHub shows it. What the
    /// nested block shows when the lines are not in the checkout.
    pub diff_hunk: String,
    /// Which file `line` counts in. `Left` is a comment on a removed line.
    pub side: Side,
    #[serde(default)]
    pub start_side: Option<Side>,
    /// The head the comment is on now, and the head it was left on. Empty
    /// on a row an older build kept.
    #[serde(default)]
    pub commit_id: String,
    #[serde(default)]
    pub original_commit_id: String,
    pub created_at: Timestamp,
    pub updated_at: Option<Timestamp>,
    pub html_url: String,
    #[serde(default)]
    pub reactions: Reactions,
    /// Whether GitHub lets the reader delete the comment: its author
    /// may, and so may anyone with write access to the repository. Read
    /// with the reactions; false until they are, and on a row an older
    /// build kept.
    #[serde(default)]
    pub viewer_can_delete: bool,
    /// Whether GitHub lets the reader edit the comment, which goes as
    /// deleting does: read with the reactions, false until they are.
    #[serde(default)]
    pub viewer_can_update: bool,
}

/// Map each visible comment to the oldest reachable parent in this snapshot.
/// A missing parent leaves its first surviving reply as the root. Memoizing
/// complete paths also bounds the work for deep chains and malformed cycles.
pub fn review_comment_roots<'a>(
    comments: impl IntoIterator<Item = &'a ReviewComment>,
) -> std::collections::HashMap<u64, u64> {
    use std::collections::{HashMap, HashSet};
    let parents: HashMap<_, _> = comments
        .into_iter()
        .map(|c| (c.id, c.in_reply_to_id))
        .collect();
    let mut roots = HashMap::with_capacity(parents.len());
    let mut path = Vec::new();
    let mut visited = HashSet::new();
    for &id in parents.keys() {
        let mut current = id;
        let root = loop {
            if let Some(&root) = roots.get(&current) {
                break root;
            }
            if !visited.insert(current) {
                // A cycle has no oldest parent. Use its smallest ID so all
                // participants agree regardless of response or hash order.
                break path
                    .iter()
                    .skip_while(|&&n| n != current)
                    .copied()
                    .min()
                    .unwrap_or(current);
            }
            path.push(current);
            match parents[&current].filter(|parent| parents.contains_key(parent)) {
                Some(parent) => current = parent,
                None => break current,
            }
        };
        for n in path.drain(..) {
            roots.insert(n, root);
        }
        visited.clear();
    }
    roots
}

impl ReviewComment {
    pub fn target_key(&self) -> Option<&str> {
        target_key(self.remote_id.as_ref(), self.handle.as_ref())
    }

    pub fn matches_target(&self, needle: &str) -> bool {
        matches_target(self.remote_id.as_ref(), self.handle.as_ref(), needle)
    }

    /// `path:line`, with the original line standing in when the comment is
    /// on a line the head no longer has.
    pub fn location(&self) -> String {
        match self.line.or(self.original_line) {
            Some(line) => format!("{}:{line}", self.path),
            None => self.path.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_v45_discussion_json_resolves_comment_refs() {
        let legacy_json = serde_json::json!({
            "node_id": "PR_kwDO1",
            "opened_at": "2026-09-16T10:00:00Z",
            "body": "PR description",
            "comments": [{
                "id": 101,
                "node_id": "IC_kwDO101",
                "user": "alice",
                "user_avatar_url": "",
                "body": "Issue comment",
                "created_at": "2026-09-16T11:00:00Z",
                "updated_at": null,
                "html_url": "https://github.com/acme/widgets/pull/7#issuecomment-101"
            }],
            "reviews": [{
                "id": 201,
                "node_id": "PRR_kwDO201",
                "user": "bob",
                "user_avatar_url": "",
                "state": "COMMENTED",
                "body": "Review summary",
                "submitted_at": "2026-09-16T11:30:00Z",
                "html_url": "https://github.com/acme/widgets/pull/7#pullrequestreview-201"
            }],
            "review_comments": [{
                "id": 301,
                "node_id": "PRRC_kwDO301",
                "pull_request_review_id": 201,
                "in_reply_to_id": null,
                "user": "bob",
                "user_avatar_url": "",
                "body": "Inline comment",
                "path": "src/lib.rs",
                "line": 12,
                "original_line": 12,
                "start_line": null,
                "original_start_line": null,
                "diff_hunk": "@@ -10,3 +10,3 @@",
                "side": "right",
                "start_side": null,
                "commit_id": "abc123",
                "original_commit_id": "abc123",
                "created_at": "2026-09-16T11:31:00Z",
                "updated_at": null,
                "html_url": "https://github.com/acme/widgets/pull/7#discussion_r301"
            }],
            "events": [],
            "review_threads": [{
                "node_id": "PRRT_kwDO301",
                "root_comment_id": 301,
                "resolved": false,
                "outdated": false,
                "can_resolve": true
            }]
        });
        let discussion: Discussion = serde_json::from_value(legacy_json).unwrap();
        let subject = crate::SubjectKey::new(
            crate::RepoKey::github("acme/widgets").unwrap(),
            crate::ItemKind::PullRequest,
            7,
        );

        let body_ref = discussion
            .comment_ref(&subject, "PR_kwDO1", CommentPlace::PullRequestBody)
            .expect("body ref from legacy handle");
        assert_eq!(body_ref.comment_id.as_str(), "PR_kwDO1");
        assert_eq!(body_ref.handle.unwrap().as_str(), "PR_kwDO1");

        let conv_ref = discussion
            .comment_ref(&subject, "IC_kwDO101", CommentPlace::Conversation)
            .expect("conversation comment ref from legacy id");
        assert_eq!(conv_ref.comment_id.as_str(), "101");
        assert_eq!(conv_ref.handle.unwrap().as_str(), "IC_kwDO101");

        let rev_ref = discussion
            .comment_ref(&subject, "PRR_kwDO201", CommentPlace::Review)
            .expect("review summary ref from legacy id");
        assert_eq!(rev_ref.comment_id.as_str(), "201");
        assert_eq!(rev_ref.handle.unwrap().as_str(), "PRR_kwDO201");

        let line_ref = discussion
            .comment_ref(&subject, "PRRC_kwDO301", CommentPlace::Line)
            .expect("line comment ref from legacy node_id");
        assert_eq!(line_ref.comment_id.as_str(), "301");
        assert_eq!(line_ref.handle.unwrap().as_str(), "PRRC_kwDO301");
        let thread_handle = line_ref.discussion.expect("thread discussion handle");
        assert_eq!(thread_handle.root_comment_id, Some(301));
        assert_eq!(thread_handle.handle.unwrap().as_str(), "PRRT_kwDO301");
    }
}
