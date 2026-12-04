//! Conformance tests for `GitHubForge` against a local mock GitHub HTTP server.

use std::sync::Arc;

use perch_core::{ForgeId, ItemKind, RepoKey, SubjectKey};
use perch_forge_conformance::{
    assert_capability_consistency, assert_core_read_contract, assert_url_and_identity_contract,
};
use perch_forge_github::GitHub;
use perch_forge_github::GitHubForge;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn start_mock_github() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");

                let body = if path == "/user" {
                    r#"{"login":"octocat","avatar_url":"https://avatars.githubusercontent.com/u/1"}"#
                } else if path == "/repos/acme/widgets/pulls/7" {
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
                } else if path.starts_with("/repos/acme/widgets/issues/7/comments")
                    || path.starts_with("/repos/acme/widgets/pulls/7/reviews")
                    || path.starts_with("/repos/acme/widgets/pulls/7/comments")
                    || path.starts_with("/repos/acme/widgets/issues/7/timeline")
                {
                    "[]"
                } else if path == "/repos/acme/widgets/issues/8" {
                    r#"{"number":8,"node_id":"I_8","body":"issue body","updated_at":"2026-01-02T00:00:00Z"}"#
                } else if path.starts_with("/repos/acme/widgets/issues/8/comments") {
                    r#"[{"id":3,"body":"follow-up","created_at":"2026-01-02T00:00:00Z"}]"#
                } else if path.starts_with("/repos/acme/widgets/issues/8/timeline") {
                    "[]"
                } else if path == "/graphql" {
                    r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}}"#
                } else if path.starts_with("/search/issues") {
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
                } else {
                    "{}"
                };

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}"), task)
}

#[tokio::test]
async fn github_forge_passes_conformance_contract() {
    let (base, server) = start_mock_github().await;
    let client = Arc::new(GitHub::with_base_uri("test-token", &base).unwrap());
    let forge = GitHubForge::new(
        ForgeId::new("github").expect("valid forge ID"),
        "github.com",
        client,
    );

    let repo = RepoKey::github("acme/widgets").unwrap();
    assert_url_and_identity_contract(&forge, &repo, 7);
    assert_capability_consistency(&forge, &repo).await;
    assert_eq!(
        perch_forge::Forge::capabilities(&forge),
        perch_forge::ForgeCapabilities::github_defaults()
    );

    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 7);
    assert_core_read_contract(&forge, &subject).await;

    server.abort();
}

#[tokio::test]
async fn issue_discussions_use_issue_endpoints() {
    use perch_forge::Forge;
    let (base, server) = start_mock_github().await;
    let config = perch_core::Config::parse(&format!(
        r#"
        [forge.providers.work]
        host = "ghe.example"
        kind = "github"
        api_url = "{base}"
        graphql_url = "{base}/unavailable"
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
