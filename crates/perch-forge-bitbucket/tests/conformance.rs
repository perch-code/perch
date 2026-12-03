//! Conformance tests for both Bitbucket Cloud (REST 2.0) and Bitbucket Data
//! Center (REST 1.0), verifying degraded capabilities (`!NOTIFICATIONS`,
//! `!REACTIONS`, `!STARS`) and distinct ref/URL conventions.

use perch_core::{
    ForgeAuthConfig, ForgeConfig, ForgeId, ForgeKind, GitProtocol, ItemKind, RepoKey, SubjectKey,
};
use perch_forge::{Forge, ForgeCapabilities};
use perch_forge_bitbucket::BitbucketForge;
use perch_forge_conformance::{
    assert_capability_consistency, assert_core_read_contract, assert_url_and_identity_contract,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn start_mock_bitbucket(is_dc: bool) -> (String, tokio::task::JoinHandle<()>) {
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
                let path = req
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");

                let body = if !is_dc {
                    if path == "/2.0/user" {
                        r#"{"username":"alice","display_name":"Alice"}"#
                    } else if path.ends_with("/pullrequests/5") {
                        r#"{"id":5,"title":"Bitbucket Cloud PR","description":"Cloud body","state":"OPEN","draft":false,"author":{"username":"alice"},"source":{"branch":{"name":"feat"},"commit":{"hash":"abc123"}},"destination":{"branch":{"name":"main"},"commit":{"hash":"def456"}}}"#
                    } else if path.ends_with("/pullrequests/5/comments") {
                        r#"{"values":[]}"#
                    } else if path.ends_with("/pullrequests") {
                        r#"{"values":[{"id":5,"title":"Bitbucket Cloud PR","state":"OPEN","draft":false,"author":{"username":"alice"}}]}"#
                    } else {
                        "{}"
                    }
                } else if path == "/rest/api/1.0/users/current" {
                    r#"{"slug":"bob","displayName":"Bob"}"#
                } else if path.ends_with("/pull-requests/9") {
                    r#"{"id":9,"title":"Bitbucket DC PR","description":"DC body","state":"OPEN","draft":false,"author":{"user":{"slug":"bob"}},"fromRef":{"displayId":"feat","latestCommit":"111aaa"},"toRef":{"displayId":"main","latestCommit":"222bbb"}}"#
                } else if path.ends_with("/pull-requests") {
                    r#"{"values":[{"id":9,"title":"Bitbucket DC PR","state":"OPEN","draft":false,"author":{"user":{"slug":"bob"}}}]}"#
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
    let base = if is_dc {
        format!("http://{addr}/rest/api/1.0")
    } else {
        format!("http://{addr}/2.0")
    };
    (base, task)
}

#[tokio::test]
async fn bitbucket_cloud_passes_conformance_with_degraded_capabilities() {
    let (api_url, server) = start_mock_bitbucket(false).await;
    let cfg = ForgeConfig {
        id: ForgeId::new("bb-cloud"),
        kind: ForgeKind::BitbucketCloud,
        host: "bitbucket.org".into(),
        api_url: Some(api_url),
        graphql_url: None,
        connect_timeout_secs: None,
        request_timeout_secs: None,
        git_protocol: GitProtocol::Ssh,
        auth: ForgeAuthConfig {
            token_env: vec![],
            token_command: vec![],
            token: Some("bb-token".into()),
        },
        access: None,
        tls: None,
    };
    let forge = BitbucketForge::from_config(&cfg).unwrap();
    let repo = RepoKey::new("bitbucket.org", "my-ws/service").unwrap();

    assert_url_and_identity_contract(&forge, &repo, 5);
    assert_capability_consistency(&forge);
    assert!(!forge
        .capabilities()
        .contains(ForgeCapabilities::NOTIFICATIONS));
    assert!(!forge.capabilities().contains(ForgeCapabilities::REACTIONS));
    assert_eq!(forge.change_ref_spec(5, "abc123").primary_ref, None);

    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 5);
    assert_core_read_contract(&forge, &subject).await;
    server.abort();
}

#[tokio::test]
async fn bitbucket_datacenter_passes_conformance_with_pull_request_refs() {
    let (api_url, server) = start_mock_bitbucket(true).await;
    let cfg = ForgeConfig {
        id: ForgeId::new("bb-dc"),
        kind: ForgeKind::BitbucketDataCenter,
        host: "bitbucket.internal.example".into(),
        api_url: Some(api_url),
        graphql_url: None,
        connect_timeout_secs: None,
        request_timeout_secs: None,
        git_protocol: GitProtocol::Ssh,
        auth: ForgeAuthConfig {
            token_env: vec![],
            token_command: vec![],
            token: Some("bb-dc-token".into()),
        },
        access: None,
        tls: None,
    };
    let forge = BitbucketForge::from_config(&cfg).unwrap();
    let repo = RepoKey::new("bitbucket.internal.example", "PROJ/service").unwrap();

    assert_url_and_identity_contract(&forge, &repo, 9);
    assert_capability_consistency(&forge);
    assert_eq!(
        forge.change_ref_spec(9, "111aaa").primary_ref.as_deref(),
        Some("refs/pull-requests/9/from")
    );

    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 9);
    assert_core_read_contract(&forge, &subject).await;
    server.abort();
}
