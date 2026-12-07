pub use perch_core::model::*;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// GitHub notifications only contain server state. Local reminders and snapshots
/// are restored from the cache after decoding.
#[derive(Deserialize)]
pub struct NotificationPayload {
    id: String,
    unread: bool,
    reason: Reason,
    updated_at: Timestamp,
    last_read_at: Option<Timestamp>,
    subject: Subject,
    repository: RepositoryPayload,
}

#[derive(Deserialize)]
struct RepositoryPayload {
    full_name: String,
    #[serde(default)]
    owner: Option<UserPayload>,
}

impl RepositoryPayload {
    fn into_repository(self, host: &str) -> Result<Repository, perch_core::RepoKeyError> {
        Ok(Repository {
            key: crate::wire::repo_key(host, &self.full_name)?,
            owner_avatar_url: self.owner.map(|owner| owner.avatar_url).unwrap_or_default(),
        })
    }
}

impl NotificationPayload {
    pub fn into_thread(self, host: &str) -> Result<Thread, perch_core::RepoKeyError> {
        let thread = self;
        let repository = thread.repository.into_repository(host)?;
        let check_verdict = if thread.subject.kind == crate::model::SubjectKind::CheckSuite {
            crate::wire::workflow_runs::announced_verdict(&thread.subject.title)
        } else {
            None
        };
        Ok(Thread {
            id: thread.id,
            forge: None,
            unread: thread.unread,
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason: thread.reason,
            updated_at: thread.updated_at,
            last_read_at: thread.last_read_at,
            subject: thread.subject,
            check_verdict,
            repository,
            subject_snapshot: None,
            run_snapshot: None,
            snoozed_until: None,
        })
    }
}

/// Whether a face is a GitHub App's, which GitHub draws as a rounded
/// square rather than a circle: a bot's avatar is served from under `/in/`.
pub fn is_app_avatar(url: &str) -> bool {
    url.contains("githubusercontent.com/in/")
}
/// A user as GitHub nests one. Public because a workflow run carries its
/// actor and the run is stored as it came.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPayload {
    pub name: Option<String>,
    #[serde(default)]
    pub login: String,
    #[serde(default)]
    pub avatar_url: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::workflow_runs::{wants_run, WorkflowRunQuery};

    #[test]
    fn a_run_wants_looking_for_until_one_is_found_after_the_latest_activity() {
        let mut t = thread_with_url(None);
        t.subject.kind = SubjectKind::CheckSuite;
        t.subject.title = "CI workflow run failed for main branch".into();
        assert!(wants_run(&t));

        // A run found for this revision of the thread settles it.
        t.run_snapshot = Some(RunSnapshot {
            html_url: "https://github.com/a/b/actions/runs/1".into(),
            at: t.updated_at,
        });
        assert!(!wants_run(&t));

        // A re-run moves the thread on, and is a new attempt to find.
        t.updated_at = "2026-09-18T18:00:00Z".parse().unwrap();
        t.subject.title = "CI workflow run, Attempt #2 failed for main branch".into();
        assert!(wants_run(&t));

        // A title that names no run is nothing to look for.
        t.run_snapshot = None;
        t.subject.title = "Something else entirely".into();
        assert!(!wants_run(&t));

        // Only a workflow run notification has a run.
        t.subject.title = "CI workflow run failed for main branch".into();
        t.subject.kind = SubjectKind::Issue;
        assert!(!wants_run(&t));
    }

    #[test]
    fn a_workflow_run_notification_names_the_run_to_look_up() {
        let mut t = thread_with_url(None);
        t.subject.kind = SubjectKind::CheckSuite;
        t.subject.title = "Hourly DST workflow run failed for main branch".into();
        assert_eq!(
            WorkflowRunQuery::from_thread(&t),
            Some(WorkflowRunQuery {
                repo: perch_core::RepoKey::github("a/b").unwrap(),
                workflow: "Hourly DST".into(),
                branch: "main".into(),
                at: t.updated_at,
            })
        );

        // A title that names no run is left alone rather than guessed at.
        t.subject.title = "Something else entirely".into();
        assert_eq!(WorkflowRunQuery::from_thread(&t), None);
    }

    #[test]
    fn full_thread_payload_deserializes() {
        let json = r#"{
            "id": "123",
            "unread": true,
            "reason": "mention",
            "updated_at": "2026-09-17T18:00:00Z",
            "last_read_at": null,
            "subject": {
                "title": "RFC 0035 - incremental compaction",
                "type": "PullRequest",
                "url": "https://api.github.com/repos/slatedb/slatedb/pulls/2091",
                "latest_comment_url": null
            },
            "repository": {
                "full_name": "slatedb/slatedb",
                "owner": { "avatar_url": "https://avatars.githubusercontent.com/u/1" }
            }
        }"#;
        let t: Thread = serde_json::from_str::<NotificationPayload>(json)
            .unwrap()
            .into_thread(perch_core::GITHUB_COM)
            .unwrap();
        assert!(!t.local_unread);
        assert_eq!(t.restored_at, None);
        assert_eq!(t.reason, Reason::Mention);
        assert_eq!(t.subject.kind, SubjectKind::PullRequest);
        assert_eq!(t.number_hint(), Some(2091));
        assert_eq!(
            t.repository.owner_avatar_url,
            "https://avatars.githubusercontent.com/u/1"
        );

        // What Perch keeps of its own on a thread comes back from the
        // cache with it.
        let mut cached = t;
        cached.local_unread = true;
        let restored_at: Timestamp = "2026-09-17T19:00:00Z".parse().unwrap();
        cached.restored_at = Some(restored_at);
        let round_tripped: Thread =
            serde_json::from_str(&serde_json::to_string(&cached).unwrap()).unwrap();
        assert!(round_tripped.local_unread);
        assert_eq!(round_tripped.restored_at, Some(restored_at));
    }
    #[test]
    fn repository_avatar_round_trips_through_both_shapes() {
        // GitHub's shape.
        let from_api: Repository = serde_json::from_str::<RepositoryPayload>(
            r#"{"full_name":"a/b","owner":{"avatar_url":"https://avatars/9"}}"#,
        )
        .unwrap()
        .into_repository(perch_core::GITHUB_COM)
        .unwrap();
        assert_eq!(from_api.owner_avatar_url, "https://avatars/9");

        // Our own shape, as written to the cache.
        let json = serde_json::to_string(&from_api).unwrap();
        let round_tripped: Repository = serde_json::from_str(&json).unwrap();
        assert_eq!(round_tripped, from_api);
    }
    fn thread_with_url(url: Option<&str>) -> Thread {
        Thread {
            id: "1".into(),
            forge: None,
            unread: true,
            local_unread: false,
            local_read: false,
            restored_at: None,
            pinned_at: None,
            reason: Reason::Subscribed,
            updated_at: "2026-09-17T18:00:00Z".parse().unwrap(),
            last_read_at: None,
            subject: Subject {
                title: "t".into(),
                kind: SubjectKind::Issue,
                url: url.map(String::from),
                latest_comment_url: None,
            },
            check_verdict: None,
            repository: Repository {
                key: perch_core::RepoKey::github("a/b").unwrap(),
                owner_avatar_url: String::new(),
            },
            subject_snapshot: None,
            run_snapshot: None,
            snoozed_until: None,
        }
    }
}
