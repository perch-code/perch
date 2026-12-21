//! Pull-request merge state and mutations, and closing an issue, against
//! a scripted local server.

use perch_forge_github::{
    CheckKind, CheckRunState, CheckState, CommitMessage, Error, GitHub, IssueCloseReason,
    MergeMethod, MergeState, MergeableState, RepositoryPermission, ReviewDecision,
};

use crate::support::rest::{spawn, Response};

pub(super) const OVERVIEW: &str = r#"{
  "data": {
    "repository": {
      "merge_commit_allowed": true,
      "squash_merge_allowed": true,
      "rebase_merge_allowed": false,
      "viewer_permission": "ADMIN",
      "pull_request": {
        "head_sha": "abc123",
        "mergeable": "MERGEABLE",
        "merge_state": "BLOCKED",
        "review_decision": "REVIEW_REQUIRED",
        "viewer_can_merge_as_admin": true,
        "squash_title": "Merge support (#42)",
        "squash_body": "Adds a merge box.",
        "merge_title": "Merge pull request #42 from a/feature",
        "merge_body": "Merge support",
        "status_check_rollup": {
          "state": "FAILURE",
          "contexts": { "nodes": [
            {
              "__typename": "CheckRun",
              "name": "check",
              "status": "COMPLETED",
              "conclusion": "SUCCESS",
              "details_url": "https://github.com/a/b/actions/runs/1/job/1",
              "started_at": "2026-09-20T08:00:00Z",
              "completed_at": "2026-09-20T08:02:00Z",
              "check_suite": { "workflow_run": {
                "event": "pull_request", "workflow": { "name": "PR Checks" }
              }}
            },
            {
              "__typename": "CheckRun",
              "name": "check",
              "status": "COMPLETED",
              "conclusion": "FAILURE",
              "details_url": "https://github.com/a/b/actions/runs/2/job/2",
              "started_at": "2026-09-20T09:00:00Z",
              "completed_at": "2026-09-20T09:04:00Z",
              "check_suite": { "workflow_run": {
                "event": "pull_request", "workflow": { "name": "PR Checks" }
              }}
            },
            {
              "__typename": "CheckRun",
              "name": "clippy",
              "status": "IN_PROGRESS",
              "conclusion": null,
              "details_url": "https://github.com/a/b/actions/runs/2/job/3",
              "started_at": "2026-09-20T09:00:00Z",
              "completed_at": null,
              "check_suite": { "workflow_run": {
                "event": "pull_request", "workflow": { "name": "PR Checks" }
              }}
            },
            {
              "__typename": "StatusContext",
              "context": "license/cla",
              "state": "SUCCESS",
              "description": "Contributor License Agreement is signed.",
              "target_url": "https://cla.example/status/1"
            },
            null
          ]}
        }
      }
    }
  }
}"#;

fn overview_page(
    head_sha: &str,
    state: &str,
    has_next_page: bool,
    end_cursor: Option<&str>,
    nodes: Vec<serde_json::Value>,
) -> String {
    serde_json::json!({
        "data": {
            "repository": {
                "merge_commit_allowed": true,
                "squash_merge_allowed": true,
                "rebase_merge_allowed": false,
                "viewer_permission": "ADMIN",
                "pull_request": {
                    "head_sha": head_sha,
                    "mergeable": "MERGEABLE",
                    "merge_state": "BLOCKED",
                    "review_decision": "REVIEW_REQUIRED",
                    "viewer_can_merge_as_admin": true,
                    "status_check_rollup": {
                        "state": state,
                        "contexts": {
                            "page_info": {
                                "has_next_page": has_next_page,
                                "end_cursor": end_cursor,
                            },
                            "nodes": nodes,
                        },
                    },
                },
            },
        },
    })
    .to_string()
}

fn check_run(
    name: &str,
    conclusion: &str,
    details_url: &str,
    started_at: &str,
) -> serde_json::Value {
    serde_json::json!({
        "__typename": "CheckRun",
        "name": name,
        "status": "COMPLETED",
        "conclusion": conclusion,
        "details_url": details_url,
        "started_at": started_at,
        "completed_at": started_at,
        "check_suite": { "workflow_run": {
            "event": "pull_request",
            "workflow": { "name": "PR Checks" },
        }},
    })
}

#[tokio::test]
async fn overview_combines_merge_permissions_and_deduplicated_status_rollup() {
    let (base, requests) = spawn(vec![Response::new("200 OK", OVERVIEW)]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let overview = github.fetch_pull_request_overview(&repo, 42).await.unwrap();

    assert_eq!(overview.head_sha, "abc123");
    assert_eq!(overview.mergeable, MergeableState::Mergeable);
    assert_eq!(overview.merge_state, MergeState::Blocked);
    assert_eq!(
        overview.review_decision,
        Some(ReviewDecision::ReviewRequested)
    );
    assert!(overview.viewer_can_merge_as_admin);
    assert_eq!(
        overview.viewer_permission,
        Some(RepositoryPermission::Admin)
    );
    assert!(overview.allowed_merge_methods.merge);
    assert!(overview.allowed_merge_methods.squash);
    assert!(!overview.allowed_merge_methods.rebase);
    assert_eq!(
        overview.commit_message(MergeMethod::Squash),
        Some(&CommitMessage {
            title: "Merge support (#42)".into(),
            body: "Adds a merge box.".into(),
        })
    );
    assert_eq!(
        overview
            .commit_message(MergeMethod::Merge)
            .map(|m| m.title.as_str()),
        Some("Merge pull request #42 from a/feature")
    );
    assert_eq!(overview.commit_message(MergeMethod::Rebase), None);
    assert_eq!(
        overview.checks.state,
        CheckState::Failing {
            workflow: "PR Checks".into()
        }
    );
    assert_eq!(overview.checks.runs.len(), 3, "the older retry is replaced");
    let check = overview
        .checks
        .runs
        .iter()
        .find(|check| check.name == "check")
        .unwrap();
    assert_eq!(check.state, CheckRunState::Failure);
    assert_eq!(check.kind, CheckKind::CheckRun);
    assert_eq!(check.event.as_deref(), Some("pull_request"));
    assert_eq!(
        check.url.as_deref(),
        Some("https://github.com/a/b/actions/runs/2/job/2")
    );
    let status = overview
        .checks
        .runs
        .iter()
        .find(|check| check.name == "license/cla")
        .unwrap();
    assert_eq!(status.kind, CheckKind::StatusContext);
    assert_eq!(status.state, CheckRunState::Success);

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/graphql");
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(body["variables"]["owner"], "a");
    assert_eq!(body["variables"]["name"], "b");
    assert_eq!(body["variables"]["number"], 42);
    assert!(body["variables"]["contextsCursor"].is_null());
    let query = body["query"].as_str().unwrap();
    assert!(query.contains("statusCheckRollup"));
    assert!(query.contains("pageInfo"));
    assert!(query.contains("after: $contextsCursor"));
    assert!(query.contains("viewerCanMergeAsAdmin"));
    assert!(query.contains("autoMergeAllowed"));
    assert!(query.contains("autoMergeRequest"));
}

#[tokio::test]
async fn overview_reads_repository_and_pull_request_auto_merge_state() {
    let disallowed = serde_json::json!({
        "data": {
            "repository": {
                "merge_commit_allowed": true,
                "squash_merge_allowed": true,
                "rebase_merge_allowed": false,
                "auto_merge_allowed": false,
                "viewer_permission": "WRITE",
                "pull_request": {
                    "head_sha": "abc123",
                    "mergeable": "MERGEABLE",
                    "merge_state": "BLOCKED",
                    "auto_merge_request": null,
                },
            },
        },
    })
    .to_string();
    let queued = serde_json::json!({
        "data": {
            "repository": {
                "merge_commit_allowed": true,
                "squash_merge_allowed": true,
                "rebase_merge_allowed": false,
                "auto_merge_allowed": true,
                "viewer_permission": "WRITE",
                "pull_request": {
                    "head_sha": "abc123",
                    "mergeable": "MERGEABLE",
                    "merge_state": "BLOCKED",
                    "auto_merge_request": { "enabledAt": "2026-09-20T10:00:00Z" },
                },
            },
        },
    })
    .to_string();
    let (base, _) = spawn(vec![
        Response::new("200 OK", disallowed),
        Response::new("200 OK", queued),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let first = github.fetch_pull_request_overview(&repo, 42).await.unwrap();
    assert_eq!(first.auto_merge_allowed, Some(false));
    assert!(!first.allows_auto_merge());
    assert!(!first.auto_merge_enabled);

    let second = github.fetch_pull_request_overview(&repo, 42).await.unwrap();
    assert_eq!(second.auto_merge_allowed, Some(true));
    assert!(second.allows_auto_merge());
    assert!(second.auto_merge_enabled);
}

#[tokio::test]
async fn overview_drains_context_pages_and_deduplicates_retries_across_them() {
    let first = overview_page(
        "abc123",
        "PENDING",
        true,
        Some("cursor-100"),
        vec![check_run(
            "check",
            "SUCCESS",
            "https://github.com/a/b/actions/runs/1/job/1",
            "2026-09-20T08:00:00Z",
        )],
    );
    let second = overview_page(
        "abc123",
        "FAILURE",
        false,
        None,
        vec![
            check_run(
                "check",
                "FAILURE",
                "https://github.com/a/b/actions/runs/2/job/2",
                "2026-09-20T09:00:00Z",
            ),
            serde_json::json!({
                "__typename": "StatusContext",
                "context": "license/cla",
                "state": "SUCCESS",
                "description": "Contributor License Agreement is signed.",
                "target_url": "https://cla.example/status/1",
            }),
        ],
    );
    let (base, requests) = spawn(vec![
        Response::new("200 OK", first),
        Response::new("200 OK", second),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let overview = github.fetch_pull_request_overview(&repo, 42).await.unwrap();

    assert_eq!(overview.head_sha, "abc123");
    assert_eq!(
        overview.checks.state,
        CheckState::Failing {
            workflow: "PR Checks".into()
        }
    );
    assert_eq!(overview.checks.runs.len(), 2);
    let check = overview
        .checks
        .runs
        .iter()
        .find(|check| check.name == "check")
        .unwrap();
    assert_eq!(check.state, CheckRunState::Failure);
    assert_eq!(
        check.url.as_deref(),
        Some("https://github.com/a/b/actions/runs/2/job/2")
    );
    assert_eq!(overview.checks.url.as_deref(), check.url.as_deref());

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let first: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    let second: serde_json::Value = serde_json::from_str(&requests[1].body).unwrap();
    assert!(first["variables"]["contextsCursor"].is_null());
    assert_eq!(second["variables"]["contextsCursor"], "cursor-100");
}

#[tokio::test]
async fn overview_rejects_a_head_change_between_context_pages() {
    let first = overview_page(
        "abc123",
        "PENDING",
        true,
        Some("cursor-100"),
        vec![check_run(
            "check",
            "SUCCESS",
            "https://github.com/a/b/actions/runs/1/job/1",
            "2026-09-20T08:00:00Z",
        )],
    );
    let second = overview_page(
        "def456",
        "SUCCESS",
        false,
        None,
        vec![check_run(
            "clippy",
            "SUCCESS",
            "https://github.com/a/b/actions/runs/2/job/2",
            "2026-09-20T09:00:00Z",
        )],
    );
    let (base, requests) = spawn(vec![
        Response::new("200 OK", first),
        Response::new("200 OK", second),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    assert!(matches!(
        github.fetch_pull_request_overview(&repo, 42).await,
        Err(Error::Decode(message)) if message.contains("head changed")
            && message.contains("abc123") && message.contains("def456")
    ));
    assert_eq!(requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn merge_methods_put_the_confirmed_head_sha_on_the_guarded_endpoint() {
    let responses = (0..3)
        .map(|_| {
            Response::new(
                "200 OK",
                r#"{"sha":"merged123","merged":true,"message":"Pull Request successfully merged"}"#,
            )
        })
        .collect();
    let (base, requests) = spawn(responses);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    for method in [MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase] {
        let result = github
            .merge_pull_request(&repo, 42, "abc123", method, None)
            .await
            .unwrap();
        assert!(result.merged);
        assert_eq!(result.sha.as_deref(), Some("merged123"));
    }

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for (request, method) in requests.iter().zip(["merge", "squash", "rebase"]) {
        assert_eq!(request.method, "PUT");
        assert_eq!(request.path, "/repos/a/b/pulls/42/merge");
        let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body["sha"], "abc123");
        assert_eq!(body["merge_method"], method);
        assert!(body.get("commit_title").is_none());
        assert!(body.get("commit_message").is_none());
    }
}

#[tokio::test]
async fn an_edited_commit_message_goes_with_the_merge() {
    let (base, requests) = spawn(vec![Response::new(
        "200 OK",
        r#"{"sha":"merged123","merged":true,"message":"Pull Request successfully merged"}"#,
    )]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();
    let message = CommitMessage {
        title: "Add a merge box (#42)".into(),
        body: String::new(),
    };

    github
        .merge_pull_request(&repo, 42, "abc123", MergeMethod::Squash, Some(&message))
        .await
        .unwrap();

    let requests = requests.lock().unwrap();
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(body["merge_method"], "squash");
    assert_eq!(body["commit_title"], "Add a merge box (#42)");
    assert_eq!(body["commit_message"], "");
}

#[tokio::test]
async fn stale_head_conflicts_remain_distinct_github_errors() {
    let (base, _) = spawn(vec![Response::new(
        "409 Conflict",
        r#"{"message":"Head branch was modified"}"#,
    )]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    assert!(matches!(
        github.merge_pull_request(&repo, 42, "old", MergeMethod::Squash, None).await,
        Err(Error::Status { status: 409, body }) if body.contains("Head branch was modified")
    ));
}

#[tokio::test]
async fn graphql_errors_are_not_mistaken_for_empty_overviews() {
    let (base, _) = spawn(vec![Response::new(
        "200 OK",
        r#"{"errors":[{"message":"Resource not accessible by personal access token"}]}"#,
    )]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    assert!(matches!(
        github.fetch_pull_request_overview(&repo, 42).await,
        Err(Error::Graphql(message)) if message.contains("Resource not accessible")
    ));
}

#[tokio::test]
async fn closing_patches_the_pull_request_closed_and_reads_back_its_state() {
    let (base, requests) = spawn(vec![Response::new(
        "200 OK",
        r#"{"number":42,"state":"closed","merged":false,"closed_at":"2026-09-25T10:00:00Z",
            "head":{"sha":"abc123","ref":"feature","repo":{"full_name":"a/b"}},
            "base":{"sha":"base","ref":"main","repo":{"full_name":"a/b"}}}"#,
    )]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let closed = github.close_pull_request(&repo, 42).await.unwrap();
    assert_eq!(closed.state, "closed");
    assert!(!closed.is_open());
    assert!(!closed.merged);

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "PATCH");
    assert_eq!(requests[0].path, "/repos/a/b/pulls/42");
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(body, serde_json::json!({ "state": "closed" }));
}

#[tokio::test]
async fn reopening_patches_the_pull_request_open() {
    let (base, requests) = spawn(vec![Response::new(
        "200 OK",
        r#"{"number":42,"state":"open","merged":false,
            "head":{"sha":"abc123","ref":"feature","repo":{"full_name":"a/b"}},
            "base":{"sha":"base","ref":"main","repo":{"full_name":"a/b"}}}"#,
    )]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let reopened = github.reopen_pull_request(&repo, 42).await.unwrap();
    assert!(reopened.is_open());

    let requests = requests.lock().unwrap();
    assert_eq!(requests[0].method, "PATCH");
    assert_eq!(requests[0].path, "/repos/a/b/pulls/42");
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(body, serde_json::json!({ "state": "open" }));
}

#[tokio::test]
async fn reopening_an_issue_patches_it_open() {
    let (base, requests) = spawn(vec![Response::new(
        "200 OK",
        r#"{"number":7,"title":"Fence","state":"open","state_reason":"reopened",
            "user":{"login":"rohan"},"updated_at":"2026-09-25T10:00:00Z"}"#,
    )]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let reopened = github.reopen_issue(&repo, 7).await.unwrap();
    assert!(reopened.is_open());
    assert_eq!(reopened.repo.path(), "a/b");

    let requests = requests.lock().unwrap();
    assert_eq!(requests[0].method, "PATCH");
    assert_eq!(requests[0].path, "/repos/a/b/issues/7");
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(body, serde_json::json!({ "state": "open" }));
}

#[tokio::test]
async fn marking_ready_asks_for_the_id_then_names_it_in_the_mutation() {
    let (base, requests) = spawn(vec![
        Response::new(
            "200 OK",
            r#"{"data":{"repository":{"pullRequest":{"id":"PR_kw1","isDraft":true}}}}"#,
        ),
        Response::new(
            "200 OK",
            r#"{"data":{"markPullRequestReadyForReview":{"pullRequest":{"isDraft":false}}}}"#,
        ),
        Response::new(
            "200 OK",
            r#"{"data":{"repository":{"pullRequest":{"id":"PR_kw1","isDraft":false}}}}"#,
        ),
        Response::new(
            "200 OK",
            r#"{"data":{"convertPullRequestToDraft":{"pullRequest":{"isDraft":true}}}}"#,
        ),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    assert!(!github
        .set_pull_request_draft(&repo, 42, false)
        .await
        .unwrap());
    assert!(github
        .set_pull_request_draft(&repo, 42, true)
        .await
        .unwrap());

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests
        .iter()
        .all(|r| r.method == "POST" && r.path == "/graphql"));
    let asked =
        |i: usize| -> serde_json::Value { serde_json::from_str(&requests[i].body).unwrap() };
    let lookup = asked(0);
    assert_eq!(lookup["variables"]["owner"], "a");
    assert_eq!(lookup["variables"]["name"], "b");
    assert_eq!(lookup["variables"]["number"], 42);
    let ready = asked(1);
    let query = ready["query"].as_str().unwrap();
    assert!(query.starts_with("mutation("), "{query}");
    assert!(
        query.contains("markPullRequestReadyForReview(input: {pullRequestId: $pull})"),
        "{query}"
    );
    assert_eq!(ready["variables"]["pull"], "PR_kw1");
    let to_draft = asked(3);
    assert!(to_draft["query"]
        .as_str()
        .unwrap()
        .contains("convertPullRequestToDraft("));
    assert_eq!(to_draft["variables"]["pull"], "PR_kw1");
}

#[tokio::test]
async fn a_pull_request_already_as_asked_is_not_changed() {
    let (base, requests) = spawn(vec![Response::new(
        "200 OK",
        r#"{"data":{"repository":{"pullRequest":{"id":"PR_kw1","isDraft":true}}}}"#,
    )]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    assert!(github
        .set_pull_request_draft(&repo, 42, true)
        .await
        .unwrap());
    assert_eq!(requests.lock().unwrap().len(), 1, "no mutation");
}

#[tokio::test]
async fn a_draft_change_github_refuses_is_an_error() {
    let (base, _) = spawn(vec![
        Response::new(
            "200 OK",
            r#"{"data":{"repository":{"pullRequest":{"id":"PR_kw1","isDraft":false}}}}"#,
        ),
        Response::new(
            "200 OK",
            r#"{"data":{"convertPullRequestToDraft":null},"errors":[{"message":"Resource not accessible by integration"}]}"#,
        ),
        Response::new("200 OK", r#"{"data":{"repository":{"pullRequest":null}}}"#),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let refused = github
        .set_pull_request_draft(&repo, 42, true)
        .await
        .unwrap_err();
    assert!(
        matches!(&refused, Error::Graphql(message) if message.contains("not accessible")),
        "{refused:?}"
    );
    let missing = github
        .set_pull_request_draft(&repo, 43, true)
        .await
        .unwrap_err();
    assert!(matches!(missing, Error::Decode(_)), "{missing:?}");
}

#[tokio::test]
async fn closing_an_issue_patches_it_closed_with_the_reason() {
    let (base, requests) = spawn(vec![Response::new(
        "200 OK",
        r#"{"number":7,"title":"Fence","state":"closed","state_reason":"not_planned",
            "user":{"login":"rohan"},"updated_at":"2026-09-25T10:00:00Z"}"#,
    )]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let closed = github
        .close_issue(&repo, 7, IssueCloseReason::NotPlanned)
        .await
        .unwrap();
    assert!(!closed.is_open());
    assert_eq!(closed.state_reason.as_deref(), Some("not_planned"));
    assert_eq!(closed.repo.path(), "a/b");

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "PATCH");
    assert_eq!(requests[0].path, "/repos/a/b/issues/7");
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "state": "closed", "state_reason": "not_planned" })
    );
}

#[tokio::test]
async fn closing_an_issue_as_a_duplicate_names_the_original_by_its_id() {
    let (base, requests) = spawn(vec![
        Response::new(
            "200 OK",
            r#"{"id":9001,"number":3,"title":"Leak","state":"open",
                "user":{"login":"rohan"},"updated_at":"2026-09-25T10:00:00Z"}"#,
        ),
        Response::new(
            "200 OK",
            r#"{"id":9007,"number":7,"title":"Leak again","state":"closed","state_reason":"duplicate",
                "user":{"login":"rohan"},"updated_at":"2026-09-25T10:00:00Z"}"#,
        ),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let closed = github
        .close_issue(&repo, 7, IssueCloseReason::Duplicate(3))
        .await
        .unwrap();
    assert_eq!(closed.state_reason.as_deref(), Some("duplicate"));

    {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, "/repos/a/b/issues/3");
        assert_eq!(requests[1].method, "PATCH");
        assert_eq!(requests[1].path, "/repos/a/b/issues/7");
        let body: serde_json::Value = serde_json::from_str(&requests[1].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "state": "closed", "state_reason": "duplicate", "duplicate_issue_id": 9001 })
        );
    }

    // Nor is an issue its own duplicate, and GitHub is not asked.
    assert!(github
        .close_issue(&repo, 7, IssueCloseReason::Duplicate(7))
        .await
        .is_err());
    assert_eq!(requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn whether_the_reader_may_close_an_issue_is_asked_of_graphql() {
    let (base, requests) = spawn(vec![
        Response::new(
            "200 OK",
            r#"{"data":{"repository":{"issue":{"viewer_can_close":true,"viewer_can_reopen":false}}}}"#,
        ),
        Response::new("200 OK", r#"{"data":{"repository":{"issue":null}}}"#),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    assert_eq!(
        github.viewer_can_close_issue(&repo, 7).await.unwrap(),
        perch_forge_github::IssueRights {
            close: true,
            reopen: false
        }
    );
    assert!(github.viewer_can_close_issue(&repo, 8).await.is_err());

    let requests = requests.lock().unwrap();
    assert_eq!(requests[0].path, "/graphql");
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert!(body["query"].as_str().unwrap().contains("viewerCanClose"));
    assert!(body["query"].as_str().unwrap().contains("viewerCanReopen"));
    assert_eq!(
        body["variables"],
        serde_json::json!({ "owner": "a", "name": "b", "number": 7 })
    );
}

#[tokio::test]
async fn who_may_be_assigned_is_asked_with_the_readers_permission() {
    let (base, requests) = spawn(vec![
        Response::new(
            "200 OK",
            r#"{"data":{"repository":{"viewer_permission":"TRIAGE","assignable_users":{"nodes":[{"login":"criccomini","name":"Chris","avatar_url":"https://avatars/1"}]}}}}"#,
        ),
        Response::new(
            "200 OK",
            r#"{"data":{"repository":{"viewer_permission":"READ","assignable_users":{"nodes":[]}}}}"#,
        ),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let users = github
        .assignable_users(&repo, 7, 100)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(users[0].login, "criccomini");
    assert_eq!(github.assignable_users(&repo, 7, 100).await.unwrap(), None);

    let requests = requests.lock().unwrap();
    assert_eq!(requests[0].path, "/graphql");
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    let query = body["query"].as_str().unwrap();
    assert!(query.contains("viewerPermission") && query.contains("assignableUsers"));
    assert!(query.contains("suggestedActors"));
    assert_eq!(
        body["variables"],
        serde_json::json!({ "owner": "a", "name": "b", "number": 7, "first": 100 })
    );
}

#[tokio::test]
async fn assigning_posts_and_unassigning_deletes_and_github_answers_who_is_assigned() {
    let issue = |assignees: &str| {
        format!(
            r#"{{"number":7,"title":"t","state":"open","assignees":[{assignees}],"updated_at":"2026-10-03T10:00:00Z"}}"#
        )
    };
    let (base, requests) = spawn(vec![
        Response::new(
            "201 Created",
            issue(r#"{"login":"rohan"},{"login":"criccomini"}"#),
        ),
        Response::new("200 OK", issue(r#"{"login":"rohan"}"#)),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let assigned = github
        .set_assignees(&repo, 7, &["criccomini".to_string()], true)
        .await
        .unwrap();
    assert_eq!(assigned.assignees, vec!["rohan", "criccomini"]);
    let unassigned = github
        .set_assignees(&repo, 7, &["criccomini".to_string()], false)
        .await
        .unwrap();
    assert_eq!(unassigned.assignees, vec!["rohan"]);
    assert_eq!(
        unassigned.updated_at,
        "2026-10-03T10:00:00Z".parse::<jiff::Timestamp>().unwrap()
    );

    let requests = requests.lock().unwrap();
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("POST", "/repos/a/b/issues/7/assignees")
    );
    assert_eq!(
        (requests[1].method.as_str(), requests[1].path.as_str()),
        ("DELETE", "/repos/a/b/issues/7/assignees")
    );
    for request in requests.iter() {
        let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body, serde_json::json!({ "assignees": ["criccomini"] }));
    }
}

#[tokio::test]
async fn who_may_be_requested_to_review_is_asked_with_permission_and_suggestions() {
    let (base, requests) = spawn(vec![
        Response::new(
            "200 OK",
            r#"{"data":{"viewer":{"login":"criccomini"},"repository":{"viewer_permission":"READ","assignable_users":{"nodes":[{"login":"rohan","name":"Rohan","avatar_url":"https://avatars/2"},{"login":"criccomini","name":"Chris","avatar_url":"https://avatars/1"}]},"pull_request":{"state":"OPEN","author":{"login":"criccomini"},"suggested_reviewers":[{"reviewer":{"login":"agavra","name":"Almog","avatar_url":"https://avatars/3"}}]}}}}"#,
        ),
        Response::new(
            "200 OK",
            r#"{"data":{"viewer":{"login":"outsider"},"repository":{"viewer_permission":"READ","assignable_users":{"nodes":[]},"pull_request":{"state":"OPEN","author":{"login":"criccomini"},"suggested_reviewers":[]}}}}"#,
        ),
        // Partial GraphQL error on suggestedReviewers still yields assignableUsers.
        Response::new(
            "200 OK",
            r#"{"data":{"viewer":{"login":"criccomini"},"repository":{"viewer_permission":"WRITE","assignable_users":{"nodes":[{"login":"rohan","name":null,"avatar_url":"https://avatars/2"}]},"pull_request":{"state":"OPEN","author":{"login":"cadonna"},"suggested_reviewers":null}}},"errors":[{"message":"suggestedReviewers unavailable"}]}"#,
        ),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let users = github
        .requestable_reviewers(&repo, 7, 100)
        .await
        .unwrap()
        .unwrap();
    let logins: Vec<&str> = users.iter().map(|u| u.login.as_str()).collect();
    assert_eq!(logins, ["agavra", "rohan"]);
    assert_eq!(
        github.requestable_reviewers(&repo, 7, 100).await.unwrap(),
        None
    );
    let partial = github
        .requestable_reviewers(&repo, 7, 100)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(partial.len(), 1);
    assert_eq!(partial[0].login, "rohan");

    let requests = requests.lock().unwrap();
    assert_eq!(requests[0].path, "/graphql");
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    let query = body["query"].as_str().unwrap();
    assert!(query.contains("viewerPermission") && query.contains("assignableUsers"));
    assert!(query.contains("suggestedReviewers"));
    assert_eq!(
        body["variables"],
        serde_json::json!({ "owner": "a", "name": "b", "number": 7, "first": 100 })
    );
}

#[tokio::test]
async fn requesting_reviewers_posts_and_removing_deletes_and_github_answers_who_is_requested() {
    let pr = |reviewers: &str| {
        format!(
            r#"{{"number":7,"title":"t","state":"open","requested_reviewers":[{reviewers}],"requested_teams":[],"updated_at":"2026-10-03T10:00:00Z"}}"#
        )
    };
    let (base, requests) = spawn(vec![
        Response::new(
            "201 Created",
            pr(
                r#"{"login":"rohan","avatar_url":"https://avatars/2"},{"login":"agavra","avatar_url":"https://avatars/3"}"#,
            ),
        ),
        Response::new(
            "200 OK",
            pr(r#"{"login":"rohan","avatar_url":"https://avatars/2"}"#),
        ),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let requested = github
        .set_requested_reviewers(&repo, 7, &["agavra".to_string()], true)
        .await
        .unwrap();
    assert_eq!(
        requested
            .requested_reviewers
            .iter()
            .map(|r| r.login.as_str())
            .collect::<Vec<_>>(),
        ["rohan", "agavra"]
    );
    assert!(requested.review_requested);

    let removed = github
        .set_requested_reviewers(&repo, 7, &["agavra".to_string()], false)
        .await
        .unwrap();
    assert_eq!(
        removed
            .requested_reviewers
            .iter()
            .map(|r| r.login.as_str())
            .collect::<Vec<_>>(),
        ["rohan"]
    );
    assert_eq!(
        removed.updated_at,
        Some("2026-10-03T10:00:00Z".parse::<jiff::Timestamp>().unwrap())
    );

    let requests = requests.lock().unwrap();
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("POST", "/repos/a/b/pulls/7/requested_reviewers")
    );
    assert_eq!(
        (requests[1].method.as_str(), requests[1].path.as_str()),
        ("DELETE", "/repos/a/b/pulls/7/requested_reviewers")
    );
    for request in requests.iter() {
        let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body, serde_json::json!({ "reviewers": ["agavra"] }));
    }
}

/// A write GitHub may have carried out before failing is not sent again:
/// a merge that went through and answered 502 would be retried into
/// "not mergeable", and a review would post twice.
#[tokio::test]
async fn a_write_that_fails_with_a_5xx_is_sent_once() {
    let (base, requests) = spawn(vec![
        Response::new("502 Bad Gateway", r#"{"message":"Server Error"}"#),
        Response::new(
            "200 OK",
            r#"{"sha":"merged123","merged":true,"message":"Pull Request successfully merged"}"#,
        ),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    assert!(github
        .merge_pull_request(&repo, 42, "abc123", MergeMethod::Squash, None)
        .await
        .is_err());
    assert_eq!(requests.lock().unwrap().len(), 1);

    let (base, requests) = spawn(vec![
        Response::new("502 Bad Gateway", r#"{"message":"Server Error"}"#),
        Response::new(
            "200 OK",
            r#"{"data":{"resolveReviewThread":{"thread":{"isResolved":true}}}}"#,
        ),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();

    assert!(github
        .set_review_thread_resolved("PRRT_1", true)
        .await
        .is_err());
    assert_eq!(requests.lock().unwrap().len(), 1);
}

fn ruleset_blocked_overview() -> String {
    OVERVIEW
        .replace(
            r#""viewer_can_merge_as_admin": true,"#,
            r#""viewer_can_merge_as_admin": false, "base_ref_name": "release/1.0","#,
        )
        .to_string()
}

const BRANCH_RULES: &str = r#"[
  {"type": "deletion", "ruleset_source_type": "Repository", "ruleset_source": "a/b", "ruleset_id": 7},
  {"type": "pull_request", "ruleset_source_type": "Repository", "ruleset_source": "a/b", "ruleset_id": 7},
  {"type": "required_status_checks", "ruleset_source_type": "Organization", "ruleset_source": "a", "ruleset_id": 9}
]"#;

#[tokio::test]
async fn overview_lets_a_ruleset_bypasser_merge_a_blocked_pull_request() {
    let (base, requests) = spawn(vec![
        Response::new("200 OK", ruleset_blocked_overview()),
        Response::new("200 OK", BRANCH_RULES),
        Response::new(
            "200 OK",
            r#"{"id": 7, "current_user_can_bypass": "pull_requests_only"}"#,
        ),
        Response::new(
            "200 OK",
            r#"{"id": 9, "current_user_can_bypass": "always"}"#,
        ),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let overview = github.fetch_pull_request_overview(&repo, 42).await.unwrap();

    assert_eq!(overview.merge_state, MergeState::Blocked);
    assert!(overview.viewer_can_merge_as_admin);
    let requests = requests.lock().unwrap();
    let paths: Vec<&str> = requests.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/graphql",
            "/repos/a/b/rules/branches/release%2F1%2E0?per_page=100",
            "/repos/a/b/rulesets/7",
            "/repos/a/b/rulesets/9",
        ]
    );
}

#[tokio::test]
async fn overview_keeps_the_block_when_one_ruleset_cannot_be_bypassed() {
    let (base, _requests) = spawn(vec![
        Response::new("200 OK", ruleset_blocked_overview()),
        Response::new("200 OK", BRANCH_RULES),
        Response::new(
            "200 OK",
            r#"{"id": 7, "current_user_can_bypass": "always"}"#,
        ),
        Response::new("200 OK", r#"{"id": 9, "current_user_can_bypass": "never"}"#),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let overview = github.fetch_pull_request_overview(&repo, 42).await.unwrap();

    assert!(!overview.viewer_can_merge_as_admin);
}

#[tokio::test]
async fn overview_keeps_the_block_when_no_ruleset_applies_or_rules_cannot_be_read() {
    let (base, requests) = spawn(vec![
        Response::new("200 OK", ruleset_blocked_overview()),
        Response::new("200 OK", "[]"),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();
    let overview = github.fetch_pull_request_overview(&repo, 42).await.unwrap();
    assert!(!overview.viewer_can_merge_as_admin);
    assert_eq!(requests.lock().unwrap().len(), 2);

    let (base, _requests) = spawn(vec![
        Response::new("200 OK", ruleset_blocked_overview()),
        Response::new("404 Not Found", r#"{"message": "Not Found"}"#),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let overview = github.fetch_pull_request_overview(&repo, 42).await.unwrap();
    assert!(!overview.viewer_can_merge_as_admin);
}

#[tokio::test]
async fn overview_skips_rulesets_for_a_reader() {
    let body = ruleset_blocked_overview().replace(r#""ADMIN""#, r#""READ""#);
    let (base, requests) = spawn(vec![Response::new("200 OK", body)]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let overview = github.fetch_pull_request_overview(&repo, 42).await.unwrap();

    assert!(!overview.viewer_can_merge_as_admin);
    assert_eq!(requests.lock().unwrap().len(), 1);
}
