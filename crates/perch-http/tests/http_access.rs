//! Integration tests for `HttpClient`, `TokenProvider`, and
//! `AccessHeaderProvider` against a local mock HTTP server.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use perch_core::{
    ForgeAccessConfig, ForgeAuthConfig, ForgeConfig, ForgeConnectionConfig, ForgeId, ForgeKind,
    ForgeRouteConfig, GitProtocol,
};
use perch_http::{AuthScheme, HttpClient, HttpError};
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
        id: ForgeId::new("work-gitlab").expect("valid forge ID"),
        connection: ForgeConnectionConfig {
            kind: ForgeKind::GitLab,
            host: "127.0.0.1".into(),
            plain_http: None,
            api_url: Some(base.clone()),
            graphql_url: None,
            connect_timeout_secs: None,
            request_timeout_secs: None,
            git_protocol: GitProtocol::Ssh,
            ssh_port: None,
            ssh_user: None,
            web_base_path: None,
            auth: ForgeAuthConfig {
                basic_username: None,
                token: Some("glpat-123".into()),
                ..Default::default()
            },
            access: Some(ForgeAccessConfig {
                header_name: Some("cf-access-token".into()),
                header_command: vec!["sh".into(), "-c".into(), script],
                headers_json_command: vec![],
                ttl_secs: 300,
                remediation: None,
            }),
            tls: None,
            ambient_discovery: false,
            login_shell_fallback: false,
        },
        routing: ForgeRouteConfig::default(),
    };

    let client = HttpClient::new(
        &cfg,
        AuthScheme::Header {
            name: http::HeaderName::from_static("private-token"),
        },
        &[&base],
    )
    .unwrap();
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
        id: ForgeId::new("work-gitlab").expect("valid forge ID"),
        connection: ForgeConnectionConfig {
            kind: ForgeKind::GitLab,
            host: "gitlab.internal.example".into(),
            plain_http: None,
            api_url: Some(base.clone()),
            graphql_url: None,
            connect_timeout_secs: None,
            request_timeout_secs: None,
            git_protocol: GitProtocol::Ssh,
            ssh_port: None,
            ssh_user: None,
            web_base_path: None,
            auth: ForgeAuthConfig {
                basic_username: None,
                token: Some("glpat-123".into()),
                ..Default::default()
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
            ambient_discovery: false,
            login_shell_fallback: false,
        },
        routing: ForgeRouteConfig::default(),
    };

    let client = HttpClient::new(
        &cfg,
        AuthScheme::Header {
            name: http::HeaderName::from_static("private-token"),
        },
        &[&base],
    )
    .unwrap();
    let err = client
        .get_json::<serde_json::Value>(&format!("{base}/api/v4/user"))
        .await
        .unwrap_err();
    match err {
        HttpError::AccessExpired {
            provider,
            host,
            remediation,
        } => {
            assert_eq!(provider.as_str(), "work-gitlab");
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
        id: ForgeId::new("work-gitlab").expect("valid forge ID"),
        connection: ForgeConnectionConfig {
            kind: ForgeKind::GitLab,
            host: "gitlab.internal.example".into(),
            plain_http: None,
            api_url: None,
            graphql_url: None,
            connect_timeout_secs: None,
            request_timeout_secs: None,
            git_protocol: GitProtocol::Ssh,
            ssh_port: None,
            ssh_user: None,
            web_base_path: None,
            auth: ForgeAuthConfig::default(),
            access: Some(ForgeAccessConfig {
                header_name: Some("cf-access-token".into()),
                header_command: vec!["sh".into(), "-c".into(), "sleep 30".into()],
                headers_json_command: vec![],
                ttl_secs: 300,
                remediation: None,
            }),
            tls: None,
            ambient_discovery: false,
            login_shell_fallback: false,
        },
        routing: ForgeRouteConfig::default(),
    };

    let client = HttpClient::new(&cfg, AuthScheme::Bearer, &["http://127.0.0.1:1"])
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
        id: ForgeId::new("work-gitlab").expect("valid forge ID"),
        connection: ForgeConnectionConfig {
            kind: ForgeKind::GitLab,
            host: "127.0.0.1".into(),
            plain_http: None,
            api_url: Some(base.clone()),
            graphql_url: None,
            connect_timeout_secs: None,
            request_timeout_secs: None,
            git_protocol: GitProtocol::Ssh,
            ssh_port: None,
            ssh_user: None,
            web_base_path: None,
            auth: ForgeAuthConfig::default(),
            access: None,
            tls: None,
            ambient_discovery: false,
            login_shell_fallback: false,
        },
        routing: ForgeRouteConfig::default(),
    };

    let client = HttpClient::new(&cfg, AuthScheme::Bearer, &[&base]).unwrap();
    let err = client
        .get_json::<serde_json::Value>(&format!("{base}/api"))
        .await
        .unwrap_err();
    match err {
        HttpError::RateLimited {
            retry_after_secs, ..
        } => assert_eq!(retry_after_secs, Some(45)),
        other => panic!("expected RateLimited, got {other:?}"),
    }
    server.abort();
}

fn configured(base: &str) -> ForgeConfig {
    ForgeConfig {
        id: ForgeId::new("work").expect("valid forge ID"),
        connection: ForgeConnectionConfig {
            kind: ForgeKind::GitHub,
            host: "internal.example".into(),
            plain_http: None,
            api_url: Some(base.to_owned()),
            graphql_url: None,
            connect_timeout_secs: None,
            request_timeout_secs: None,
            git_protocol: GitProtocol::Https,
            ssh_port: None,
            ssh_user: None,
            web_base_path: None,
            auth: ForgeAuthConfig {
                token: Some("api-secret".into()),
                ..Default::default()
            },
            access: None,
            tls: None,
            ambient_discovery: false,
            login_shell_fallback: false,
        },
        routing: ForgeRouteConfig::default(),
    }
}

#[tokio::test]
async fn denied_data_center_media_preserves_the_authenticated_account() {
    let (base, server) = start_mock_server(|request| {
        if request.starts_with("GET /restricted") {
            "HTTP/1.1 401 Unauthorized\r\nX-AUSERNAME: alice%40example.org\r\nContent-Length: 0\r\n\r\n".into()
        } else if request.starts_with("GET /anonymous") {
            "HTTP/1.1 401 Unauthorized\r\nX-AUSERNAME: anonymous\r\nContent-Length: 0\r\n\r\n".into()
        } else {
            assert!(request.to_lowercase().contains("authorization: bearer api-secret"));
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".into()
        }
    })
    .await;
    let client = HttpClient::new(&configured(&base), AuthScheme::Bearer, &[&base])
        .unwrap()
        .with_bitbucket_dc_permissions();
    client.get_json::<serde_json::Value>(&base).await.unwrap();
    let version = client.credential_version().unwrap();
    let restricted = format!("{base}/restricted");
    assert!(matches!(
        client.get_json::<serde_json::Value>(&restricted).await,
        Err(HttpError::Forbidden(_))
    ));
    assert!(matches!(
        client.fetch_media(&restricted, 1024).await,
        Err(HttpError::Forbidden(_))
    ));
    assert!(matches!(
        client.fetch_media(&format!("{base}/anonymous"), 1024).await,
        Err(HttpError::Unauthorized { .. })
    ));
    assert_eq!(client.credential_version(), Some(version));
    client
        .send_for_credentials(http::Method::POST, &base, None, version)
        .await
        .unwrap();
    assert!(matches!(
        client
            .get_json::<serde_json::Value>(&format!("{base}/anonymous"))
            .await,
        Err(HttpError::Unauthorized { .. })
    ));
    assert!(client.credential_version().is_none());
    server.abort();
}

#[tokio::test]
async fn media_cannot_reach_an_untrusted_loopback_origin_even_after_a_redirect() {
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let (cdn, cdn_server) = start_mock_server(move |request| {
        let request = request.to_ascii_lowercase();
        assert!(!request.contains("authorization:"));
        assert!(!request.contains("x-corporate-access:"));
        assert!(!request.contains("application/json"));
        seen.fetch_add(1, Ordering::SeqCst);
        "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nimg".into()
    })
    .await;
    let redirect =
        format!("HTTP/1.1 302 Found\r\nLocation: {cdn}/image\r\nContent-Length: 0\r\n\r\n");
    let (base, source) = start_mock_server(move |request| {
        let request = request.to_ascii_lowercase();
        assert!(request.contains("authorization: bearer api-secret"));
        assert!(request.contains("x-corporate-access: access-secret"));
        redirect.clone()
    })
    .await;
    let mut cfg = configured(&base);
    cfg.connection.access = Some(ForgeAccessConfig {
        header_name: Some("x-corporate-access".into()),
        header_command: vec!["sh".into(), "-c".into(), "printf access-secret".into()],
        headers_json_command: vec![],
        ttl_secs: 300,
        remediation: None,
    });
    let client = HttpClient::new(&cfg, AuthScheme::Bearer, &[&base]).unwrap();
    assert!(matches!(
        client.fetch_media(&base, 3).await,
        Err(HttpError::InvalidRequest(_))
    ));
    assert!(matches!(
        client.fetch_media(&cdn, 3).await,
        Err(HttpError::InvalidRequest(_))
    ));
    let err = client
        .get_json::<serde_json::Value>(&base)
        .await
        .unwrap_err();
    assert!(err.is_access_expired());
    assert_eq!(count.load(Ordering::SeqCst), 0);
    source.abort();
    cdn_server.abort();
}

#[tokio::test]
async fn public_media_does_not_load_the_private_client_identity_or_run_auth_helpers() {
    use perch_core::ForgeTlsConfig;
    let (cdn, server) = start_mock_server(|request| {
        assert!(!request.to_lowercase().contains("authorization:"));
        "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx".into()
    })
    .await;
    let origin = "https://internal.example";
    let mut cfg = configured(origin);
    let missing = tempfile::tempdir().unwrap().path().join("missing");
    cfg.connection.tls = Some(ForgeTlsConfig {
        ca_cert: None,
        client_cert: Some(missing.clone()),
        client_key: Some(missing.clone()),
    });
    cfg.connection.auth = ForgeAuthConfig {
        token_command: vec![missing.to_string_lossy().into_owned()],
        ..Default::default()
    };
    let client = HttpClient::new(&cfg, AuthScheme::Bearer, &[origin]).unwrap();
    assert!(matches!(
        client.fetch_media(&cdn, 100).await,
        Err(HttpError::InvalidRequest(_))
    ));
    assert!(matches!(
        client.fetch_media(origin, 100).await,
        Err(HttpError::InvalidRequest(_))
    ));
    server.abort();
}

#[tokio::test]
async fn conditional_responses_redirects_and_methods_keep_their_protocol_meaning() {
    let (base, server)=start_mock_server(|req| {
        let req=req.to_ascii_lowercase();
        assert_eq!(req.lines().filter(|line|line.starts_with("accept:")).count(),1);
        if req.starts_with("get /old ") {
            return "HTTP/1.1 301 Moved Permanently\r\nLocation: /current\r\nContent-Length: 0\r\n\r\n".into();
        }
        if req.starts_with("get /current ") {
            assert!(req.contains("if-none-match: old"));
            return "HTTP/1.1 304 Not Modified\r\nETag: old\r\n\r\n".into();
        }
        assert!(["put / ","patch / ","delete / "].iter().any(|prefix|req.starts_with(prefix)));
        "HTTP/1.1 204 No Content\r\n\r\n".into()
    }).await;
    let client = HttpClient::new(&configured(&base), AuthScheme::Bearer, &[&base]).unwrap();
    let changed = client
        .send(
            http::Method::GET,
            &format!("{base}/old"),
            None,
            &[("accept", "application/json"), ("if-none-match", "old")],
        )
        .await
        .unwrap();
    assert_eq!(changed.status, http::StatusCode::NOT_MODIFIED);
    assert_eq!(changed.headers["etag"], "old");
    client.put_json::<_, ()>(&base, &10).await.unwrap();
    client.patch_json::<_, ()>(&base, &12).await.unwrap();
    assert_eq!(
        client.delete(&base).await.unwrap().status,
        http::StatusCode::NO_CONTENT
    );
    server.abort();
}

#[tokio::test]
async fn token_refresh_retries_once_and_uses_the_new_generation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token");
    std::fs::write(&path, "old").unwrap();
    let next = path.clone();
    let seen = Arc::new(AtomicUsize::new(0));
    let calls = seen.clone();
    let (base, server) = start_mock_server(move |request| {
        let i = calls.fetch_add(1, Ordering::SeqCst);
        let request = request.to_lowercase();
        if i == 0 {
            assert!(request.contains("authorization: bearer old"));
            assert!(request.contains("if-none-match: old-etag"));
            std::fs::write(&next, "new").unwrap();
            return "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".into();
        }
        assert!(request.contains("authorization: bearer new"));
        assert!(!request.contains("if-none-match"));
        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntrue".into()
    })
    .await;
    let mut cfg = configured(&base);
    cfg.connection.auth = ForgeAuthConfig {
        token_command: vec!["cat".into(), path.to_string_lossy().into_owned()],
        ..Default::default()
    };
    let client = HttpClient::new(&cfg, AuthScheme::Bearer, &[&base]).unwrap();
    let response = client
        .send(
            http::Method::GET,
            &base,
            None,
            &[("if-none-match", "old-etag")],
        )
        .await
        .unwrap();
    assert_eq!(response.body.as_ref(), b"true");
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn a_json_401_refreshes_changed_proxy_headers_without_replaying_unchanged_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proxy-session");
    std::fs::write(&path, "old").unwrap();
    let next = path.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let (base, server) = start_mock_server(move |request| {
        let attempt = count.fetch_add(1, Ordering::SeqCst);
        let header = if attempt == 0 {
            "x-session: old"
        } else {
            "x-session: new"
        };
        assert!(request.to_ascii_lowercase().contains(header));
        if attempt == 3 {
            return "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntrue".into();
        }
        std::fs::write(&next, "new").unwrap();
        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}"
            .into()
    })
    .await;
    let mut cfg = configured(&base);
    cfg.connection.access = Some(ForgeAccessConfig {
        header_name: Some("X-Session".into()),
        header_command: vec!["cat".into(), path.to_string_lossy().into_owned()],
        headers_json_command: vec![],
        ttl_secs: 300,
        remediation: None,
    });
    let client = HttpClient::new(&cfg, AuthScheme::Bearer, &[&base]).unwrap();
    assert!(matches!(
        client.get_json::<bool>(&base).await,
        Err(HttpError::Unauthorized { .. })
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(matches!(
        client.get_json::<bool>(&base).await,
        Err(HttpError::Unauthorized { .. })
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(client.credential_version().is_none());
    assert!(client.get_json::<bool>(&base).await.unwrap());
    assert!(client.credential_version().is_some());
    server.abort();
}

#[tokio::test]
async fn streaming_limits_and_error_classification() {
    let (base,server)=start_mock_server(|req| {
        if req.starts_with("GET /image ") {
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nimg\r\n0\r\n\r\n".into()
        } else if req.starts_with("GET /login200 ") {
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 7\r\n\r\n<html/>".into()
        } else if req.starts_with("GET /limited ") {
            "HTTP/1.1 403 Forbidden\r\nRetry-After: Sun, 06 Nov 1994 08:49:37 GMT\r\nRateLimit-Reset: 1000\r\nContent-Length: 0\r\n\r\n".into()
        } else {
            format!("HTTP/1.1 403 Forbidden\r\nContent-Length: 8192\r\n\r\n{}", "x".repeat(8192))
        }
    }).await;
    let client = HttpClient::new(&configured(&base), AuthScheme::Bearer, &[&base]).unwrap();
    assert!(matches!(
        client.fetch_media(&format!("{base}/image"), 2).await,
        Err(HttpError::InvalidRequest(_))
    ));
    assert!(matches!(
        client.get_json::<bool>(&format!("{base}/login200")).await,
        Err(HttpError::AccessExpired { .. })
    ));
    assert!(matches!(
        client.get_json::<bool>(&format!("{base}/limited")).await,
        Err(HttpError::RateLimited {
            retry_after_secs: Some(0),
            reset_epoch: Some(1000),
            ..
        })
    ));
    assert!(
        matches!(client.get_json::<bool>(&format!("{base}/denied")).await,Err(HttpError::Forbidden(body)) if body.len()==4096)
    );
    server.abort();
}

#[tokio::test]
async fn only_replayable_reads_retry_transient_errors() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = attempts.clone();
    let (api, server) = start_mock_server(move |req| {
        let attempt = count.fetch_add(1, Ordering::SeqCst);
        let request = req.to_ascii_lowercase();
        let encoding = request
            .lines()
            .find(|line| line.starts_with("accept-encoding:"))
            .unwrap();
        for codec in ["br", "gzip", "deflate"] {
            assert!(encoding.contains(codec));
        }
        if attempt == 0 {
            // Some proxies close in the middle of their error response.
            "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 99\r\n\r\npartial".into()
        } else if attempt == 2 {
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntrue".into()
        } else {
            "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n".into()
        }
    })
    .await;
    let client = HttpClient::new(&configured(&api), AuthScheme::Bearer, &[&api]).unwrap();
    assert!(client.get_json::<bool>(&api).await.unwrap());
    assert!(matches!(
        client.post_json::<_, bool>(&api, &true).await,
        Err(HttpError::Status { status: 502, .. })
    ));
    assert_eq!(attempts.load(Ordering::SeqCst), 4);
    server.abort();
}

#[tokio::test]
async fn request_deadline_bounds_an_entire_retryable_call() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let attempts = Arc::new(AtomicUsize::new(0));
    let seen = attempts.clone();
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            seen.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let _hold = socket;
                tokio::time::sleep(Duration::from_secs(2)).await;
            });
        }
    });
    let mut cfg = configured(&api);
    cfg.connection.request_timeout_secs = Some(1);
    let client = HttpClient::new(&cfg, AuthScheme::Bearer, &[&api]).unwrap();
    assert!(matches!(
        client.get_json::<bool>(&api).await,
        Err(HttpError::Network(_))
    ));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn basic_credentials_and_oversized_declared_media() {
    let (api, server) = start_mock_server(|req| {
        let encoded = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            "account:api-secret",
        );
        assert!(req.contains(&format!("Basic {encoded}")));
        "HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\n\r\n".into()
    })
    .await;
    let client = HttpClient::new(
        &configured(&api),
        AuthScheme::Basic {
            username: "account".into(),
        },
        &[&api],
    )
    .unwrap();
    assert!(matches!(
        client.fetch_media(&api, usize::MAX).await,
        Err(HttpError::InvalidRequest(_))
    ));
    server.abort();
}

#[tokio::test]
async fn viewer_specific_write_never_replays_with_a_refreshed_account() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("account");
    std::fs::write(&path, "old").unwrap();
    let next = path.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let (base, server) = start_mock_server(move |req| {
        assert!(req.to_lowercase().contains("authorization: bearer old"));
        seen.fetch_add(1, Ordering::SeqCst);
        if req.starts_with("DELETE ") {
            std::fs::write(&next, "new").unwrap();
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".into()
        } else {
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".into()
        }
    })
    .await;
    let mut cfg = configured(&base);
    cfg.connection.auth = ForgeAuthConfig {
        token_command: vec!["cat".into(), path.to_string_lossy().into_owned()],
        ..Default::default()
    };
    let client = HttpClient::new(&cfg, AuthScheme::Bearer, &[&base]).unwrap();
    client
        .send(http::Method::GET, &base, None, &[])
        .await
        .unwrap();
    let version = client.credential_version().unwrap();
    assert!(matches!(
        client
            .send_for_credentials(http::Method::DELETE, &base, None, version)
            .await,
        Err(HttpError::Conflict(_))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn require_auth_refuses_api_requests_before_http_and_allows_anonymous_git() {
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let (base, server) = start_mock_server(move |_req| {
        seen.fetch_add(1, Ordering::SeqCst);
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".into()
    })
    .await;

    let mut cfg = configured(&base);
    cfg.connection.auth = ForgeAuthConfig::default();
    cfg.connection.ambient_discovery = true;

    let client = HttpClient::new(&cfg, AuthScheme::Bearer, &[&base])
        .unwrap()
        .require_auth();

    let err = client
        .get_json::<serde_json::Value>(&format!("{base}/user"))
        .await
        .unwrap_err();
    assert!(matches!(err, HttpError::Unconfigured { .. }), "{err:?}");
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    // Anonymous Git transport credentials remain available without error.
    let creds = client.resolve_credentials().await.unwrap();
    assert!(creds.token.is_none());
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn rejected_glab_token_triggers_one_host_scoped_refresh_before_retry() {
    use std::os::unix::fs::PermissionsExt;
    for ambient in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let glab = dir.path().join("glab");
        std::fs::write(dir.path().join("token"), "old").unwrap();
        std::fs::write(
            &glab,
            r#"#!/bin/sh
set -eu
cd "${0%/*}"
echo "$*" >> calls
case "$*" in
    'auth git-credential get')
        read -r protocol && [ "$protocol" = protocol=https ] || exit 1
        read -r host && [ "$host" = host=corp.example ] || exit 1
        read -r end && [ -z "$end" ] || exit 1
        printf 'username=oauth2\npassword=%s\n' "$(cat token)" ;;
    'config get token --host corp.example') cat token ;;
    'auth status --hostname corp.example') printf new > token ;;
    *) exit 1 ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&glab, std::fs::Permissions::from_mode(0o755)).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let (base, server) = start_mock_server(move |request| {
            let index = count.fetch_add(1, Ordering::SeqCst);
            let request = request.to_ascii_lowercase();
            let token = if index == 0 { "old" } else { "new" };
            assert!(request.contains(&format!("authorization: bearer {token}")));
            if index == 1 || index == 3 {
                "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ntrue".into()
            } else {
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".into()
            }
        })
        .await;
        let mut cfg = configured(&base);
        cfg.connection.kind = ForgeKind::GitLab;
        cfg.connection.host = "corp.example".into();
        cfg.connection.ambient_discovery = ambient;
        if !ambient {
            cfg.connection.access = Some(ForgeAccessConfig {
                header_name: Some("X-Session".into()),
                header_command: vec!["printf".into(), "fixed-session".into()],
                headers_json_command: vec![],
                ttl_secs: 300,
                remediation: None,
            });
        }
        cfg.connection.auth = ForgeAuthConfig {
            token_command: vec![
                glab.to_str().unwrap().into(),
                "config".into(),
                "get".into(),
                "token".into(),
                "--host".into(),
                "corp.example".into(),
            ],
            ..Default::default()
        };
        let client = HttpClient::new(&cfg, AuthScheme::Bearer, &[&base]).unwrap();
        client.resolve_credentials().await.unwrap();
        assert_eq!(client.credential_source().as_deref(), Some("glab"));
        let before = client.credential_version();
        assert!(client.get_json::<bool>(&base).await.unwrap());
        let after = client.credential_version();
        assert_ne!(after, before);
        assert!(matches!(
            client.get_json::<bool>(&base).await,
            Err(HttpError::Unauthorized { .. })
        ));
        assert!(
            client.credential_version().is_none(),
            "rejected token cannot authorize a cached viewer"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let get = if ambient {
            "auth git-credential get"
        } else {
            "config get token --host corp.example"
        };
        let status = "auth status --hostname corp.example";
        let helper_calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
        assert_eq!(
            helper_calls.lines().collect::<Vec<_>>(),
            [get, status, get, status, get]
        );
        assert!(matches!(
            client
                .send_for_credentials(http::Method::DELETE, &base, None, after.unwrap())
                .await,
            Err(HttpError::Conflict(_))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        // Re-verifying the same credential restores its original revision.
        assert!(client.get_json::<bool>(&base).await.unwrap());
        assert_eq!(client.credential_version(), after);
        assert!(matches!(
            client.get_json::<bool>(&base).await,
            Err(HttpError::Unauthorized { .. })
        ));
        // A new login also fixes callers (such as Git) that only resolve credentials.
        std::fs::write(dir.path().join("token"), "signed-in-again").unwrap();
        let creds = client.resolve_credentials().await.unwrap();
        assert_eq!(creds.token.unwrap().expose(), "signed-in-again");
        assert_ne!(client.credential_version(), after);
        server.abort();
    }
}

#[tokio::test]
async fn api_response_size_is_bounded() {
    let (base, server) =
        start_mock_server(|_| "HTTP/1.1 200 OK\r\nContent-Length: 67108865\r\n\r\n".into()).await;
    let client = HttpClient::new(&configured(&base), AuthScheme::Bearer, &[&base]).unwrap();
    assert!(matches!(
        client.get_json::<serde_json::Value>(&base).await,
        Err(HttpError::InvalidRequest(_))
    ));
    server.abort();
}

#[tokio::test]
async fn size_limit_counts_decoded_bytes() {
    // A gzip member containing 128 spaces fits under the 32-byte wire limit.
    const GZIP: &[u8] = &[
        31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 83, 80, 24, 88, 0, 0, 207, 70, 155, 55, 128, 0, 0, 0,
    ];
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 4096];
        assert!(stream.read(&mut request).await.unwrap() > 0);
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
            GZIP.len()
        );
        stream.write_all(headers.as_bytes()).await.unwrap();
        stream.write_all(GZIP).await.unwrap();
    });
    let client = HttpClient::new(&configured(&url), AuthScheme::Bearer, &[&url]).unwrap();
    assert!(matches!(
        client.fetch_media(&url, 32).await,
        Err(HttpError::InvalidRequest(_))
    ));
    server.await.unwrap();
}
