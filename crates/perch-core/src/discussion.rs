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

/// Everything said on one pull request, as GitHub lists it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Discussion {
    /// The pull request's or issue's GraphQL node id, which its own
    /// reactions are read and left by. Empty on a row an older build kept.
    #[serde(default)]
    pub node_id: String,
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
    /// What was done to the pull request or issue, as GitHub's timeline
    /// lists it, with the opening the timeline has no line for.
    pub events: Vec<PullEvent>,
    /// What GitHub says of each review thread: resolved or not, outdated or
    /// not. Read by a query of its own, so a discussion whose lists came
    /// may have none, as one an older build kept has none.
    #[serde(default)]
    pub review_threads: Vec<ReviewThreadState>,
    /// Remote mutation targets keyed by the node identifiers carried by the view.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub comment_refs: std::collections::BTreeMap<String, crate::CommentRef>,
}

impl Discussion {
    /// Resolve a comment selected in this subject, including rows cached before
    /// adapters started persisting their mutation and thread identifiers.
    pub fn comment_ref(
        &self,
        subject: &crate::SubjectKey,
        node_id: &str,
        place: CommentPlace,
    ) -> Option<crate::CommentRef> {
        use crate::{CommentRef, DiscussionHandle};
        if node_id.is_empty() {
            return None;
        }
        let matches_place = |kind| {
            kind == place
                || matches!(
                    (kind, place),
                    (CommentPlace::FileComment, CommentPlace::Line)
                        | (CommentPlace::Line, CommentPlace::FileComment)
                )
        };
        let target = self.comment_refs.get(node_id).or_else(|| {
            self.comment_refs
                .values()
                .find(|c| c.comment_id.as_str() == node_id)
        });
        if let Some(target) = target {
            return (target.subject == *subject && matches_place(target.kind))
                .then(|| target.clone());
        }
        if self
            .comment_refs
            .values()
            .any(|target| &target.subject != subject)
        {
            return None;
        }
        // Old snapshots retain the native node string on each projected row.
        let node_id = node_id.strip_prefix("gh:node:").unwrap_or(node_id);
        let (native_id, root, kind) = match place {
            CommentPlace::IssueBody | CommentPlace::PullRequestBody if self.node_id == node_id => {
                let expected = match subject.kind {
                    crate::ItemKind::PullRequest => CommentPlace::PullRequestBody,
                    crate::ItemKind::Issue => CommentPlace::IssueBody,
                };
                if place != expected {
                    return None;
                }
                (None, None, place)
            }
            CommentPlace::Conversation => (
                Some(self.comments.iter().find(|c| c.node_id == node_id)?.id),
                None,
                place,
            ),
            CommentPlace::Review => (
                Some(self.reviews.iter().find(|c| c.node_id == node_id)?.id),
                None,
                place,
            ),
            CommentPlace::Line | CommentPlace::FileComment => {
                let c = self.review_comments.iter().find(|c| c.node_id == node_id)?;
                let kind = if c.line.or(c.original_line).is_some() {
                    CommentPlace::Line
                } else {
                    CommentPlace::FileComment
                };
                let roots = review_comment_roots(&self.review_comments);
                (Some(c.id), roots.get(&c.id).copied(), kind)
            }
            _ => return None,
        };
        let legacy_ref_id = |node: &str| -> Option<crate::RemoteId> {
            if node.is_empty() {
                None
            } else if node.contains(':') {
                Some(crate::RemoteId::new(node))
            } else {
                Some(crate::RemoteId::new(format!("gh:node:{node}")))
            }
        };
        let discussion = root.filter(|&id| id > 0).map(|root| {
            let thread = self
                .review_threads
                .iter()
                .find(|s| s.root_comment_id == root);
            DiscussionHandle {
                subject: subject.clone(),
                discussion_id: thread
                    .filter(|s| !s.node_id.is_empty())
                    .and_then(|s| legacy_ref_id(&s.node_id)),
                handle: thread
                    .filter(|s| !s.node_id.is_empty())
                    .map(|s| crate::RemoteHandle::new(&s.node_id)),
                root_comment_id: Some(root),
            }
        });
        Some(CommentRef {
            subject: subject.clone(),
            discussion,
            comment_id: legacy_ref_id(node_id)?,
            native_id: native_id.filter(|&n| n > 0),
            kind,
        })
    }

    /// The node ids of everything here a reaction can be left on: the
    /// body, each comment, and each review with a summary to react to.
    /// An id an older build did not keep is left out.
    pub fn reactable_ids(&self) -> Vec<String> {
        let reviews = self
            .reviews
            .iter()
            .filter(|r| !r.body.trim().is_empty())
            .map(|r| r.node_id.as_str());
        std::iter::once(self.node_id.as_str())
            .chain(self.comments.iter().map(|c| c.node_id.as_str()))
            .chain(reviews)
            .chain(self.review_comments.iter().map(|c| c.node_id.as_str()))
            .filter(|id| !id.is_empty())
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

    /// Where what has this node id is: the description, which this calls
    /// a pull request's (an issue's is the caller's to know), a review's
    /// summary, or a comment in the conversation or on a line. `None`
    /// for an empty id or one nothing here has.
    pub fn place_of(&self, node_id: &str) -> Option<CommentPlace> {
        if node_id.is_empty() {
            None
        } else if self.node_id == node_id {
            Some(CommentPlace::PullRequestBody)
        } else if self.reviews.iter().any(|r| r.node_id == node_id) {
            Some(CommentPlace::Review)
        } else if self.comments.iter().any(|c| c.node_id == node_id) {
            Some(CommentPlace::Conversation)
        } else if self.review_comments.iter().any(|c| c.node_id == node_id) {
            Some(CommentPlace::Line)
        } else {
            None
        }
    }

    /// Run `f` on everything here with this node id. Whether anything
    /// has it; an empty id names nothing.
    fn each_node(&mut self, node_id: &str, mut f: impl FnMut(NodeMut<'_>)) -> bool {
        if node_id.is_empty() {
            return false;
        }
        let mut found = false;
        let mut visit = |id: &str, node: NodeMut<'_>| {
            if id == node_id {
                f(node);
                found = true;
            }
        };
        visit(
            &self.node_id,
            NodeMut {
                body: &mut self.body,
                reactions: &mut self.reactions,
                viewer_can_update: &mut self.viewer_can_update,
                viewer_can_delete: None,
            },
        );
        for c in &mut self.comments {
            visit(
                &c.node_id,
                NodeMut {
                    body: &mut c.body,
                    reactions: &mut c.reactions,
                    viewer_can_update: &mut c.viewer_can_update,
                    viewer_can_delete: Some(&mut c.viewer_can_delete),
                },
            );
        }
        for r in &mut self.reviews {
            visit(
                &r.node_id,
                NodeMut {
                    body: &mut r.body,
                    reactions: &mut r.reactions,
                    viewer_can_update: &mut r.viewer_can_update,
                    viewer_can_delete: None,
                },
            );
        }
        for c in &mut self.review_comments {
            visit(
                &c.node_id,
                NodeMut {
                    body: &mut c.body,
                    reactions: &mut c.reactions,
                    viewer_can_update: &mut c.viewer_can_update,
                    viewer_can_delete: Some(&mut c.viewer_can_delete),
                },
            );
        }
        found
    }

    /// Everything here with its reactions, by node id, for the view to
    /// key on.
    pub fn reactions_by_id(&self) -> impl Iterator<Item = (&str, &Reactions)> {
        std::iter::once((self.node_id.as_str(), &self.reactions))
            .chain(
                self.comments
                    .iter()
                    .map(|c| (c.node_id.as_str(), &c.reactions)),
            )
            .chain(
                self.reviews
                    .iter()
                    .map(|r| (r.node_id.as_str(), &r.reactions)),
            )
            .chain(
                self.review_comments
                    .iter()
                    .map(|c| (c.node_id.as_str(), &c.reactions)),
            )
            .filter(|(id, _)| !id.is_empty())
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
    /// The thread's GraphQL id, which it is resolved by.
    pub node_id: String,
    pub root_comment_id: u64,
    pub resolved: bool,
    pub outdated: bool,
    /// Whether GitHub lets the reader resolve the thread and unresolve
    /// it. False on a row an older build kept, which did not ask.
    #[serde(default)]
    pub can_resolve: bool,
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
    /// The GraphQL node id, which reactions are read and left by. Empty on
    /// a row an older build kept.
    #[serde(default)]
    pub node_id: String,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub id: u64,
    /// The GraphQL node id, which reactions on the summary are read and
    /// left by. Empty on a row an older build kept.
    #[serde(default)]
    pub node_id: String,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewComment {
    pub id: u64,
    /// The GraphQL node id, which reactions are read and left by. Empty on
    /// a row an older build kept.
    #[serde(default)]
    pub node_id: String,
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
    /// `path:line`, with the original line standing in when the comment is
    /// on a line the head no longer has.
    pub fn location(&self) -> String {
        match self.line.or(self.original_line) {
            Some(line) => format!("{}:{line}", self.path),
            None => self.path.clone(),
        }
    }
}
