//! Repository search results.

use crate::items::SubjectKind;
use crate::model::SubjectState;
use crate::RepoKey;
use jiff::Timestamp;
/// One pull request or issue a search found, as a Browse row shows it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SearchHit {
    pub kind: SubjectKind,
    #[serde(alias = "repo_full_name")]
    pub repo: RepoKey,
    pub number: u64,
    pub title: String,
    /// `open` or `closed`.
    pub state: String,
    pub state_reason: Option<String>,
    pub draft: bool,
    pub merged: bool,
    pub author_login: String,
    pub author_avatar_url: String,
    #[serde(default)]
    pub created_at: Option<Timestamp>,
    pub updated_at: Timestamp,
    pub html_url: String,
}

impl SearchHit {
    pub fn is_open(&self) -> bool {
        self.state.eq_ignore_ascii_case("open")
    }

    /// The state glyph the row draws, as an item's would be.
    pub fn subject_state(&self) -> SubjectState {
        match self.kind {
            SubjectKind::PullRequest => {
                if self.merged {
                    SubjectState::PrMerged
                } else if !self.is_open() {
                    SubjectState::PrClosed
                } else if self.draft {
                    SubjectState::PrDraft
                } else {
                    SubjectState::PrOpen
                }
            }
            SubjectKind::Issue => {
                if self.is_open() {
                    SubjectState::IssueOpen
                } else if matches!(
                    self.state_reason.as_deref(),
                    Some("not_planned" | "duplicate")
                ) {
                    SubjectState::IssueNotPlanned
                } else {
                    SubjectState::IssueClosed
                }
            }
        }
    }

    /// Fold a fresher local snapshot of the same pull request or issue into
    /// this search result, returning whether any visible field changed.
    ///
    /// A search index can lag behind a merge, close, reopen, draft toggle, or
    /// title edit that Perch has already observed directly. Set `live` only
    /// when `subject` came from a direct mutation/fetch event so a snapshot
    /// without `updated_at` can still apply; cached item lists pass `false`.
    pub fn apply_subject(&mut self, subject: &crate::items::Subject, live: bool) -> bool {
        match subject {
            crate::items::Subject::PullRequest(pr) => self.apply_pull_request(pr, live),
            crate::items::Subject::Issue(issue) => self.apply_issue(issue),
        }
    }

    /// Fold a fresher pull request snapshot into this search result, returning
    /// whether any visible field changed.
    pub fn apply_pull_request(&mut self, pr: &crate::PullRequest, live: bool) -> bool {
        if self.repo != pr.repo || self.kind != SubjectKind::PullRequest || self.number != pr.number
        {
            return false;
        }
        // A merged pull request is terminal: never revert a merged hit to
        // un-merged, and always let a confirmed merge advance an un-merged hit.
        if self.merged && !pr.merged {
            return false;
        }
        let subject_at = pr.updated_at.or(pr.merged_at).or(pr.closed_at);
        let advances_merge = pr.merged && !self.merged;
        let fresh = match subject_at {
            Some(ts) => ts >= self.updated_at,
            None => live,
        };
        if !advances_merge && !fresh {
            return false;
        }
        let state = if pr.merged || !pr.is_open() {
            "closed"
        } else {
            "open"
        };
        let draft = if pr.merged || !pr.is_open() {
            false
        } else {
            pr.draft
        };
        let updated_at = subject_at.map_or(self.updated_at, |ts| self.updated_at.max(ts));
        let mut changed = false;
        if self.state != state {
            self.state = state.to_owned();
            changed = true;
        }
        if self.merged != pr.merged {
            self.merged = pr.merged;
            changed = true;
        }
        if self.draft != draft {
            self.draft = draft;
            changed = true;
        }
        if fresh && !pr.title.is_empty() && self.title != pr.title {
            self.title.clone_from(&pr.title);
            changed = true;
        }
        if self.updated_at != updated_at {
            self.updated_at = updated_at;
            changed = true;
        }
        changed
    }

    /// Fold a fresher issue snapshot into this search result, returning whether
    /// any visible field changed.
    pub fn apply_issue(&mut self, issue: &crate::Issue) -> bool {
        if self.repo != issue.repo || self.kind != SubjectKind::Issue || self.number != issue.number
        {
            return false;
        }
        if issue.updated_at < self.updated_at {
            return false;
        }
        let state = if issue.is_open() { "open" } else { "closed" };
        let state_reason = if issue.is_open() {
            None
        } else {
            issue.state_reason.clone()
        };
        let mut changed = false;
        if self.state != state {
            self.state = state.to_owned();
            changed = true;
        }
        if self.state_reason != state_reason {
            self.state_reason = state_reason;
            changed = true;
        }
        if !issue.title.is_empty() && self.title != issue.title {
            self.title.clone_from(&issue.title);
            changed = true;
        }
        if self.updated_at != issue.updated_at {
            self.updated_at = issue.updated_at;
            changed = true;
        }
        changed
    }

    /// Fold a notification thread's subject snapshot into this search result
    /// when it records a confirmed terminal merge or a newer close.
    pub fn apply_thread(&mut self, thread: &crate::Thread) -> bool {
        if !thread.is_about(&self.repo, self.kind, self.number) {
            return false;
        }
        let Some(snapshot) = thread.subject_snapshot.as_ref() else {
            return false;
        };
        match (self.kind, snapshot.state) {
            (SubjectKind::PullRequest, SubjectState::PrMerged) if !self.merged => {
                self.state = "closed".to_owned();
                self.merged = true;
                self.draft = false;
                if let Some(closed_at) = snapshot.closed_at {
                    self.updated_at = self.updated_at.max(closed_at);
                }
                true
            }
            (SubjectKind::PullRequest, SubjectState::PrClosed)
                if !self.merged
                    && self.is_open()
                    && snapshot.closed_at.is_some_and(|at| at >= self.updated_at) =>
            {
                self.state = "closed".to_owned();
                self.draft = false;
                if let Some(closed_at) = snapshot.closed_at {
                    self.updated_at = self.updated_at.max(closed_at);
                }
                true
            }
            (SubjectKind::Issue, SubjectState::IssueClosed | SubjectState::IssueNotPlanned)
                if self.is_open() && snapshot.closed_at.is_some_and(|at| at >= self.updated_at) =>
            {
                self.state = "closed".to_owned();
                self.state_reason = (snapshot.state == SubjectState::IssueNotPlanned)
                    .then(|| "not_planned".to_owned());
                if let Some(closed_at) = snapshot.closed_at {
                    self.updated_at = self.updated_at.max(closed_at);
                }
                true
            }
            _ => false,
        }
    }
}

/// One page of a search.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    /// Whether a next page has anything on it.
    pub more: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Issue, PullRequest, Reason, Repository, Subject, SubjectSnapshot, Thread};

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn pr_hit(updated_at: &str) -> SearchHit {
        SearchHit {
            kind: SubjectKind::PullRequest,
            repo: "slatedb/slatedb".parse().unwrap(),
            number: 2322,
            title: "Publish UniFFI shared libraries".into(),
            state: "open".into(),
            state_reason: None,
            draft: false,
            merged: false,
            author_login: "criccomini".into(),
            author_avatar_url: String::new(),
            created_at: None,
            updated_at: ts(updated_at),
            html_url: String::new(),
        }
    }

    fn pull(state: &str, merged: bool, updated_at: Option<&str>) -> PullRequest {
        PullRequest {
            number: 2322,
            title: "Publish UniFFI shared libraries".into(),
            html_url: String::new(),
            author_login: "criccomini".into(),
            author_account: None,
            author_avatar_url: String::new(),
            diff_refs: None,
            head_sha: "abc".into(),
            head_ref: "feat".into(),
            base_sha: "def".into(),
            base_ref: "main".into(),
            draft: false,
            merged,
            state: state.into(),
            additions: 1,
            deletions: 0,
            changed_files: 1,
            repo: "slatedb/slatedb".parse().unwrap(),
            head_repo: None,
            updated_at: updated_at.map(ts),
            review_requested: false,
            checks: None,
            review_decision: None,
            merged_at: None,
            merged_by: None,
            closed_at: None,
            requested_reviewers: Vec::new(),
            milestone: None,
            labels: Vec::new(),
            assignees: Vec::new(),
        }
    }

    #[test]
    fn merged_pull_request_advances_open_hit_and_never_reverts() {
        let mut hit = pr_hit("2026-12-07T20:14:00Z");
        let merged = pull("closed", true, Some("2026-12-07T20:14:25Z"));
        assert!(hit.apply_pull_request(&merged, false));
        assert_eq!(hit.subject_state(), SubjectState::PrMerged);
        assert_eq!(hit.state, "closed");
        assert!(hit.merged);
        assert!(!hit.draft);
        assert_eq!(hit.updated_at, ts("2026-12-07T20:14:25Z"));

        // Re-applying identical state is a no-op.
        assert!(!hit.apply_pull_request(&merged, false));

        // Even a stale or same-second un-merged snapshot cannot un-merge a merged hit.
        let open = pull("open", false, Some("2026-12-07T20:15:00Z"));
        assert!(!hit.apply_pull_request(&open, true));
        assert_eq!(hit.subject_state(), SubjectState::PrMerged);
    }

    #[test]
    fn stale_cached_pull_request_does_not_clobber_newer_search_hit() {
        let mut hit = pr_hit("2026-12-07T20:15:00Z");
        hit.state = "closed".into();
        let older_open = pull("open", false, Some("2026-12-07T20:10:00Z"));
        assert!(!hit.apply_pull_request(&older_open, false));
        assert_eq!(hit.subject_state(), SubjectState::PrClosed);
    }

    #[test]
    fn merged_pull_request_without_timestamp_still_advances_hit_without_clobbering_title() {
        let mut hit = pr_hit("2026-12-07T20:15:00Z");
        let mut merged = pull("closed", true, None);
        merged.title = "Older cached title".into();
        assert!(hit.apply_pull_request(&merged, false));
        assert_eq!(hit.subject_state(), SubjectState::PrMerged);
        assert_eq!(hit.title, "Publish UniFFI shared libraries");

        let mut hit = pr_hit("2026-12-07T20:15:00Z");
        let mut closed = pull("closed", false, None);
        closed.title = "Edited live title".into();
        assert!(!hit.apply_pull_request(&closed, false));
        assert!(hit.apply_pull_request(&closed, true));
        assert_eq!(hit.subject_state(), SubjectState::PrClosed);
        assert_eq!(hit.title, "Edited live title");
    }

    #[test]
    fn draft_reopen_and_issue_updates_follow_freshness() {
        let mut hit = pr_hit("2026-12-07T20:14:00Z");
        let mut draft = pull("open", false, Some("2026-12-07T20:14:00Z"));
        draft.draft = true;
        assert!(hit.apply_pull_request(&draft, false));
        assert_eq!(hit.subject_state(), SubjectState::PrDraft);

        let mut issue_hit = SearchHit {
            kind: SubjectKind::Issue,
            number: 2259,
            ..pr_hit("2026-12-07T20:00:00Z")
        };
        let issue = Issue {
            number: 2259,
            remote_id: None,
            handle: None,
            title: "Renamed issue".into(),
            body: String::new(),
            reactions: Default::default(),
            viewer_can_update: false,
            state: "closed".into(),
            state_reason: Some("not_planned".into()),
            author_login: "criccomini".into(),
            author_avatar_url: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            comments: 0,
            created_at: None,
            html_url: None,
            updated_at: ts("2026-12-07T20:10:00Z"),
            repo: "slatedb/slatedb".parse().unwrap(),
        };
        assert!(issue_hit.apply_issue(&issue));
        assert_eq!(issue_hit.subject_state(), SubjectState::IssueNotPlanned);
        assert_eq!(issue_hit.title, "Renamed issue");
    }

    #[test]
    fn merged_notification_snapshot_advances_open_hit() {
        let mut hit = pr_hit("2026-12-07T20:14:00Z");
        let thread = Thread {
            id: "1".into(),
            forge: None,
            unread: false,
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason: Reason::Author,
            updated_at: ts("2026-12-07T20:14:00Z"),
            last_read_at: None,
            subject: Subject {
                title: hit.title.clone(),
                kind: crate::SubjectKind::PullRequest,
                url: Some("https://api.github.com/repos/slatedb/slatedb/pulls/2322".into()),
                latest_comment_url: None,
            },
            repository: Repository {
                key: "slatedb/slatedb".parse().unwrap(),
                owner_avatar_url: String::new(),
            },
            subject_snapshot: Some(SubjectSnapshot {
                author_login: "criccomini".into(),
                author_account: None,
                author_avatar_url: String::new(),
                state: SubjectState::PrMerged,
                churn: None,
                review_requested: false,
                participants: None,
                closed_at: Some(ts("2026-12-07T20:14:25Z")),
                closed_by: None,
                at: ts("2026-12-07T20:14:00Z"),
            }),
            run_snapshot: None,
            snoozed_until: None,
            check_verdict: None,
        };
        assert!(hit.apply_thread(&thread));
        assert_eq!(hit.subject_state(), SubjectState::PrMerged);
        assert_eq!(hit.updated_at, ts("2026-12-07T20:14:25Z"));
        assert!(!hit.apply_thread(&thread));
    }
}
