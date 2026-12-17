//! A discussion's GraphQL nodes. The description, each comment and each
//! review with a summary are nodes GitHub reads reactions and the reader's
//! rights on in one query, and they are named there by node id, which is the
//! row's handle. This is GitHub's alone: everything outside the adapter names
//! a row by its `RemoteId`.

use perch_core::{Discussion, Reactions, RemoteHandle};

/// The node ids of everything here a reaction can be queried for in
/// GraphQL: the body, each comment, and each review with a summary.
pub fn reactable_ids(discussion: &Discussion) -> Vec<String> {
    fn node(h: &Option<RemoteHandle>) -> Option<&str> {
        h.as_ref()
            .map(RemoteHandle::as_str)
            .filter(|s| !s.is_empty())
    }
    let reviews = discussion
        .reviews
        .iter()
        .filter(|r| !r.body.trim().is_empty())
        .filter_map(|r| node(&r.handle));
    node(&discussion.handle)
        .into_iter()
        .chain(discussion.comments.iter().filter_map(|c| node(&c.handle)))
        .chain(reviews)
        .chain(
            discussion
                .review_comments
                .iter()
                .filter_map(|c| node(&c.handle)),
        )
        .map(str::to_owned)
        .collect()
}

/// Apply fetched reactions and permissions to every matching node in a single
/// O(N) pass instead of scanning the entire discussion once per node ID.
pub fn apply_all<T>(
    discussion: &mut Discussion,
    by_id: &std::collections::HashMap<String, T>,
    mut apply: impl FnMut(&T, &mut Reactions, &mut bool, Option<&mut bool>),
) {
    if by_id.is_empty() {
        return;
    }
    if let Some(id) = discussion
        .handle
        .as_ref()
        .map(|h| h.as_str())
        .filter(|s| !s.is_empty())
    {
        if let Some(node) = by_id.get(id) {
            apply(
                node,
                &mut discussion.reactions,
                &mut discussion.viewer_can_update,
                None,
            );
        }
    }
    for c in &mut discussion.comments {
        if let Some(id) = c
            .handle
            .as_ref()
            .map(|h| h.as_str())
            .filter(|s| !s.is_empty())
        {
            if let Some(node) = by_id.get(id) {
                apply(
                    node,
                    &mut c.reactions,
                    &mut c.viewer_can_update,
                    Some(&mut c.viewer_can_delete),
                );
            }
        }
    }
    for r in &mut discussion.reviews {
        if let Some(id) = r
            .handle
            .as_ref()
            .map(|h| h.as_str())
            .filter(|s| !s.is_empty())
        {
            if let Some(node) = by_id.get(id) {
                apply(node, &mut r.reactions, &mut r.viewer_can_update, None);
            }
        }
    }
    for c in &mut discussion.review_comments {
        if let Some(id) = c
            .handle
            .as_ref()
            .map(|h| h.as_str())
            .filter(|s| !s.is_empty())
        {
            if let Some(node) = by_id.get(id) {
                apply(
                    node,
                    &mut c.reactions,
                    &mut c.viewer_can_update,
                    Some(&mut c.viewer_can_delete),
                );
            }
        }
    }
}

#[cfg(test)]
/// Put the reactions read for a node on whatever here has that node id.
/// Whether anything did. An empty id names nothing, not the entries an
/// older build kept without one.
pub fn set_reactions(discussion: &mut Discussion, node_id: &str, reactions: &Reactions) -> bool {
    each_node(discussion, node_id, |n| *n.reactions = reactions.clone())
}

#[cfg(test)]
#[allow(dead_code)]
/// Mark whether the reader may delete the comment with this node id, in
/// the conversation or on a line. An empty id names nothing.
pub fn set_deletable(discussion: &mut Discussion, node_id: &str, deletable: bool) {
    each_node(discussion, node_id, |n| {
        if let Some(d) = n.viewer_can_delete {
            *d = deletable;
        }
    });
}

#[cfg(test)]
/// Mark whether the reader may edit what has this node id: the
/// description, a comment in the conversation or on a line, or a review's
/// summary. An empty id names nothing.
pub fn set_updatable(discussion: &mut Discussion, node_id: &str, updatable: bool) {
    each_node(discussion, node_id, |n| *n.viewer_can_update = updatable);
}

#[cfg(test)]
/// What a read changes on one node of a discussion, borrowed.
struct NodeMut<'a> {
    reactions: &'a mut Reactions,
    viewer_can_update: &'a mut bool,
    /// `None` for the description and a review, which are never deleted.
    #[allow(dead_code)]
    viewer_can_delete: Option<&'a mut bool>,
}

#[cfg(test)]
fn is_node(handle: &Option<RemoteHandle>, node_id: &str) -> bool {
    handle.as_ref().is_some_and(|h| h.as_str() == node_id)
}

#[cfg(test)]
/// Run `f` on everything here whose handle is this node id.
fn each_node(discussion: &mut Discussion, node_id: &str, mut f: impl FnMut(NodeMut<'_>)) -> bool {
    if node_id.is_empty() {
        return false;
    }
    let mut found = false;
    if is_node(&discussion.handle, node_id) {
        f(NodeMut {
            reactions: &mut discussion.reactions,
            viewer_can_update: &mut discussion.viewer_can_update,
            viewer_can_delete: None,
        });
        found = true;
    }
    for c in &mut discussion.comments {
        if is_node(&c.handle, node_id) {
            f(NodeMut {
                reactions: &mut c.reactions,
                viewer_can_update: &mut c.viewer_can_update,
                viewer_can_delete: Some(&mut c.viewer_can_delete),
            });
            found = true;
        }
    }
    for r in &mut discussion.reviews {
        if is_node(&r.handle, node_id) {
            f(NodeMut {
                reactions: &mut r.reactions,
                viewer_can_update: &mut r.viewer_can_update,
                viewer_can_delete: None,
            });
            found = true;
        }
    }
    for c in &mut discussion.review_comments {
        if is_node(&c.handle, node_id) {
            f(NodeMut {
                reactions: &mut c.reactions,
                viewer_can_update: &mut c.viewer_can_update,
                viewer_can_delete: Some(&mut c.viewer_can_delete),
            });
            found = true;
        }
    }
    found
}
