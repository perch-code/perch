//! Conformance and self-hosted integration tests for `GitLabForge`,
//! covering nested subgroups, corporate Access proxy headers, inline diff
//! notes, draft notes + fallback, thread resolution, pipelines, and To-Dos.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use perch_core::{
    DiffRefs, ForgeAccessConfig, ForgeAuthConfig, ForgeConfig, ForgeId, ForgeKind, GitProtocol,
    ItemKind, RemoteId, RepoKey, Side, SubjectKey,
};
use perch_forge::{DiffAnchor, Forge, InlineCommentDraft, ReviewSubmission, ReviewVerdict};
use perch_forge_conformance::{
    assert_capability_consistency, assert_core_read_contract, assert_url_and_identity_contract,
};
use perch_forge_gitlab::GitLabForge;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn start_mock_gitlab(
    support_draft_notes: bool,
) -> (
    String,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let approvals = Arc::new(AtomicUsize::new(0));
    let bulk_publishes = Arc::new(AtomicUsize::new(0));
    let approvals_c = Arc::clone(&approvals);
    let bulk_c = Arc::clone(&bulk_publishes);

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let approvals_c = Arc::clone(&approvals_c);
            let bulk_c = Arc::clone(&bulk_c);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let lower = req.to_ascii_lowercase();
                assert!(
                    lower.contains("private-token: glpat-test"),
                    "missing PRIVATE-TOKEN in request: {req}"
                );
                assert!(
                    lower.contains("cf-access-token: access-jwt-ok"),
                    "missing cf-access-token in request: {req}"
                );

                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");

                let (status, body) = if path == "/api/v4/user" {
                    (
                        "200 OK",
                        r#"{"id":1,"username":"tyson","name":"Tyson","avatar_url":""}"#,
                    )
                } else if method == "GET" && path == "/api/v4/projects/111" {
                    ("200 OK", r#"{"path_with_namespace":"Team/Fork/Worker"}"#)
                } else if method == "GET" && path.ends_with("/merge_requests/42") {
                    (
                        "200 OK",
                        r#"{
                            "iid": 42,
                            "title": "Add nested subgroup support",
                            "description": "Supports self-hosted GitLab.",
                            "state": "opened",
                            "draft": false,
                            "web_url": "https://gitlab.internal.example/org/storage/r2/worker/-/merge_requests/42",
                            "sha": "head111",
                            "source_branch": "feat/gitlab",
                            "source_project_id": 111,
                            "target_project_id": 222,
                            "target_branch": "main",
                            "diff_refs": {"base_sha":"base000","start_sha":"start000","head_sha":"head111"},
                            "author": {"id":1,"username":"tyson","avatar_url":""},
                            "detailed_merge_status": "mergeable",
                            "has_conflicts": false,
                            "references": {"full":"org/storage/r2/worker!42"}
                        }"#,
                    )
                } else if method == "GET" && path.contains("/merge_requests/42/discussions") {
                    (
                        "200 OK",
                        r#"[{
                            "id": "disc-abc",
                            "notes": [{
                                "id": 501,
                                "body": "Check error handling here",
                                "author": {"id":2,"username":"reviewer","avatar_url":""},
                                "system": false,
                                "resolvable": true,
                                "resolved": false,
                                "position": {
                                    "head_sha": "head111",
                                    "old_path": "src/lib.rs",
                                    "new_path": "src/lib.rs",
                                    "new_line": 12
                                }
                            }]
                        }]"#,
                    )
                } else if method == "GET" && path.contains("/merge_requests?") {
                    (
                        "200 OK",
                        r#"[{
                            "iid": 42,
                            "title": "Add nested subgroup support",
                            "state": "opened",
                            "draft": false,
                            "web_url": "https://gitlab.internal.example/org/storage/r2/worker/-/merge_requests/42",
                            "author": {"id":1,"username":"tyson","avatar_url":""},
                            "references": {"full":"org/storage/r2/worker!42"}
                        }]"#,
                    )
                } else if method == "POST" && path.ends_with("/draft_notes") {
                    if support_draft_notes {
                        ("201 Created", r#"{"id":777}"#)
                    } else {
                        ("404 Not Found", r#"{"message":"404 Not Found"}"#)
                    }
                } else if method == "POST" && path.ends_with("/draft_notes/bulk_publish") {
                    bulk_c.fetch_add(1, Ordering::SeqCst);
                    ("204 No Content", "")
                } else if method == "POST" && path.ends_with("/merge_requests/42/discussions") {
                    (
                        "201 Created",
                        r#"{"id":"disc-new","notes":[{"id":601,"body":"Nit","system":false}]}"#,
                    )
                } else if method == "POST" && path.ends_with("/merge_requests/42/notes") {
                    ("201 Created", r#"{"id":602,"body":"LGTM","system":false}"#)
                } else if method == "POST" && path.ends_with("/merge_requests/42/approve") {
                    approvals_c.fetch_add(1, Ordering::SeqCst);
                    ("201 Created", r#"{"approved":true}"#)
                } else if method == "PUT" && path.ends_with("/discussions/disc-abc") {
                    ("200 OK", r#"{"id":"disc-abc"}"#)
                } else if method == "GET" && path.contains("/merge_requests/42/pipelines") {
                    (
                        "200 OK",
                        r#"[{"id":9001,"status":"success","web_url":"https://gitlab.internal.example/org/storage/r2/worker/-/pipelines/9001"}]"#,
                    )
                } else if method == "GET" && path.contains("/pipelines/9001/jobs") {
                    (
                        "200 OK",
                        r#"[{"name":"cargo-test","stage":"test","status":"success","web_url":"https://gitlab.internal.example/job/1"}]"#,
                    )
                } else if method == "GET" && path.starts_with("/api/v4/todos") {
                    (
                        "200 OK",
                        r#"[{"id":88,"action_name":"review_requested","target_type":"MergeRequest","target_url":"https://gitlab.internal.example/org/storage/r2/worker/-/merge_requests/42","body":"Review requested","state":"pending","project":{"path_with_namespace":"org/storage/r2/worker"},"target":{"iid":42,"title":"Add nested subgroup support"}}]"#,
                    )
                } else if method == "POST" && path.ends_with("/todos/88/mark_as_done") {
                    ("201 Created", r#"{"id":88,"state":"done"}"#)
                } else {
                    ("200 OK", "{}")
                };

                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (
        format!("http://{addr}/api/v4"),
        approvals,
        bulk_publishes,
        task,
    )
}

fn gitlab_config(api_url: String) -> ForgeConfig {
    ForgeConfig {
        id: ForgeId::new("work-gitlab").expect("valid forge ID"),
        kind: ForgeKind::GitLab,
        host: "gitlab.internal.example".into(),
        api_url: Some(api_url),
        graphql_url: None,
        connect_timeout_secs: None,
        request_timeout_secs: None,
        git_protocol: GitProtocol::Ssh,
        owners: Vec::new(),
        default: false,
        ssh_port: None,
        ssh_user: None,
        web_base_path: None,
        auth: ForgeAuthConfig {
            token_env: vec![],
            token_command: vec![],
            token: Some("glpat-test".into()),
        },
        access: Some(ForgeAccessConfig {
            header_name: Some("cf-access-token".into()),
            header_command: vec!["sh".into(), "-c".into(), "printf 'access-jwt-ok'".into()],
            headers_json_command: vec![],
            ttl_secs: 300,
            remediation: None,
        }),
        tls: None,
    }
}

#[tokio::test]
async fn gitlab_forge_passes_conformance_and_full_mr_review_workflow() {
    let (api_url, approvals, bulk_publishes, server) = start_mock_gitlab(true).await;
    let forge = GitLabForge::from_config(&gitlab_config(api_url)).unwrap();

    let repo = RepoKey::new("gitlab.internal.example", "org/storage/r2/worker").unwrap();
    assert_url_and_identity_contract(&forge, &repo, 42);
    assert_capability_consistency(&forge);

    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 42);
    assert_core_read_contract(&forge, &subject).await;
    assert_eq!(
        forge
            .fetch_change_request(&subject)
            .await
            .unwrap()
            .head_repo
            .unwrap()
            .as_str(),
        "gitlab.internal.example/Team/Fork/Worker"
    );

    // Submit review with batched draft note + summary + approve.
    forge
        .submit_review(
            &subject,
            ReviewSubmission {
                verdict: ReviewVerdict::Approve,
                body: Some("LGTM".into()),
                commit_sha: "head111".into(),
                comments: vec![InlineCommentDraft {
                    anchor: DiffAnchor {
                        path: "src/lib.rs".into(),
                        old_path: None,
                        side: Side::Right,
                        start_line: Some(10),
                        line: 12,
                        commit_sha: "head111".into(),
                        diff_refs: Some(DiffRefs {
                            base_sha: "base000".into(),
                            start_sha: "start000".into(),
                            head_sha: "head111".into(),
                        }),
                    },
                    body: "Nit".into(),
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(bulk_publishes.load(Ordering::SeqCst), 1);
    assert_eq!(approvals.load(Ordering::SeqCst), 1);

    // Resolve discussion thread.
    assert!(forge
        .set_discussion_resolved(&subject, &RemoteId::new("gl:disc:disc-abc"), true)
        .await
        .unwrap());

    // Fetch CI pipeline jobs.
    let checks = forge
        .ci()
        .unwrap()
        .fetch_checks(&subject, "head111")
        .await
        .unwrap();
    assert_eq!(checks.state, perch_core::CheckState::Passing);
    assert_eq!(checks.runs.len(), 1);
    assert_eq!(checks.runs[0].name, "cargo-test");

    // Poll To-Dos and mark done.
    let notifs = forge.notifications().unwrap();
    let poll = notifs.poll_notifications(None).await.unwrap();
    let perch_forge::Conditional::Changed { value, .. } = poll else {
        panic!("expected changed notifications");
    };
    assert_eq!(value.threads.len(), 1);
    assert_eq!(value.threads[0].id, "gl:todo:88");
    assert!(matches!(
        notifs.mark_done(&RemoteId::new("gl:todo:bad/id")).await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
    ));
    notifs
        .mark_done(&RemoteId::new("gl:todo:88"))
        .await
        .unwrap();

    server.abort();
}

#[tokio::test]
async fn gitlab_submit_review_falls_back_to_direct_discussions_when_draft_notes_unavailable() {
    let (api_url, approvals, bulk_publishes, server) = start_mock_gitlab(false).await;
    let forge = GitLabForge::from_config(&gitlab_config(api_url)).unwrap();
    let repo = RepoKey::new("gitlab.internal.example", "org/storage/r2/worker").unwrap();
    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 42);

    forge
        .submit_review(
            &subject,
            ReviewSubmission {
                verdict: ReviewVerdict::Comment,
                body: None,
                commit_sha: "head111".into(),
                comments: vec![InlineCommentDraft {
                    anchor: DiffAnchor {
                        path: "src/lib.rs".into(),
                        old_path: None,
                        side: Side::Right,
                        start_line: None,
                        line: 12,
                        commit_sha: "head111".into(),
                        diff_refs: None,
                    },
                    body: "Nit".into(),
                }],
            },
        )
        .await
        .unwrap();

    assert_eq!(bulk_publishes.load(Ordering::SeqCst), 0);
    assert_eq!(approvals.load(Ordering::SeqCst), 0);
    server.abort();
}
