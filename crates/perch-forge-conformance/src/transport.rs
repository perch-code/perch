//! Exercise the actual adapter and its configured HTTP transport on loopback.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use perch_core::{
    ForgeAccessConfig, ForgeAuthConfig, ForgeConfig, ForgeConnectionConfig, ForgeId, ForgeKind,
    ForgeRouteConfig, GitProtocol,
};
use perch_forge::{Forge, ForgeError};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

async fn request(socket: &mut TcpStream) -> (String, bool, bool) {
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let mut request = line.split_whitespace();
    assert_eq!(request.next(), Some("GET"));
    let path = request.next().unwrap().to_owned();
    let mut primary = false;
    let mut corporate = false;
    loop {
        line.clear();
        if reader.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
            break;
        }
        let (name, value) = line.trim_end().split_once(':').unwrap();
        if name.eq_ignore_ascii_case("authorization") || name.eq_ignore_ascii_case("private-token")
        {
            assert!(value.trim().ends_with("fixture-secret-primary"));
            primary = true;
        } else if name.eq_ignore_ascii_case("x-perch-corp") {
            assert_eq!(value.trim(), "fixture-secret-access");
            corporate = true;
        } else {
            assert!(!value.contains("fixture-secret"));
        }
    }
    (path, primary, corporate)
}

async fn reply(socket: &mut TcpStream, status: &str, headers: &str, body: &str) {
    socket
        .write_all(
            format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
            .as_bytes(),
        )
        .await
        .unwrap();
}

/// Run the same error normalization and media credential isolation checks against
/// an adapter configured with this fixture's API origin.
pub async fn assert_transport_contract<F: Forge>(
    kind: ForgeKind,
    viewer_path: &'static str,
    build: impl FnOnce(&ForgeConfig) -> Result<F, ForgeError>,
) {
    let api = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_addr = api.local_addr().unwrap();
    let media = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let media_url = format!("http://{}/external", media.local_addr().unwrap());
    let external = media_url.clone();

    // One request goes directly to this origin and one follows an authenticated redirect.
    let cdn = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut socket, _) = media.accept().await.unwrap();
            let (path, primary, corporate) = request(&mut socket).await;
            assert_eq!(path, "/external");
            assert!(
                !primary && !corporate,
                "a credential was sent to an external origin"
            );
            reply(
                &mut socket,
                "200 OK",
                "Content-Type: image/png\r\n",
                "fixture image",
            )
            .await;
        }
    });

    let mode = Arc::new(AtomicUsize::new(0));
    let current = mode.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = api.accept().await.unwrap();
            let (path, primary, corporate) = request(&mut socket).await;
            assert!(
                primary && corporate,
                "configured origin must receive both credentials"
            );
            if path == "/api/asset" {
                reply(
                    &mut socket,
                    "302 Found",
                    &format!("Location: {external}\r\n"),
                    "",
                )
                .await;
                return;
            }
            assert_eq!(path, viewer_path);
            let (status, body) = match current.load(Ordering::Acquire) {
                0 => ("401 Unauthorized", "{}"),
                1 => ("403 Forbidden", "{}"),
                2 => ("404 Not Found", "{}"),
                3 => ("409 Conflict", "{}"),
                4 => ("429 Too Many Requests", "{}"),
                5 => ("200 OK", "<html>login</html>"),
                6 => ("200 OK", "{invalid"),
                _ => unreachable!(),
            };
            let headers = if status.starts_with("429") {
                "Retry-After: 11\r\nContent-Type: application/json\r\n"
            } else if body.starts_with("<html>") {
                "Content-Type: text/html\r\n"
            } else {
                "Content-Type: application/json\r\n"
            };
            reply(&mut socket, status, headers, body).await;
        }
    });
    let cfg = ForgeConfig {
        id: ForgeId::new("transport-fixture").unwrap(),
        connection: ForgeConnectionConfig {
            kind,
            host: "forge.example.test".into(),
            ssh_port: None,
            ssh_user: None,
            web_base_path: None,
            api_url: Some(format!("http://{api_addr}/api")),
            graphql_url: Some(format!("http://{api_addr}/graphql")),
            connect_timeout_secs: Some(3),
            request_timeout_secs: Some(5),
            git_protocol: GitProtocol::Https,
            auth: ForgeAuthConfig {
                token: Some("fixture-secret-primary".into()),
                ..Default::default()
            },
            access: Some(ForgeAccessConfig {
                header_name: Some("x-perch-corp".into()),
                header_command: vec!["printf".into(), "fixture-secret-access".into()],
                headers_json_command: Vec::new(),
                ttl_secs: 100,
                remediation: Some("sign in again".into()),
            }),
            tls: None,
            ambient_discovery: false,
            login_shell_fallback: false,
        },
        routing: ForgeRouteConfig::default(),
    };
    let forge = build(&cfg).expect("construct adapter using the configured origin");
    // The rate-limit response activates a client-wide cooldown on GitHub.
    for stage in [0, 1, 2, 3, 5, 6, 4] {
        mode.store(stage, Ordering::Release);
        let err = forge.viewer().await.unwrap_err();
        let expected = match (&err, stage) {
            (ForgeError::Unauthorized { forge }, 0) => forge == &cfg.id,
            (ForgeError::Forbidden(_), 1)
            | (ForgeError::NotFound(_), 2)
            | (ForgeError::Conflict(_), 3) => true,
            (
                ForgeError::RateLimited {
                    forge,
                    retry_after_secs: Some(11),
                    ..
                },
                4,
            ) => forge == &cfg.id,
            (ForgeError::AccessExpired { forge, .. }, 5) => forge == &cfg.id,
            (ForgeError::Decode(_), 6) => true,
            _ => false,
        };
        assert!(
            expected,
            "unexpected viewer error at stage {stage}: {err:?}"
        );
    }
    assert!(!forge.authenticates_media(&media_url));
    assert_eq!(
        forge.fetch_media(&media_url).await.unwrap(),
        b"fixture image"
    );
    assert_eq!(
        forge
            .fetch_media(&format!("http://{api_addr}/api/asset"))
            .await
            .unwrap(),
        b"fixture image"
    );
    server.await.unwrap();
    cdn.await.unwrap();
}
