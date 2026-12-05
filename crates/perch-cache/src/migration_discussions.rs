//! Discussions and issues an older build kept before every row carried a
//! `RemoteId`. Rows are matched by `RemoteId` alone, so a row read without one
//! could be neither shown with its reactions nor edited, deleted or reacted to.
//! Reading such a blob gives each row the id the forge that wrote it gives that
//! row today. This is migration code: it is the one place outside the forge
//! crates that knows their id formats, and only for rows they wrote before ids
//! existed. Nothing here writes to the cache, but a caller that stores what it
//! read keeps the ids, which are the ones the next fetch gives anyway.

use perch_core::discussion::Discussion;
use perch_core::items::Issue;
use perch_core::{RemoteHandle, RemoteId};

/// A GitLab or Bitbucket row named itself by its handle, which is its id.
/// Anything else an older build kept came from GitHub.
fn non_github(handle: &Option<RemoteHandle>) -> Option<&str> {
    handle
        .as_ref()
        .map(RemoteHandle::as_str)
        .filter(|h| h.starts_with("gl:") || h.starts_with("bb:"))
}

/// The id a comment, review or line comment kept without one gets: its
/// handle on GitLab and Bitbucket, else GitHub's `prefix` and the row's
/// database number. A GitHub row with no number is named by its node, as
/// GitHub's reads name it then. A build that showed a comment it had just
/// posted kept the receipt's id as the handle, `gh:node:` and the node or
/// `gh:rest:` and the number, which says which already. `None` for a row
/// with neither.
fn row_id(handle: &Option<RemoteHandle>, prefix: &str, id: u64) -> Option<RemoteId> {
    if let Some(handle) = non_github(handle) {
        return Some(RemoteId::new(handle));
    }
    if id > 0 {
        return Some(RemoteId::new(format!("gh:{prefix}:{id}")));
    }
    let handle = handle
        .as_ref()
        .map(RemoteHandle::as_str)
        .filter(|h| !h.is_empty())?;
    Some(if let Some(number) = handle.strip_prefix("gh:rest:") {
        RemoteId::new(format!("gh:{prefix}:{number}"))
    } else if handle.starts_with("gh:node:") {
        RemoteId::new(handle)
    } else {
        RemoteId::new(format!("gh:node:{handle}"))
    })
}

/// The id a thread kept without one gets: its handle on GitLab and
/// Bitbucket, else its first line comment's, by number. GitHub names a
/// thread by its root's number alone, so one with no root number gets
/// `None`, as it does on a fresh read.
fn thread_id(handle: &Option<RemoteHandle>, root_comment_id: u64) -> Option<RemoteId> {
    match non_github(handle) {
        Some(handle) => Some(RemoteId::new(handle)),
        None => (root_comment_id > 0).then(|| RemoteId::new(format!("gh:rc:{root_comment_id}"))),
    }
}

/// Give every row of `discussion` that has no `RemoteId` the one its forge
/// gives it now: the description, each conversation comment, review, line
/// comment and thread.
pub(crate) fn backfill(discussion: &mut Discussion) {
    if discussion.remote_id.is_none() {
        discussion.remote_id = match non_github(&discussion.handle) {
            Some(handle) => Some(RemoteId::new(handle)),
            // GitHub names the description only alongside its node.
            None => discussion
                .handle
                .as_ref()
                .filter(|h| !h.is_empty())
                .map(|_| RemoteId::new("gh:body")),
        };
    }
    for c in &mut discussion.comments {
        if c.remote_id.is_none() {
            c.remote_id = row_id(&c.handle, "ic", c.id);
        }
    }
    for r in &mut discussion.reviews {
        if r.remote_id.is_none() {
            r.remote_id = row_id(&r.handle, "rev", r.id);
        }
    }
    for c in &mut discussion.review_comments {
        if c.remote_id.is_none() {
            c.remote_id = row_id(&c.handle, "rc", c.id);
        }
    }
    for s in &mut discussion.review_threads {
        if s.remote_id.is_some() {
            continue;
        }
        let gitlab_discussion = s
            .handle
            .as_ref()
            .is_some_and(|h| h.as_str().starts_with("gl:disc:"));
        // A GitLab thread is named by its first note, not by its discussion.
        s.remote_id = if gitlab_discussion {
            (s.root_comment_id > 0).then(|| RemoteId::new(format!("gl:note:{}", s.root_comment_id)))
        } else {
            thread_id(&s.handle, s.root_comment_id)
        };
    }
}

/// Give the line comments and threads of a discussion kept before schema 21,
/// which GitHub alone wrote and which named them by number alone, the
/// handles GitHub's REST API takes them by, and a reply to their threads,
/// so upgrading shows their threads before the first fetch. Runs only on
/// those blobs, as schema 21 ingests them.
pub(crate) fn backfill_pre_v21_handles(discussion: &mut Discussion) {
    for c in &mut discussion.review_comments {
        let id = c.id;
        if id == 0 {
            continue;
        }
        let rest = || Some(RemoteHandle::new(format!("gh:rc:{id}")));
        if c.handle.is_none() {
            c.handle = rest();
        }
        if c.reply_handle.is_none() {
            c.reply_handle = rest();
        }
    }
    for s in &mut discussion.review_threads {
        if s.handle.is_none() && s.root_comment_id > 0 {
            s.handle = Some(RemoteHandle::new(format!("gh:rc:{}", s.root_comment_id)));
        }
    }
}

/// Give an issue kept without a `RemoteId` its description's id: GitLab's
/// issue id, which is also its handle, or GitHub's description id beside
/// its node. Schema 47 moved the node an older build kept as `node_id` into
/// the handle, so the handle says which.
pub(crate) fn backfill_issue(issue: &mut Issue) {
    if issue.remote_id.is_some() {
        return;
    }
    let Some(handle) = issue.handle.as_ref().filter(|h| !h.is_empty()) else {
        return;
    };
    issue.remote_id = Some(if handle.as_str().starts_with("gl:issue:") {
        RemoteId::new(handle.as_str())
    } else {
        RemoteId::new("gh:body")
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_github() -> Discussion {
        serde_json::from_value(serde_json::json!({
            "node_id": "PR_kwDO1",
            "opened_at": "2026-09-16T10:00:00Z",
            "body": "PR description",
            "comments": [{
                "id": 101, "node_id": "IC_kwDO101", "user": "alice", "user_avatar_url": "",
                "body": "Issue comment", "created_at": "2026-09-16T11:00:00Z",
                "updated_at": null, "html_url": ""
            }],
            "reviews": [{
                "id": 201, "node_id": "PRR_kwDO201", "user": "bob", "user_avatar_url": "",
                "state": "COMMENTED", "body": "Review summary",
                "submitted_at": "2026-09-16T11:30:00Z", "html_url": ""
            }],
            "review_comments": [{
                "id": 301, "node_id": "PRRC_kwDO301", "pull_request_review_id": 201,
                "in_reply_to_id": null, "user": "bob", "user_avatar_url": "",
                "body": "Inline comment", "path": "src/lib.rs", "line": 12, "original_line": 12,
                "start_line": null, "original_start_line": null, "diff_hunk": "",
                "side": "right", "start_side": null, "commit_id": "abc123",
                "original_commit_id": "abc123", "created_at": "2026-09-16T11:31:00Z",
                "updated_at": null, "html_url": ""
            }],
            "events": [],
            "review_threads": [{
                "node_id": "PRRT_kwDO301", "root_comment_id": 301,
                "resolved": false, "outdated": false, "can_resolve": true
            }]
        }))
        .unwrap()
    }

    fn ids(d: &Discussion) -> Vec<Option<&str>> {
        std::iter::once(d.remote_id.as_ref())
            .chain(d.comments.iter().map(|c| c.remote_id.as_ref()))
            .chain(d.reviews.iter().map(|r| r.remote_id.as_ref()))
            .chain(d.review_comments.iter().map(|c| c.remote_id.as_ref()))
            .chain(d.review_threads.iter().map(|s| s.remote_id.as_ref()))
            .map(|id| id.map(RemoteId::as_str))
            .collect()
    }

    #[test]
    fn a_github_discussion_kept_without_ids_gets_the_ones_github_gives() {
        let mut d = legacy_github();
        backfill(&mut d);
        assert_eq!(
            ids(&d),
            [
                Some("gh:body"),
                Some("gh:ic:101"),
                Some("gh:rev:201"),
                Some("gh:rc:301"),
                Some("gh:rc:301"),
            ]
        );
        // The handles are left as they were.
        assert_eq!(d.comments[0].handle, Some(RemoteHandle::new("IC_kwDO101")));
        let subject = perch_core::SubjectKey::new(
            perch_core::RepoKey::github("acme/widgets").unwrap(),
            perch_core::ItemKind::PullRequest,
            7,
        );
        let line = d
            .comment_ref(&subject, "gh:rc:301", perch_core::CommentPlace::Line)
            .expect("a kept line comment resolves by its id");
        assert_eq!(line.handle.as_str(), "PRRC_kwDO301");
        assert_eq!(line.thread.unwrap().handle.as_str(), "PRRT_kwDO301");
    }

    #[test]
    fn a_github_row_kept_without_a_number_is_named_as_github_names_it() {
        let mut d = legacy_github();
        // A row with a node and no number, as GitHub names it.
        d.comments[0].id = 0;
        // Rows a build put in after posting, with the receipt's id as the
        // handle.
        d.reviews[0].id = 0;
        d.reviews[0].handle = Some(RemoteHandle::new("gh:node:PRR_kwDO201"));
        d.review_comments[0].id = 0;
        d.review_comments[0].handle = Some(RemoteHandle::new("gh:rest:301"));
        // A thread is named by its root's number alone.
        d.review_threads[0].root_comment_id = 0;
        let mut bare = d.comments[0].clone();
        bare.handle = None;
        d.comments.push(bare);
        backfill(&mut d);
        assert_eq!(
            ids(&d),
            [
                Some("gh:body"),
                Some("gh:node:IC_kwDO101"),
                None,
                Some("gh:node:PRR_kwDO201"),
                Some("gh:rc:301"),
                None,
            ]
        );
    }

    #[test]
    fn kept_ids_are_left_alone_and_a_description_without_a_node_gets_none() {
        let mut d = legacy_github();
        d.handle = None;
        d.comments[0].remote_id = Some(RemoteId::new("gh:node:IC_kwDO101"));
        backfill(&mut d);
        assert_eq!(d.remote_id, None);
        assert_eq!(
            d.comments[0].remote_id,
            Some(RemoteId::new("gh:node:IC_kwDO101"))
        );
    }

    #[test]
    fn gitlab_and_bitbucket_rows_are_named_by_their_handles() {
        let mut d = legacy_github();
        d.handle = Some(RemoteHandle::new("gl:mr:7"));
        d.comments[0].handle = Some(RemoteHandle::new("gl:note:101"));
        d.review_comments[0].handle = Some(RemoteHandle::new("bb:comment:301"));
        d.review_threads[0].handle = Some(RemoteHandle::new("gl:disc:abc"));
        backfill(&mut d);
        assert_eq!(
            ids(&d),
            [
                Some("gl:mr:7"),
                Some("gl:note:101"),
                Some("gh:rev:201"),
                Some("bb:comment:301"),
                Some("gl:note:301"),
            ]
        );
    }

    #[test]
    fn a_discussion_kept_before_schema_21_is_replied_to_over_rest() {
        let mut d = legacy_github();
        d.review_comments[0].handle = None;
        d.review_threads.clear();
        backfill_pre_v21_handles(&mut d);
        let c = &d.review_comments[0];
        assert_eq!(c.handle, Some(RemoteHandle::new("gh:rc:301")));
        assert_eq!(c.reply_handle, Some(RemoteHandle::new("gh:rc:301")));

        // A handle the row was kept with stays.
        let mut d = legacy_github();
        backfill_pre_v21_handles(&mut d);
        assert_eq!(
            d.review_comments[0].handle,
            Some(RemoteHandle::new("PRRC_kwDO301"))
        );
    }

    #[test]
    fn an_issue_kept_without_an_id_gets_its_descriptions() {
        let mut github: perch_core::items::Issue = serde_json::from_value(serde_json::json!({
            "number": 5, "title": "t", "state": "open", "handle": "I_kwDO5",
            "updated_at": "2026-09-16T10:00:00Z", "repo": "github.com/acme/widgets"
        }))
        .unwrap();
        backfill_issue(&mut github);
        assert_eq!(github.remote_id, Some(RemoteId::new("gh:body")));
        assert_eq!(github.handle, Some(RemoteHandle::new("I_kwDO5")));

        let mut gitlab = github.clone();
        gitlab.remote_id = None;
        gitlab.handle = Some(RemoteHandle::new("gl:issue:5"));
        backfill_issue(&mut gitlab);
        assert_eq!(gitlab.remote_id, Some(RemoteId::new("gl:issue:5")));
        assert_eq!(gitlab.handle, Some(RemoteHandle::new("gl:issue:5")));

        let mut bare = github.clone();
        bare.remote_id = None;
        bare.handle = None;
        backfill_issue(&mut bare);
        assert_eq!((bare.remote_id, bare.handle), (None, None));
    }
}
