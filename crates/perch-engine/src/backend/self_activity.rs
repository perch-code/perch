//! Detecting notification updates caused only by the reader's own comments
//! or reviews so Perch does not mark them unread, jump them to the top of the
//! inbox, or offer to refresh the open pane for a comment the reader just wrote.

use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use perch_core::{AccountIdentity, CommentKind, Discussion, Reason, SubjectKey, Thread};

/// How long after the reader posts a comment or review GitHub's notification
/// `updated_at` may trail the comment's `created_at`. GitHub typically stamps
/// the thread ~20s later; 120s matches `NOTIFIED_SLACK`.
const SELF_ACTIVITY_AFTER_SLACK: jiff::SignedDuration = jiff::SignedDuration::from_secs(120);
/// Tolerance for small local-vs-server clock skew when a bare create receipt
/// falls back to `Timestamp::now()`.
const SELF_ACTIVITY_BEFORE_SLACK: jiff::SignedDuration = jiff::SignedDuration::from_secs(15);
/// Keep in-memory self-posted activity bounded over long-running sessions.
const SELF_ACTIVITY_RETENTION: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);
const MAX_SELF_POSTED_PER_SUBJECT: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum SelfActivityTarget {
    Conversation(u64),
    Inline(u64),
    Review(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SelfPostedEntry {
    pub(super) target: Option<SelfActivityTarget>,
    pub(super) at: Timestamp,
    pub(super) is_review: bool,
    recorded_at: Timestamp,
}

#[derive(Debug, Default)]
pub(super) struct SelfPostedStore {
    by_subject: HashMap<SubjectKey, Vec<SelfPostedEntry>>,
}

impl SelfPostedStore {
    pub(super) fn record(
        &mut self,
        subject: &SubjectKey,
        target: Option<SelfActivityTarget>,
        at: Timestamp,
        is_review: bool,
    ) {
        let now = Timestamp::now();
        let cutoff = now
            .checked_sub(SELF_ACTIVITY_RETENTION)
            .unwrap_or(Timestamp::UNIX_EPOCH);
        self.by_subject.retain(|_, entries| {
            entries.retain(|entry| entry.recorded_at >= cutoff);
            !entries.is_empty()
        });
        let entries = self.by_subject.entry(subject.clone()).or_default();
        if entries
            .iter()
            .any(|e| e.target == target && e.at == at && e.is_review == is_review)
        {
            return;
        }
        entries.push(SelfPostedEntry {
            target,
            at,
            is_review,
            recorded_at: now,
        });
        if entries.len() > MAX_SELF_POSTED_PER_SUBJECT {
            let excess = entries.len() - MAX_SELF_POSTED_PER_SUBJECT;
            entries.drain(..excess);
        }
    }

    pub(super) fn entries(&self, subject: &SubjectKey) -> Option<&[SelfPostedEntry]> {
        self.by_subject.get(subject).map(Vec::as_slice)
    }
}

/// Extract the concrete comment/review target and timestamp from a forge
/// comment creation response.
pub(super) fn target_from_posted(
    posted: &perch_forge::PostedComment,
) -> (Option<SelfActivityTarget>, Timestamp) {
    match &posted.data {
        Some(perch_forge::PostedCommentData::Conversation(comment)) => {
            return (
                Some(SelfActivityTarget::Conversation(comment.id)),
                comment.created_at,
            );
        }
        Some(perch_forge::PostedCommentData::Inline(comment)) => {
            return (
                Some(SelfActivityTarget::Inline(comment.id)),
                comment.created_at,
            );
        }
        None => {}
    }
    let raw = posted.target.id.as_str();
    let target = if let Some(id) = raw.strip_prefix("gh:ic:").and_then(|s| s.parse().ok()) {
        Some(SelfActivityTarget::Conversation(id))
    } else if let Some(id) = raw.strip_prefix("gh:rc:").and_then(|s| s.parse().ok()) {
        Some(SelfActivityTarget::Inline(id))
    } else if let Some(id) = raw.strip_prefix("gh:rev:").and_then(|s| s.parse().ok()) {
        Some(SelfActivityTarget::Review(id))
    } else if let Ok(id) = raw.parse::<u64>() {
        match posted.target.kind {
            CommentKind::Conversation => Some(SelfActivityTarget::Conversation(id)),
            CommentKind::Line | CommentKind::FileComment => Some(SelfActivityTarget::Inline(id)),
            CommentKind::Review => Some(SelfActivityTarget::Review(id)),
            _ => None,
        }
    } else {
        None
    };
    (target, Timestamp::now())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LatestCommentTarget {
    /// An issue or PR conversation comment (`/issues/comments/{id}`).
    Conversation(u64),
    /// A PR inline or file review comment (`/pulls/comments/{id}`).
    Inline(u64),
    /// A PR review (`/pulls/{number}/reviews/{id}`).
    Review(u64),
    /// The subject resource itself (e.g. `/issues/{n}` or `/pulls/{n}`),
    /// carrying no specific comment id.
    Subject,
    /// Any other URL (e.g. commit or release) treated conservatively as not
    /// matching a self-comment.
    Other,
}

/// Parse GitHub's `subject.latest_comment_url` into a concrete target when it
/// points to a comment, review, or the subject itself.
pub(super) fn parse_latest_comment_url(
    url: &str,
    subject_url: Option<&str>,
) -> LatestCommentTarget {
    fn clean(raw: &str) -> &str {
        raw.split(['?', '#'])
            .next()
            .unwrap_or(raw)
            .trim_end_matches('/')
    }
    let path = clean(url);
    let mut parts = path.rsplit('/');
    let Some(last) = parts.next() else {
        return LatestCommentTarget::Other;
    };
    let Some(prev) = parts.next() else {
        return LatestCommentTarget::Other;
    };
    if let Ok(id) = last.parse::<u64>() {
        if prev == "comments" {
            match parts.next() {
                Some("issues") => return LatestCommentTarget::Conversation(id),
                Some("pulls") => return LatestCommentTarget::Inline(id),
                _ => {}
            }
        } else if prev == "reviews"
            && parts.next().and_then(|n| n.parse::<u64>().ok()).is_some()
            && parts.next() == Some("pulls")
        {
            return LatestCommentTarget::Review(id);
        }
    }
    if subject_url.is_some_and(|s| clean(s).eq_ignore_ascii_case(path)) {
        return LatestCommentTarget::Subject;
    }
    LatestCommentTarget::Other
}

pub(super) fn within_self_slack(posted_at: Timestamp, thread_updated_at: Timestamp) -> bool {
    let earliest = posted_at
        .checked_sub(SELF_ACTIVITY_BEFORE_SLACK)
        .unwrap_or(Timestamp::MIN);
    let latest = posted_at
        .checked_add(SELF_ACTIVITY_AFTER_SLACK)
        .unwrap_or(Timestamp::MAX);
    thread_updated_at >= earliest && thread_updated_at <= latest
}

/// Whether `thread`'s current revision reflects only the reader's own comment
/// or review.
///
/// `prev_meta` holds `(prev_reason, prev_latest_comment_url)` from the
/// previous snapshot of the thread, if any. `cached_discussion` is only
/// invoked when a concrete `latest_comment_url` is not already in
/// `self_posted` and `viewer` is known.
pub(super) fn matches_self_activity(
    thread: &Thread,
    prev_meta: Option<&(Reason, Option<String>)>,
    self_posted: Option<&[SelfPostedEntry]>,
    viewer: Option<&AccountIdentity>,
    cached_discussion: impl FnOnce() -> Option<Discussion>,
) -> bool {
    if thread.subject_identity().is_none() {
        return false;
    }
    // Never suppress when the thread escalated to a new reason pointing to
    // someone else's action (review request, assignment, mention, state change).
    if let Some((prev_reason, _)) = prev_meta {
        if thread.reason != *prev_reason
            && matches!(
                thread.reason,
                Reason::ReviewRequested
                    | Reason::Assign
                    | Reason::Mention
                    | Reason::TeamMention
                    | Reason::StateChange
                    | Reason::CiActivity
                    | Reason::SecurityAlert
            )
        {
            return false;
        }
    }

    let parsed = thread
        .subject
        .latest_comment_url
        .as_deref()
        .map(|url| parse_latest_comment_url(url, thread.subject.url.as_deref()));

    match parsed {
        Some(
            LatestCommentTarget::Conversation(id)
            | LatestCommentTarget::Inline(id)
            | LatestCommentTarget::Review(id),
        ) => {
            let target = match parsed {
                Some(LatestCommentTarget::Conversation(_)) => SelfActivityTarget::Conversation(id),
                Some(LatestCommentTarget::Inline(_)) => SelfActivityTarget::Inline(id),
                Some(LatestCommentTarget::Review(_)) => SelfActivityTarget::Review(id),
                _ => unreachable!(),
            };
            if self_posted.is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry.target == Some(target) && within_self_slack(entry.at, thread.updated_at)
                })
            }) {
                return true;
            }
            // A body-less PR review (e.g. an approval) can leave
            // `latest_comment_url` pointing at the previous, already-read
            // comment while bumping `updated_at`.
            if prev_meta.is_some_and(|(_, prev_url)| {
                prev_url.as_deref() == thread.subject.latest_comment_url.as_deref()
            }) && self_posted.is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.is_review && within_self_slack(entry.at, thread.updated_at))
            }) {
                return true;
            }
            let Some(viewer) = viewer else {
                return false;
            };
            let Some(discussion) = cached_discussion() else {
                return false;
            };
            discussion_has_viewer_target(&discussion, target, viewer, thread.updated_at)
        }
        None | Some(LatestCommentTarget::Subject) => {
            if prev_meta.is_none()
                && matches!(
                    thread.reason,
                    Reason::ReviewRequested
                        | Reason::Assign
                        | Reason::Mention
                        | Reason::TeamMention
                        | Reason::StateChange
                        | Reason::CiActivity
                        | Reason::SecurityAlert
                )
            {
                return false;
            }
            self_posted.is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| within_self_slack(entry.at, thread.updated_at))
            })
        }
        Some(LatestCommentTarget::Other) => false,
    }
}

fn discussion_has_viewer_target(
    discussion: &Discussion,
    target: SelfActivityTarget,
    viewer: &AccountIdentity,
    thread_updated_at: Timestamp,
) -> bool {
    match target {
        SelfActivityTarget::Conversation(id) => discussion.comments.iter().any(|comment| {
            comment.id == id
                && viewer.matches_author(&comment.user, None)
                && within_self_slack(comment.created_at, thread_updated_at)
        }),
        SelfActivityTarget::Inline(id) => discussion.review_comments.iter().any(|comment| {
            comment.id == id
                && viewer.matches_author(&comment.user, None)
                && within_self_slack(comment.created_at, thread_updated_at)
        }),
        SelfActivityTarget::Review(id) => discussion.reviews.iter().any(|review| {
            review.id == id
                && viewer.matches_author(&review.user, None)
                && review
                    .submitted_at
                    .is_some_and(|at| within_self_slack(at, thread_updated_at))
        }),
    }
}

/// Keep self-commented threads from leapfrogging rows that sat above them
/// before the poll. Rows not in `hold_ids` keep their exact polled order;
/// each held thread is only moved down (never up) so it sits after the last
/// surviving row that preceded it in `prev_order`.
pub(super) fn preserve_self_comment_positions(
    threads: &mut Vec<Thread>,
    prev_order: &[String],
    hold_ids: &HashSet<String>,
) {
    if hold_ids.is_empty() || prev_order.is_empty() || threads.len() <= 1 {
        return;
    }
    let prev_pos: HashMap<&str, usize> = prev_order
        .iter()
        .enumerate()
        .map(|(idx, id)| (id.as_str(), idx))
        .collect();
    let mut moving_ids = HashSet::new();
    for (polled_idx, thread) in threads.iter().enumerate() {
        if !hold_ids.contains(&thread.id) {
            continue;
        }
        let Some(&old_idx) = prev_pos.get(thread.id.as_str()) else {
            continue;
        };
        let moved_above_prior_predecessor = threads[polled_idx + 1..].iter().any(|later| {
            prev_pos
                .get(later.id.as_str())
                .is_some_and(|&later_old_idx| later_old_idx < old_idx)
        });
        if moved_above_prior_predecessor {
            moving_ids.insert(thread.id.clone());
        }
    }
    if moving_ids.is_empty() {
        return;
    }
    let mut kept = Vec::with_capacity(threads.len());
    let mut held = Vec::new();
    for thread in threads.drain(..) {
        if moving_ids.contains(&thread.id) {
            held.push(thread);
        } else {
            kept.push(thread);
        }
    }
    held.sort_by_key(|t| prev_pos.get(t.id.as_str()).copied().unwrap_or(usize::MAX));
    for thread in held {
        let Some(&old_idx) = prev_pos.get(thread.id.as_str()) else {
            kept.push(thread);
            continue;
        };
        let insert_at = kept
            .iter()
            .enumerate()
            .rev()
            .find(|(_, row)| {
                prev_pos
                    .get(row.id.as_str())
                    .is_some_and(|&row_old_idx| row_old_idx < old_idx)
            })
            .map_or(0, |(idx, _)| idx + 1);
        kept.insert(insert_at, thread);
    }
    *threads = kept;
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::{IssueComment, Repository, Review, ReviewComment, Side, Subject, SubjectKind};

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn thread(id: &str, updated_at: &str, latest_comment_url: Option<&str>) -> Thread {
        Thread {
            id: id.into(),
            forge: None,
            unread: true,
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason: Reason::Comment,
            updated_at: ts(updated_at),
            last_read_at: None,
            subject: Subject {
                title: format!("thread {id}"),
                kind: SubjectKind::PullRequest,
                url: Some(format!("https://api.github.com/repos/a/b/pulls/{id}")),
                latest_comment_url: latest_comment_url.map(String::from),
            },
            repository: Repository {
                key: "a/b".parse().unwrap(),
                owner_avatar_url: String::new(),
            },
            subject_snapshot: None,
            run_snapshot: None,
            snoozed_until: None,
            check_verdict: None,
        }
    }

    #[test]
    fn parses_github_and_enterprise_latest_comment_urls() {
        let pr_url = Some("https://api.github.com/repos/a/b/pulls/7");
        assert_eq!(
            parse_latest_comment_url(
                "https://api.github.com/repos/a/b/issues/comments/123",
                pr_url
            ),
            LatestCommentTarget::Conversation(123)
        );
        assert_eq!(
            parse_latest_comment_url(
                "https://ghe.example/api/v3/repos/a/b/pulls/comments/456/",
                pr_url
            ),
            LatestCommentTarget::Inline(456)
        );
        assert_eq!(
            parse_latest_comment_url(
                "https://api.github.com/repos/a/b/pulls/7/reviews/789?foo=bar",
                pr_url
            ),
            LatestCommentTarget::Review(789)
        );
        assert_eq!(
            parse_latest_comment_url("https://api.github.com/repos/a/b/pulls/7", pr_url),
            LatestCommentTarget::Subject
        );
        assert_eq!(
            parse_latest_comment_url("https://api.github.com/repos/a/b/commits/abc123", pr_url),
            LatestCommentTarget::Other
        );
    }

    #[test]
    fn matches_self_posted_comment_and_rejects_other_or_later_activity() {
        let posted = [SelfPostedEntry {
            target: Some(SelfActivityTarget::Conversation(500)),
            at: ts("2026-09-18T10:00:00Z"),
            is_review: false,
            recorded_at: ts("2026-09-18T10:00:00Z"),
        }];
        let own = thread(
            "7",
            "2026-09-18T10:00:20Z",
            Some("https://api.github.com/repos/a/b/issues/comments/500"),
        );
        assert!(matches_self_activity(
            &own,
            None,
            Some(&posted),
            None,
            || None
        ));

        // Someone else's comment seconds later has a different comment id.
        let theirs = thread(
            "7",
            "2026-09-18T10:00:25Z",
            Some("https://api.github.com/repos/a/b/issues/comments/501"),
        );
        assert!(!matches_self_activity(
            &theirs,
            None,
            Some(&posted),
            None,
            || None
        ));

        // Much later activity (e.g. a merge leaving latest_comment_url on our
        // old comment) is outside the self-activity slack window.
        let much_later = thread(
            "7",
            "2026-09-18T11:00:00Z",
            Some("https://api.github.com/repos/a/b/issues/comments/500"),
        );
        assert!(!matches_self_activity(
            &much_later,
            None,
            Some(&posted),
            None,
            || None
        ));

        // Reason escalation (e.g. review requested or assigned) is never suppressed.
        let mut escalated = own;
        escalated.reason = Reason::ReviewRequested;
        assert!(!matches_self_activity(
            &escalated,
            Some(&(Reason::Comment, None)),
            Some(&posted),
            None,
            || None
        ));
    }

    #[test]
    fn matches_viewer_authored_comment_in_cached_discussion_after_restart() {
        let viewer = AccountIdentity::Login("chris".into());
        let discussion = Discussion {
            comments: vec![IssueComment {
                id: 500,
                remote_id: None,
                handle: None,
                user: "Chris".into(),
                user_avatar_url: String::new(),
                body: "Looks good".into(),
                created_at: ts("2026-09-18T10:00:00Z"),
                updated_at: None,
                html_url: String::new(),
                reactions: Default::default(),
                viewer_can_delete: false,
                viewer_can_update: false,
            }],
            reviews: vec![Review {
                id: 700,
                remote_id: None,
                handle: None,
                user: "chris".into(),
                user_avatar_url: String::new(),
                body: "LGTM".into(),
                state: "APPROVED".into(),
                submitted_at: Some(ts("2026-09-18T10:05:00Z")),
                html_url: String::new(),
                reactions: Default::default(),
                viewer_can_update: false,
            }],
            review_comments: vec![ReviewComment {
                id: 600,
                remote_id: None,
                handle: None,
                reply_handle: None,
                pull_request_review_id: Some(700),
                in_reply_to_id: None,
                user: "alice".into(),
                user_avatar_url: String::new(),
                body: "Nit".into(),
                path: "src/lib.rs".into(),
                line: Some(10),
                original_line: Some(10),
                start_line: None,
                original_start_line: None,
                diff_hunk: String::new(),
                side: Side::Right,
                start_side: None,
                commit_id: String::new(),
                original_commit_id: String::new(),
                created_at: ts("2026-09-18T10:02:00Z"),
                updated_at: None,
                html_url: String::new(),
                reactions: Default::default(),
                viewer_can_delete: false,
                viewer_can_update: false,
            }],
            ..Discussion::default()
        };

        let own_comment = thread(
            "7",
            "2026-09-18T10:00:20Z",
            Some("https://api.github.com/repos/a/b/issues/comments/500"),
        );
        assert!(matches_self_activity(
            &own_comment,
            None,
            None,
            Some(&viewer),
            || Some(discussion.clone())
        ));

        let own_review = thread(
            "7",
            "2026-09-18T10:05:15Z",
            Some("https://api.github.com/repos/a/b/pulls/7/reviews/700"),
        );
        assert!(matches_self_activity(
            &own_review,
            None,
            None,
            Some(&viewer),
            || Some(discussion.clone())
        ));

        let alice_inline = thread(
            "7",
            "2026-09-18T10:02:15Z",
            Some("https://api.github.com/repos/a/b/pulls/comments/600"),
        );
        assert!(!matches_self_activity(
            &alice_inline,
            None,
            None,
            Some(&viewer),
            || Some(discussion)
        ));
    }

    #[test]
    fn preserve_self_comment_positions_prevents_leapfrogging_prior_rows() {
        let prev: Vec<String> = ["a", "b", "c", "d"].into_iter().map(String::from).collect();
        fn ids(rows: &[Thread]) -> Vec<&str> {
            rows.iter().map(|t| t.id.as_str()).collect()
        }

        // Self-commented `c` bumped to top returns to after `b`.
        let mut rows = vec![
            thread("c", "2026-09-18T12:05:00Z", None),
            thread("a", "2026-09-18T12:00:00Z", None),
            thread("b", "2026-09-18T11:00:00Z", None),
            thread("d", "2026-09-18T10:00:00Z", None),
        ];
        preserve_self_comment_positions(&mut rows, &prev, &HashSet::from(["c".to_string()]));
        assert_eq!(ids(&rows), ["a", "b", "c", "d"]);

        // A genuinely new row `n` at top stays above everything, while `c` stays after `b`.
        let mut with_new = vec![
            thread("n", "2026-09-18T12:10:00Z", None),
            thread("c", "2026-09-18T12:05:00Z", None),
            thread("a", "2026-09-18T12:00:00Z", None),
            thread("b", "2026-09-18T11:00:00Z", None),
            thread("d", "2026-09-18T10:00:00Z", None),
        ];
        preserve_self_comment_positions(&mut with_new, &prev, &HashSet::from(["c".to_string()]));
        assert_eq!(ids(&with_new), ["n", "a", "b", "c", "d"]);

        // Top row `a` does not jump ahead of brand-new `n`.
        let mut top_held = vec![
            thread("n", "2026-09-18T12:10:00Z", None),
            thread("a", "2026-09-18T12:05:00Z", None),
            thread("b", "2026-09-18T11:00:00Z", None),
        ];
        preserve_self_comment_positions(&mut top_held, &prev, &HashSet::from(["a".to_string()]));
        assert_eq!(ids(&top_held), ["n", "a", "b"]);
    }
}
