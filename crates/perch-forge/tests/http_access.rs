//! Integration tests for `ForgeHttpClient`, `TokenProvider`, and
//! `AccessHeaderProvider` against a local mock HTTP server.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use perch_core::{
    ForgeAccessConfig, ForgeAuthConfig, ForgeConfig, ForgeId, ForgeKind, GitProtocol,
};
use perch_forge::{ForgeError, ForgeHttpClient, TokenScheme};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn start_mock_server<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
where
    F: Fn(String) -> String + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let resp = h(req);
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}"), task)
}

#[tokio::test]
async fn access_header_is_cached_and_sent_with_gitlab_private_token() {
    let seen_requests = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&seen_requests);
    let (base, server) = start_mock_server(move |req| {
        seen_clone.fetch_add(1, Ordering::SeqCst);
        assert!(req.to_ascii_lowercase().contains("private-token: glpat-123"));
        assert!(req
            .to_ascii_lowercase()
            .contains("cf-access-token: access-jwt-1"));
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 14\r\n\r\n{\"ok\":\"hello\"}"
            .to_string()
    })
    .await;

    let counter_file = tempfile::NamedTempFile::new().unwrap();
    let counter_path = counter_file.path().to_str().unwrap().to_string();
    let script = format!("echo x >> '{counter_path}'; printf 'access-jwt-1'");

    let cfg = ForgeConfig {
        id: ForgeId::new("work-gitlab"),
        kind: ForgeKind::GitLab,
        host: "127.0.0.1".into(),
        api_url: Some(base.clone()),
        graphql_url: None,
        git_protocol: GitProtocol::Ssh,
        auth: ForgeAuthConfig {
            token_env: vec![],
            token_command: vec![],
            token: Some("glpat-123".into()),
        },
        access: Some(ForgeAccessConfig {
            header_name: Some("cf-access-token".into()),
            header_command: vec!["sh".into(), "-c".into(), script],
            headers_json_command: vec![],
            ttl_secs: 300,
            remediation: None,
        }),
        tls: None,
    };

    let client = ForgeHttpClient::from_config(&cfg, TokenScheme::GitLabPrivateToken).unwrap();
    let v1: serde_json::Value = client
        .get_json(&format!("{base}/api/v4/user"))
        .await
        .unwrap();
    let v2: serde_json::Value = client
        .get_json(&format!("{base}/api/v4/user"))
        .await
        .unwrap();
    assert_eq!(v1["ok"], "hello");
    assert_eq!(v2["ok"], "hello");
    assert_eq!(seen_requests.load(Ordering::SeqCst), 2);

    // Command ran only once because the access header was cached for ttl_secs.
    let runs = std::fs::read_to_string(&counter_path)
        .unwrap()
        .lines()
        .count();
    assert_eq!(runs, 1);
    server.abort();
}

#[tokio::test]
async fn sso_redirect_invalidates_cached_access_header_and_surfaces_access_expired() {
    let (base, server) = start_mock_server(|_req| {
        "HTTP/1.1 302 Found\r\nLocation: https://team.cloudflareaccess.com/cdn-cgi/access/login/gitlab\r\nContent-Length: 0\r\n\r\n"
            .to_string()
    })
    .await;

    let counter_file = tempfile::NamedTempFile::new().unwrap();
    let counter_path = counter_file.path().to_str().unwrap().to_string();
    let script = format!("echo x >> '{counter_path}'; printf 'stale-jwt'");

    let cfg = ForgeConfig {
        id: ForgeId::new("work-gitlab"),
        kind: ForgeKind::GitLab,
        host: "gitlab.internal.example".into(),
        api_url: Some(base.clone()),
        graphql_url: None,
        git_protocol: GitProtocol::Ssh,
        auth: ForgeAuthConfig {
            token_env: vec![],
            token_command: vec![],
            token: Some("glpat-123".into()),
        },
        access: Some(ForgeAccessConfig {
            header_name: Some("cf-access-token".into()),
            header_command: vec!["sh".into(), "-c".into(), script],
            headers_json_command: vec![],
            ttl_secs: 300,
            remediation: Some(
                "Run `cloudflared access login https://gitlab.internal.example`".into(),
            ),
        }),
        tls: None,
    };

    let client = ForgeHttpClient::from_config(&cfg, TokenScheme::GitLabPrivateToken).unwrap();
    let err = client
        .get_json::<serde_json::Value>(&format!("{base}/api/v4/user"))
        .await
        .unwrap_err();
    match err {
        ForgeError::AccessExpired {
            forge,
            host,
            remediation,
        } => {
            assert_eq!(forge.as_str(), "work-gitlab");
            assert_eq!(host, "gitlab.internal.example");
            assert!(remediation.contains("cloudflared access login"));
        }
        other => panic!("expected AccessExpired, got {other:?}"),
    }

    // Initial fetch + one refresh retry = 2 executions.
    let runs = std::fs::read_to_string(&counter_path)
        .unwrap()
        .lines()
        .count();
    assert_eq!(runs, 2);
    server.abort();
}

#[tokio::test]
async fn hanging_access_command_times_out_cleanly() {
    let cfg = ForgeConfig {
        id: ForgeId::new("work-gitlab"),
        kind: ForgeKind::GitLab,
        host: "gitlab.internal.example".into(),
        api_url: None,
        graphql_url: None,
        git_protocol: GitProtocol::Ssh,
        auth: ForgeAuthConfig::default(),
        access: Some(ForgeAccessConfig {
            header_name: Some("cf-access-token".into()),
            header_command: vec!["sh".into(), "-c".into(), "sleep 30".into()],
            headers_json_command: vec![],
            ttl_secs: 300,
            remediation: None,
        }),
        tls: None,
    };

    let client = ForgeHttpClient::from_config(&cfg, TokenScheme::GitLabPrivateToken)
        .unwrap()
        .with_command_timeout(Duration::from_millis(150));

    let err = client
        .get_json::<serde_json::Value>("http://127.0.0.1:1/api/v4/user")
        .await
        .unwrap_err();
    assert!(
        err.is_access_expired(),
        "expected AccessExpired, got {err:?}"
    );
}

#[tokio::test]
async fn rate_limit_429_preserves_retry_after() {
    let (base, server) = start_mock_server(|_req| {
        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 45\r\nContent-Length: 0\r\n\r\n".to_string()
    })
    .await;

    let cfg = ForgeConfig {
        id: ForgeId::new("work-gitlab"),
        kind: ForgeKind::GitLab,
        host: "127.0.0.1".into(),
        api_url: Some(base.clone()),
        graphql_url: None,
        git_protocol: GitProtocol::Ssh,
        auth: ForgeAuthConfig::default(),
        access: None,
        tls: None,
    };

    let client = ForgeHttpClient::from_config(&cfg, TokenScheme::Bearer).unwrap();
    let err = client
        .get_json::<serde_json::Value>(&format!("{base}/api"))
        .await
        .unwrap_err();
    match err {
        ForgeError::RateLimited {
            retry_after_secs, ..
        } => assert_eq!(retry_after_secs, Some(45)),
        other => panic!("expected RateLimited, got {other:?}"),
    }
    server.abort();
}
