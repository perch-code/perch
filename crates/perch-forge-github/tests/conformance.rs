//! Conformance tests for `GitHubForge` against a local mock GitHub HTTP server.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use perch_core::{ForgeId, ItemKind, RemoteId, RepoKey, SubjectKey};
use perch_forge_conformance::{
    assert_capability_consistency, assert_core_read_contract, assert_notification_ignore_contract,
    assert_url_and_identity_contract, assert_wrong_kinds_are_invalid_requests,
};
use perch_forge_github::GitHub;
use perch_forge_github::GitHubForge;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct MockGitHubState {
    ignored: AtomicBool,
    done: AtomicBool,
}

async fn start_mock_github() -> (String, Arc<MockGitHubState>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(MockGitHubState {
        ignored: AtomicBool::new(false),
        done: AtomicBool::new(false),
    });
    let state_task = state.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let state = state_task.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let method = first_line.split_whitespace().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");

                let (status, body): (&str, String) = if path == "/user" {
                    (
                        "200 OK",
                        r#"{"login":"octocat","avatar_url":"https://avatars.githubusercontent.com/u/1"}"#.into(),
                    )
                } else if method == "GET" && path.starts_with("/notifications?") {
                    if state.done.load(Ordering::SeqCst) {
                        ("200 OK", "[]".into())
                    } else {
                        (
                            "200 OK",
                            r#"[{
                                "id": "42",
                                "unread": true,
                                "reason": "mention",
                                "updated_at": "2026-01-02T00:00:00Z",
                                "last_read_at": null,
                                "subject": {
                                    "title": "Add forge trait",
                                    "url": "https://api.github.com/repos/acme/widgets/pulls/7",
                                    "latest_comment_url": null,
                                    "type": "PullRequest"
                                },
                                "repository": {
                                    "full_name": "acme/widgets",
                                    "owner": {"login": "acme", "avatar_url": ""}
                                }
                            }]"#
                            .into(),
                        )
                    }
                } else if method == "PUT" && path == "/notifications/threads/42/subscription" {
                    state.ignored.store(true, Ordering::SeqCst);
                    ("200 OK", r#"{"subscribed":false,"ignored":true}"#.into())
                } else if method == "DELETE" && path == "/notifications/threads/42" {
                    state.done.store(true, Ordering::SeqCst);
                    ("204 No Content", String::new())
                } else if path == "/repos/acme/widgets/pulls/7" {
                    (
                        "200 OK",
                        r#"{
                        "number": 7,
                        "title": "Add forge trait",
                        "body": "Refactors forge layer.",
                        "node_id": "PR_kwDO123",
                        "state": "open",
                        "draft": false,
                        "merged": false,
                        "html_url": "https://github.com/acme/widgets/pull/7",
                        "user": {"login": "octocat", "avatar_url": ""},
                        "head": {"ref": "feat/forge", "sha": "deadbeef", "repo": {"full_name": "acme/widgets"}},
                        "base": {"ref": "main", "sha": "cafebabe", "repo": {"full_name": "acme/widgets"}},
                        "created_at": "2026-01-01T00:00:00Z",
                        "updated_at": "2026-01-02T00:00:00Z"
                    }"#
                        .into(),
                    )
                } else if path.starts_with("/repos/acme/widgets/issues/7/comments")
                    || path.starts_with("/repos/acme/widgets/pulls/7/reviews")
                    || path.starts_with("/repos/acme/widgets/pulls/7/comments")
                    || path.starts_with("/repos/acme/widgets/issues/7/timeline")
                {
                    ("200 OK", "[]".into())
                } else if path == "/repos/acme/widgets/issues/8" {
                    (
                        "200 OK",
                        r#"{"number":8,"node_id":"I_8","body":"issue body","updated_at":"2026-01-02T00:00:00Z"}"#.into(),
                    )
                } else if path.starts_with("/repos/acme/widgets/issues/8/comments") {
                    (
                        "200 OK",
                        r#"[{"id":3,"body":"follow-up","created_at":"2026-01-02T00:00:00Z"}]"#
                            .into(),
                    )
                } else if path.starts_with("/repos/acme/widgets/issues/8/timeline") {
                    ("200 OK", "[]".into())
                } else if path == "/graphql" {
                    if req.contains("CommitChecks") {
                        (
                            "200 OK",
                            r#"{"data":{"repository":{"object":{"__typename":"Commit","oid":"0000000000000000000000000000000000000000","status_check_rollup":{"state":"SUCCESS","contexts":{"nodes":[{"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"SUCCESS","details_url":"https://github.com/acme/widgets/actions/runs/100","started_at":"2026-01-02T00:00:00Z","completed_at":"2026-01-02T00:01:00Z","check_suite":null}],"page_info":{"has_next_page":false,"end_cursor":null}}}}}}}"#
                                .into(),
                        )
                    } else {
                        (
                            "200 OK",
                            r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}}"#
                                .into(),
                        )
                    }
                } else if path.starts_with("/search/issues") {
                    (
                        "200 OK",
                        r#"{
                        "total_count": 1,
                        "incomplete_results": false,
                        "items": [{
                            "number": 7,
                            "title": "Add forge trait",
                            "state": "open",
                            "draft": false,
                            "html_url": "https://github.com/acme/widgets/pull/7",
                            "repository_url": "https://api.github.com/repos/acme/widgets",
                            "pull_request": {"url": "https://api.github.com/repos/acme/widgets/pulls/7"},
                            "user": {"login": "octocat", "avatar_url": ""},
                            "updated_at": "2026-01-02T00:00:00Z"
                        }]
                    }"#
                        .into(),
                    )
                } else {
                    ("200 OK", "{}".into())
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
    (format!("http://{addr}"), state, task)
}

#[tokio::test]
async fn github_forge_passes_conformance_contract() {
    use perch_forge::Forge;
    let (base, state, server) = start_mock_github().await;
    let client = Arc::new(GitHub::with_base_uri("test-token", &base).unwrap());
    let forge = GitHubForge::new(
        ForgeId::new("github").expect("valid forge ID"),
        "github.com",
        client,
    );

    let repo = RepoKey::github("acme/widgets").unwrap();
    assert_url_and_identity_contract(&forge, &repo, 7);
    assert_capability_consistency(&forge, &repo).await;
    assert_wrong_kinds_are_invalid_requests(&forge, &repo).await;
    assert_eq!(
        perch_forge::capabilities(&forge),
        perch_forge::ForgeCapabilities::github_defaults()
    );
    assert!(forge.is_app_avatar_url("https://avatars.githubusercontent.com/in/15368?v=4"));
    assert!(!forge.is_app_avatar_url("https://avatars.githubusercontent.com/u/1?v=4"));

    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 7);
    assert_core_read_contract(&forge, &subject).await;

    let checks = forge
        .ci()
        .unwrap()
        .fetch_checks(&subject, &"0".repeat(40))
        .await
        .unwrap();
    assert_eq!(checks.state, perch_core::CheckState::Passing);
    assert!(checks.url.is_none());

    assert_notification_ignore_contract(&forge, &RemoteId::new("42")).await;
    assert!(state.ignored.load(Ordering::SeqCst));
    assert!(state.done.load(Ordering::SeqCst));

    server.abort();
}

#[tokio::test]
async fn github_ignore_returns_error_when_mark_done_fails() {
    use perch_forge::Forge;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let unsubscribed = Arc::new(AtomicBool::new(false));
    let unsubscribed_task = unsubscribed.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let unsubscribed = unsubscribed_task.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let method = first_line.split_whitespace().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                let (status, body) =
                    if method == "PUT" && path == "/notifications/threads/42/subscription" {
                        unsubscribed.store(true, Ordering::SeqCst);
                        ("200 OK", r#"{"subscribed":false,"ignored":true}"#)
                    } else if method == "DELETE" && path == "/notifications/threads/42" {
                        ("500 Internal Server Error", r#"{"message":"boom"}"#)
                    } else {
                        ("404 Not Found", "{}")
                    };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    let client = Arc::new(GitHub::with_base_uri("test-token", &format!("http://{addr}")).unwrap());
    let forge = GitHubForge::new(ForgeId::new("github").unwrap(), "github.com", client);
    let err = forge
        .notifications()
        .unwrap()
        .ignore(&RemoteId::new("42"))
        .await
        .unwrap_err();
    assert!(unsubscribed.load(Ordering::SeqCst));
    assert!(
        matches!(err, perch_forge::ForgeError::Status { status: 500, .. }),
        "expected 500 status error when mark_done fails, got {err:?}"
    );
    server.abort();
}

#[tokio::test]
async fn github_ignore_skips_mark_done_when_unsubscribe_fails() {
    use perch_forge::Forge;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mark_done_called = Arc::new(AtomicBool::new(false));
    let mark_done_task = mark_done_called.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mark_done_called = mark_done_task.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let method = first_line.split_whitespace().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                let (status, body) =
                    if method == "PUT" && path == "/notifications/threads/42/subscription" {
                        ("500 Internal Server Error", r#"{"message":"boom"}"#)
                    } else if method == "DELETE" && path == "/notifications/threads/42" {
                        mark_done_called.store(true, Ordering::SeqCst);
                        ("204 No Content", "")
                    } else {
                        ("404 Not Found", "{}")
                    };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    let client = Arc::new(GitHub::with_base_uri("test-token", &format!("http://{addr}")).unwrap());
    let forge = GitHubForge::new(ForgeId::new("github").unwrap(), "github.com", client);
    let err = forge
        .notifications()
        .unwrap()
        .ignore(&RemoteId::new("42"))
        .await
        .unwrap_err();
    assert!(!mark_done_called.load(Ordering::SeqCst));
    assert!(
        matches!(err, perch_forge::ForgeError::Status { status: 500, .. }),
        "expected 500 status error when unsubscribe fails, got {err:?}"
    );
    server.abort();
}

#[tokio::test]
async fn issue_discussions_use_issue_endpoints() {
    use perch_forge::Forge;
    let (base, _state, server) = start_mock_github().await;
    let config = perch_core::Config::parse(&format!(
        r#"
        [forge.providers.work]
        host = "ghe.example"
        kind = "github"
        api_url = "{base}"
        graphql_url = "{base}/unavailable"
        auth.token = "fixture-token"
    "#
    ))
    .unwrap();
    let forge = GitHubForge::from_config(&config.forge_by_id("work").unwrap()).unwrap();
    let key = SubjectKey::new(
        RepoKey::new("ghe.example", "acme/widgets").unwrap(),
        ItemKind::Issue,
        8,
    );
    let discussion = forge.fetch_discussion(&key).await.unwrap();
    assert_eq!(discussion.body, "issue body");
    assert_eq!(discussion.comments.len(), 1);
    assert_eq!(discussion.comments[0].body, "follow-up");
    server.abort();
}
