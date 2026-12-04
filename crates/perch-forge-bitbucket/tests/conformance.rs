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
                        r#"{"id":5,"title":"Bitbucket Cloud PR","description":"Cloud body","state":"OPEN","draft":false,"author":{"username":"alice"},"source":{"repository":{"full_name":"Other/Service"},"branch":{"name":"feat"},"commit":{"hash":"0123456789ab"}},"destination":{"branch":{"name":"main"},"commit":{"hash":"def456"}}}"#
                    } else if path == "/2.0/repositories/Other/Service/commit/0123456789ab" {
                        r#"{"hash":"0123456789abcdef0123456789abcdef01234567"}"#
                    } else if path.ends_with("/pullrequests/6") {
                        r#"{"id":6,"source":{"branch":{"name":"feature"},"commit":{"hash":"0123456789ab"}}}"#
                    } else if path == "/2.0/repositories/my-ws/service/commit/0123456789ab" {
                        r#"{"hash":"123456789abcdef0123456789abcdef012345678"}"#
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
                    r#"{"id":9,"title":"Bitbucket DC PR","description":"DC body","state":"OPEN","draft":false,"author":{"user":{"slug":"bob"}},"fromRef":{"displayId":"feat","latestCommit":"111aaa","repository":{"slug":"Worker","project":{"key":"Fork"}}},"toRef":{"displayId":"main","latestCommit":"222bbb"}}"#
                } else if path.ends_with("/pull-requests") {
                    r#"{"values":[{"id":9,"title":"Bitbucket DC PR","state":"OPEN","draft":false,"author":{"user":{"slug":"bob"}}}]}"#
                } else {
                    "{}"
                };

                let status = if !is_dc && path.ends_with("/pullrequests/8") {
                    "403 Forbidden"
                } else {
                    "200 OK"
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
        id: ForgeId::new("bb-cloud").expect("valid forge ID"),
        kind: ForgeKind::BitbucketCloud,
        host: "bitbucket.org".into(),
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
    assert_eq!(
        forge
            .change_ref_spec(5, &"a".repeat(40))
            .unwrap()
            .primary_ref(),
        None
    );

    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 5);
    let pr = forge.fetch_change_request(&subject).await.unwrap();
    let spec = forge.change_ref_for_pull(&subject.repo, &pr).unwrap();
    assert_eq!(spec.source_repo().unwrap().path(), "Other/Service");
    assert_eq!(spec.source_branch(), Some("feat"));
    assert_eq!(pr.head_sha, "0123456789abcdef0123456789abcdef01234567");
    let mismatch = SubjectKey::new(subject.repo.clone(), ItemKind::PullRequest, 6);
    assert!(matches!(
        forge.fetch_change_request(&mismatch).await,
        Err(perch_forge::ForgeError::Decode(_))
    ));
    let forbidden = SubjectKey::new(subject.repo.clone(), ItemKind::PullRequest, 8);
    let states = forge
        .fetch_subject_states(&[mismatch, forbidden, subject.clone(), subject.clone()])
        .await
        .unwrap();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].0, subject);
    assert_core_read_contract(&forge, &subject).await;
    server.abort();
}

#[tokio::test]
async fn bitbucket_datacenter_passes_conformance_with_pull_request_refs() {
    let (api_url, server) = start_mock_bitbucket(true).await;
    let cfg = ForgeConfig {
        id: ForgeId::new("bb-dc").expect("valid forge ID"),
        kind: ForgeKind::BitbucketDataCenter,
        host: "bitbucket.internal.example".into(),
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
        forge
            .change_ref_spec(9, &"1".repeat(40))
            .unwrap()
            .primary_ref(),
        Some("refs/pull-requests/9/from")
    );

    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 9);
    assert_core_read_contract(&forge, &subject).await;
    assert_eq!(
        forge
            .fetch_change_request(&subject)
            .await
            .unwrap()
            .head_repo
            .unwrap()
            .as_str(),
        "bitbucket.internal.example/Fork/Worker"
    );
    server.abort();
}
