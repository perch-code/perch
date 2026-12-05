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
/// its `RemoteId`. A row without one has no key, whatever handle it keeps:
/// the handle is the owning forge's to read, never an identity.
pub fn target_key(remote_id: Option<&crate::RemoteId>) -> Option<&str> {
    remote_id
        .map(crate::RemoteId::as_str)
        .filter(|s| !s.is_empty())
}

/// True when `needle` is non-empty and is this row's `RemoteId`.
pub fn matches_target(remote_id: Option<&crate::RemoteId>, needle: &str) -> bool {
    !needle.is_empty() && remote_id.is_some_and(|id| id.as_str() == needle)
}

/// A row [`Discussion::row_ref`] found by its `RemoteId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowRef {
    /// The row, with the handle its forge acts on it by.
    Handled(crate::CommentRef),
    /// The row, kept without a handle.
    Unhandled,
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
        target_key(self.remote_id.as_ref())
    }

    /// True when `needle` is this discussion description's `RemoteId`.
    pub fn matches_target(&self, needle: &str) -> bool {
        matches_target(self.remote_id.as_ref(), needle)
    }

    /// Resolve a comment, review, or description selected in this subject by
    /// its `RemoteId`, with its handle and thread state. Every row must carry its
    /// handle: one without resolves to nothing, and a thread without one is left
    /// unknown. [`Discussion::row_ref`] tells a row kept without a handle from
    /// no row at all.
    pub fn comment_ref(
        &self,
        subject: &crate::SubjectKey,
        target_id: &str,
        place: CommentPlace,
    ) -> Option<crate::CommentRef> {
        match self.row_ref(subject, target_id, place)? {
            RowRef::Handled(found) => Some(found),
            RowRef::Unhandled => None,
        }
    }

    /// [`Discussion::comment_ref`], with what it found when the row has no
    /// handle: an older build kept the row without one, and a fresh read of
    /// the discussion carries it. `None` when nothing here has this
    /// `RemoteId` at this place.
    pub fn row_ref(
        &self,
        subject: &crate::SubjectKey,
        target_id: &str,
        place: CommentPlace,
    ) -> Option<RowRef> {
        use crate::{CommentRef, RemoteHandle, RemoteId, ThreadRef};
        if target_id.is_empty() {
            return None;
        }
        let kept = |handle: &Option<RemoteHandle>| handle.clone().filter(|h| !h.is_empty());
        let thread = |id: Option<RemoteId>, handle: &Option<RemoteHandle>| {
            Some(ThreadRef {
                subject: subject.clone(),
                id: id?,
                handle: kept(handle)?,
            })
        };
        // The row was found by its `RemoteId`, so it has one.
        let comment = |id: &Option<RemoteId>,
                       handle: &Option<RemoteHandle>,
                       kind: CommentPlace,
                       thread: Option<ThreadRef>| {
            let id = id.clone()?;
            Some(match kept(handle) {
                Some(handle) => RowRef::Handled(CommentRef {
                    subject: subject.clone(),
                    kind,
                    id,
                    handle,
                    thread,
                }),
                None => RowRef::Unhandled,
            })
        };
        match place {
            CommentPlace::IssueBody | CommentPlace::PullRequestBody => {
                let expected = match subject.kind {
                    crate::ItemKind::PullRequest => CommentPlace::PullRequestBody,
                    crate::ItemKind::Issue => CommentPlace::IssueBody,
                };
                if place != expected || !self.matches_target(target_id) {
                    return None;
                }
                comment(&self.remote_id, &self.handle, place, None)
            }
            CommentPlace::Conversation => {
                let c = self.comments.iter().find(|c| c.matches_target(target_id))?;
                let thread = self
                    .review_threads
                    .iter()
                    .find(|s| s.root_comment_id == c.id || s.note_ids.contains(&c.id))
                    .and_then(|state| {
                        let root_comment =
                            self.comments.iter().find(|n| n.id == state.root_comment_id);
                        let id = state
                            .remote_id
                            .clone()
                            .or_else(|| root_comment.and_then(|n| n.remote_id.clone()));
                        thread(id, &state.handle)
                    });
                comment(&c.remote_id, &c.handle, CommentPlace::Conversation, thread)
            }
            CommentPlace::Review => {
                let r = self.reviews.iter().find(|r| r.matches_target(target_id))?;
                comment(&r.remote_id, &r.handle, CommentPlace::Review, None)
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
                let thread = (root > 0)
                    .then(|| {
                        let state = self
                            .review_threads
                            .iter()
                            .find(|s| s.root_comment_id == root);
                        let root_comment = self.review_comments.iter().find(|rc| rc.id == root);
                        let handle = state
                            .and_then(|s| s.handle.clone())
                            .or_else(|| root_comment.and_then(|rc| rc.reply_handle.clone()));
                        let id = state
                            .and_then(|s| s.remote_id.clone())
                            .or_else(|| root_comment.and_then(|rc| rc.remote_id.clone()));
                        thread(id, &handle)
                    })
                    .flatten();
                comment(&c.remote_id, &c.handle, kind, thread)
            }
        }
    }

    /// Put the reactions read for `target` on the row with that `RemoteId`.
    /// Whether anything did. An empty id names nothing.
    pub fn set_reactions(&mut self, target: &crate::RemoteId, reactions: &Reactions) -> bool {
        self.each_row(target.as_str(), |_, r| *r = reactions.clone())
    }

    /// Put `body` on the row with this `RemoteId`: the description, a review's
    /// summary, or a comment. Whether anything did.
    pub fn set_body(&mut self, target: &crate::RemoteId, body: &str) -> bool {
        self.each_row(target.as_str(), |b, _| *b = body.to_string())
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

    /// Run `f` on the body and reactions of every row here with this `RemoteId`.
    fn each_row(
        &mut self,
        target_id: &str,
        mut f: impl FnMut(&mut String, &mut Reactions),
    ) -> bool {
        if target_id.is_empty() {
            return false;
        }
        let mut found = false;
        if self.matches_target(target_id) {
            f(&mut self.body, &mut self.reactions);
            found = true;
        }
        for c in &mut self.comments {
            if c.matches_target(target_id) {
                f(&mut c.body, &mut c.reactions);
                found = true;
            }
        }
        for r in &mut self.reviews {
            if r.matches_target(target_id) {
                f(&mut r.body, &mut r.reactions);
                found = true;
            }
        }
        for c in &mut self.review_comments {
            if c.matches_target(target_id) {
                f(&mut c.body, &mut c.reactions);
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
        target_key(self.remote_id.as_ref())
    }

    pub fn matches_target(&self, needle: &str) -> bool {
        matches_target(self.remote_id.as_ref(), needle)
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
        target_key(self.remote_id.as_ref())
    }

    pub fn matches_target(&self, needle: &str) -> bool {
        matches_target(self.remote_id.as_ref(), needle)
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
        target_key(self.remote_id.as_ref())
    }

    pub fn matches_target(&self, needle: &str) -> bool {
        matches_target(self.remote_id.as_ref(), needle)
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
    /// What a reply to the thread this comment starts goes by, where its
    /// forge names that on the comment rather than on the thread's state:
    /// GitHub's REST API takes a reply to a thread by its first comment's
    /// number, so a read that could not get the threads' state still gives
    /// each one this. The thread's state, where there is one, names it
    /// instead. Only a thread's first comment's is read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_handle: Option<crate::RemoteHandle>,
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
        target_key(self.remote_id.as_ref())
    }

    pub fn matches_target(&self, needle: &str) -> bool {
        matches_target(self.remote_id.as_ref(), needle)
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

    /// An older build kept rows with handles and no `RemoteId`. Matching is by
    /// `RemoteId` alone, so a handle names nothing; the cache gives such rows
    /// their ids when it reads them, and the same rows then resolve.
    #[test]
    fn rows_are_named_by_their_remote_id_never_by_their_handle() {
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
        let mut discussion: Discussion = serde_json::from_value(legacy_json).unwrap();
        let subject = crate::SubjectKey::new(
            crate::RepoKey::github("acme/widgets").unwrap(),
            crate::ItemKind::PullRequest,
            7,
        );
        for (handle, place) in [
            ("PR_kwDO1", CommentPlace::PullRequestBody),
            ("IC_kwDO101", CommentPlace::Conversation),
            ("PRR_kwDO201", CommentPlace::Review),
            ("PRRC_kwDO301", CommentPlace::Line),
        ] {
            assert_eq!(discussion.place_of(handle), None, "{handle}");
            assert_eq!(discussion.comment_ref(&subject, handle, place), None);
        }
        assert_eq!(discussion.target_key(), None);
        assert_eq!(discussion.reactions_by_id().count(), 0);

        let id = |s: &str| Some(crate::RemoteId::new(s));
        discussion.remote_id = id("test:body");
        discussion.comments[0].remote_id = id("test:ic:101");
        discussion.reviews[0].remote_id = id("test:rev:201");
        discussion.review_comments[0].remote_id = id("test:rc:301");
        discussion.review_threads[0].remote_id = id("test:rc:301");

        let body_ref = discussion
            .comment_ref(&subject, "test:body", CommentPlace::PullRequestBody)
            .expect("body ref");
        assert_eq!(body_ref.id.as_str(), "test:body");
        assert_eq!(body_ref.handle.as_str(), "PR_kwDO1");

        let conv_ref = discussion
            .comment_ref(&subject, "test:ic:101", CommentPlace::Conversation)
            .expect("conversation comment ref");
        assert_eq!(conv_ref.id.as_str(), "test:ic:101");
        assert_eq!(conv_ref.handle.as_str(), "IC_kwDO101");

        let rev_ref = discussion
            .comment_ref(&subject, "test:rev:201", CommentPlace::Review)
            .expect("review summary ref");
        assert_eq!(rev_ref.id.as_str(), "test:rev:201");
        assert_eq!(rev_ref.handle.as_str(), "PRR_kwDO201");

        let line_ref = discussion
            .comment_ref(&subject, "test:rc:301", CommentPlace::Line)
            .expect("line comment ref");
        assert_eq!(line_ref.id.as_str(), "test:rc:301");
        assert_eq!(line_ref.handle.as_str(), "PRRC_kwDO301");
        let thread = line_ref.thread.expect("thread ref");
        assert_eq!(thread.id.as_str(), "test:rc:301");
        assert_eq!(thread.handle.as_str(), "PRRT_kwDO301");

        let mut thumbs = Reactions::default();
        thumbs.toggle(crate::ReactionKind::ThumbsUp, true);
        assert!(!discussion.set_body(&crate::RemoteId::new("PRR_kwDO201"), "by handle"));
        assert!(discussion.set_body(&crate::RemoteId::new("test:rev:201"), "edited"));
        assert_eq!(discussion.reviews[0].body, "edited");
        assert!(discussion.set_reactions(&crate::RemoteId::new("test:body"), &thumbs));
        assert_eq!(discussion.reactions, thumbs);
        assert!(!discussion.set_reactions(&crate::RemoteId::new(""), &thumbs));
    }

    /// A row kept without a handle names nothing to act on, and says so
    /// apart from a row that is not there: the caller reads it again.
    #[test]
    fn rows_kept_without_handles_are_found_without_one() {
        let line = |id: u64, reply_to: Option<u64>, handle: Option<&str>| {
            serde_json::json!({
                "id": id,
                "remote_id": format!("test:rc:{id}"),
                "node_id": handle,
                "pull_request_review_id": null,
                "in_reply_to_id": reply_to,
                "user": "bob",
                "user_avatar_url": "",
                "body": "Inline comment",
                "path": "src/lib.rs",
                "line": 12,
                "original_line": 12,
                "start_line": null,
                "original_start_line": null,
                "diff_hunk": "",
                "side": "right",
                "start_side": null,
                "commit_id": "abc123",
                "original_commit_id": "abc123",
                "created_at": "2026-09-16T11:31:00Z",
                "updated_at": null,
                "html_url": ""
            })
        };
        let discussion: Discussion = serde_json::from_value(serde_json::json!({
            "opened_at": "2026-09-16T10:00:00Z",
            "body": "",
            "comments": [{
                "id": 1,
                "remote_id": "test:ic:1",
                "user": "alice",
                "user_avatar_url": "",
                "body": "Issue comment",
                "created_at": "2026-09-16T11:00:00Z",
                "updated_at": null,
                "html_url": ""
            }],
            "reviews": [],
            "review_comments": [line(5, None, None), line(6, Some(5), Some("N6"))],
            "events": [],
            "review_threads": [{
                "remote_id": "test:rc:5",
                "root_comment_id": 5,
                "resolved": false,
                "outdated": false
            }]
        }))
        .unwrap();
        let subject = crate::SubjectKey::new(
            crate::RepoKey::github("acme/widgets").unwrap(),
            crate::ItemKind::PullRequest,
            7,
        );

        assert_eq!(
            discussion.comment_ref(&subject, "test:rc:5", CommentPlace::Line),
            None
        );
        assert_eq!(
            discussion.comment_ref(&subject, "test:ic:1", CommentPlace::Conversation),
            None
        );
        let reply = discussion
            .comment_ref(&subject, "test:rc:6", CommentPlace::Line)
            .expect("a row with its handle resolves");
        assert_eq!(reply.handle.as_str(), "N6");
        assert_eq!(reply.thread, None, "a thread without a handle is unknown");

        assert_eq!(
            discussion.row_ref(&subject, "test:rc:5", CommentPlace::Line),
            Some(RowRef::Unhandled)
        );
        assert_eq!(
            discussion.row_ref(&subject, "test:ic:1", CommentPlace::Conversation),
            Some(RowRef::Unhandled)
        );
        assert_eq!(
            discussion.row_ref(&subject, "test:rc:6", CommentPlace::Line),
            Some(RowRef::Handled(reply)),
            "a kept handle resolves"
        );
        assert_eq!(
            discussion.row_ref(&subject, "test:rc:7", CommentPlace::Line),
            None,
            "nothing has that id"
        );
        assert_eq!(
            discussion.row_ref(&subject, "test:ic:1", CommentPlace::Review),
            None,
            "nothing has that id there"
        );
    }
}
