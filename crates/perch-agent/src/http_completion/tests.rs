use super::*;

use std::collections::BTreeMap;

use perch_core::{Config, ForgeAccessConfig, ForgeTlsConfig};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

struct Request {
    line: String,
    headers: BTreeMap<String, String>,
    body: Value,
}

async fn serve(listener: TcpListener, status: &str, extra: &str, body: &str) -> Request {
    let (socket, _) = listener.accept().await.unwrap();
    serve_request(socket, status, extra, body).await
}

async fn serve_request(
    socket: impl AsyncRead + AsyncWrite + Unpin,
    status: &str,
    extra: &str,
    body: &str,
) -> Request {
    let mut socket = BufReader::new(socket);
    let request = read_request(&mut socket).await;
    let response = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}", body.len());
    socket
        .get_mut()
        .write_all(response.as_bytes())
        .await
        .unwrap();
    request
}

async fn read_request(socket: &mut BufReader<impl AsyncRead + Unpin>) -> Request {
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    let mut headers = BTreeMap::new();
    loop {
        let mut header = String::new();
        socket.read_line(&mut header).await.unwrap();
        if header.trim().is_empty() {
            break;
        }
        let (key, value) = header.split_once(':').unwrap();
        headers.insert(key.to_ascii_lowercase(), value.trim().to_owned());
    }
    let size = headers["content-length"].parse().unwrap();
    let mut payload = vec![0; size];
    socket.read_exact(&mut payload).await.unwrap();
    Request {
        line: line.trim().to_owned(),
        headers,
        body: serde_json::from_slice(&payload).unwrap(),
    }
}

async fn endpoint() -> (String, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    (
        format!("http://{}", listener.local_addr().unwrap()),
        listener,
    )
}

fn config(adapter: &str, base: &str) -> AgentProviderConfig {
    AgentProviderConfig {
        adapter: adapter.into(),
        base_url: Some(base.into()),
        model: Some("gpt-5.2".into()),
        ..Default::default()
    }
}

fn prompt() -> SingleShotSpec {
    SingleShotSpec {
        model: None,
        system: Some("Summarize".into()),
        prompt: "A diff".into(),
        max_tokens: Some(256),
    }
}

#[tokio::test]
async fn openai_headers_reasoning_tokens_and_content_parts() {
    let (base, listener) = endpoint().await;
    let server = tokio::spawn(async move {
        serve(listener,"200 OK","",r#"{"choices":[{"message":{"content":[{"type":"text","text":"Two "},{"type":"text","text":"changes."}]}}]}"#).await
    });
    let provider = HttpCompletionProvider::new(HttpCompletionConfig {
        id: ProviderId::new("work"),
        display_name: "Work".into(),
        dialect: HttpDialect::OpenAi,
        base_url: format!("{base}/mounted/v1/"),
        default_model: " gpt-5.2 ".into(),
        token_env: vec![],
        token: Some("synthetic".into()),
    })
    .unwrap();
    assert_eq!(provider.capabilities(), AgentCapabilities::SINGLE_SHOT_TEXT);
    assert_eq!(provider.default_model(), Some("gpt-5.2"));
    assert_eq!(
        provider.run_single_shot(prompt()).await.unwrap(),
        "Two changes."
    );
    let request = server.await.unwrap();
    assert_eq!(request.line, "POST /mounted/v1/chat/completions HTTP/1.1");
    assert_eq!(request.headers["authorization"], "Bearer synthetic");
    assert_eq!(request.headers["content-type"], "application/json");
    assert_eq!(
        request.body,
        json!({"model":"gpt-5.2","messages":[{"role":"system","content":"Summarize"},{"role":"user","content":"A diff"}],"max_completion_tokens":256})
    );
    let mut overridden = prompt();
    overridden.model = Some("gpt-4o".into());
    let body = provider.request_body(&overridden);
    assert_eq!(body["max_tokens"], 256);
    assert!(body.get("max_completion_tokens").is_none());
    for model in ["o1", "o3-mini", "openai/o4-mini", "gpt-5-codex"] {
        assert!(reasoning_model(model), "{model}");
    }
    assert!(!reasoning_model("gpt-50"));
}

#[cfg(unix)]
#[tokio::test]
async fn anthropic_paths_headers_and_extended_thinking() {
    for (suffix, scheme, header, expected) in [
        ("/cf/anthropic", None, "x-api-key", "gw-token"),
        (
            "/cf/anthropic/v1///",
            Some("bearer"),
            "authorization",
            "Bearer gw-token",
        ),
    ] {
        let (base, listener) = endpoint().await;
        let server = tokio::spawn(async move {
            serve(listener,"200 OK","",r#"{"content":[{"type":"thinking","thinking":"internal"},{"type":"text","text":"First."},{"type":"tool_use","input":{}},{"type":"text","text":" Second."}]}"#).await
        });
        let mut cfg = config("http_anthropic", &format!("{base}{suffix}"));
        cfg.token_env = vec!["PERCH_TEST_MISSING_715232_TOKEN".into()];
        cfg.token_command = vec!["printf".into(), "gw-token".into()];
        cfg.auth_scheme = scheme.map(str::to_owned);
        cfg.access = Some(ForgeAccessConfig {
            header_name: Some("x-gateway-access".into()),
            header_command: vec!["printf".into(), "session".into()],
            headers_json_command: vec![],
            ttl_secs: 60,
            remediation: None,
        });
        let provider = HttpCompletionProvider::from_config("work", &cfg).unwrap();
        assert_eq!(
            provider.run_single_shot(prompt()).await.unwrap(),
            "First. Second."
        );
        let req = server.await.unwrap();
        assert_eq!(req.line, "POST /cf/anthropic/v1/messages HTTP/1.1");
        assert_eq!(req.headers[header], expected);
        assert_eq!(req.headers["anthropic-version"], "2023-06-01");
        assert_eq!(req.headers["x-gateway-access"], "session");
        assert_eq!(req.headers["content-type"], "application/json");
        assert_eq!(
            req.body,
            json!({"model":"gpt-5.2","max_tokens":256,"system":"Summarize","messages":[{"role":"user","content":"A diff"}]})
        );
    }
}

#[test]
fn refusals_and_absent_or_malformed_output_are_errors() {
    let provider = HttpCompletionProvider::from_config(
        "work",
        &config("http_openai", "https://example.org/v1"),
    )
    .unwrap();
    for (value, reason) in [
        (
            json!({"choices":[{"message":{"content":null,"refusal":"cannot"}}]}),
            "refused",
        ),
        (
            json!({"choices":[{"message":{"content":[{"type":"refusal","refusal":"cannot"}]}}]}),
            "refused",
        ),
        (
            json!({"choices":[{"finish_reason":"content_filter","message":{"content":null}}]}),
            "refused",
        ),
        (json!({"choices":[{"message":{"content":null}}]}), "no text"),
        (json!({"choices":[{"message":{"content":"  "}}]}), "no text"),
        (
            json!({"choices":[{"message":{"content":[{"type":"text","text":42}]}}]}),
            "invalid",
        ),
    ] {
        assert!(provider
            .extract_text(&value)
            .unwrap_err()
            .to_string()
            .contains(reason));
    }
    assert_eq!(
        provider
            .extract_text(&json!({"choices":[{"message":{"content":"done"}}]}))
            .unwrap(),
        "done"
    );
}

#[tokio::test]
async fn missing_environment_token_fails_before_a_network_request() {
    let (base, listener) = endpoint().await;
    let mut cfg = config("http_openai", &base);
    cfg.token_env = vec!["PERCH_TEST_MISSING_23394_GATEWAY_TOKEN".into()];
    let provider = HttpCompletionProvider::from_config("work", &cfg).unwrap();
    assert!(
        matches!(provider.run_single_shot(prompt()).await,Err(ProviderError::InvalidConfig{detail,..}) if detail.contains("token_env"))
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(10), listener.accept())
            .await
            .is_err()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn failed_configured_token_command_is_an_actionable_configuration_error() {
    let (base, listener) = endpoint().await;
    let mut cfg = config("http_openai", &base);
    cfg.token_command = vec!["false".into()];
    let provider = HttpCompletionProvider::from_config("work", &cfg).unwrap();
    assert!(
        matches!(provider.run_single_shot(prompt()).await, Err(ProviderError::InvalidConfig{detail,..}) if detail.contains("token_command"))
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(10), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn redirected_prompts_are_never_reposted_and_error_bodies_are_bounded() {
    for (status, extra, expected) in [
        ("307 Temporary Redirect", "Location: /another-app\r\n", 307),
        ("503 Service Unavailable", "", 503),
    ] {
        let (base, listener) = endpoint().await;
        let server =
            tokio::spawn(async move { serve(listener, status, extra, &"X".repeat(16000)).await });
        let provider =
            HttpCompletionProvider::from_config("work", &config("http_openai", &base)).unwrap();
        assert!(
            matches!(provider.run_single_shot(prompt()).await,Err(ProviderError::HttpStatus{status,body,..}) if status==expected && body.len()<=4096)
        );
        let req = server.await.unwrap();
        assert!(!req.headers.contains_key("authorization"));
    }
}

#[tokio::test]
async fn tls_settings_are_used_and_a_missing_ca_fails_closed() {
    let (base, listener) = endpoint().await;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config("http_openai", &base);
    cfg.tls = Some(ForgeTlsConfig {
        ca_cert: Some(dir.path().join("absent.pem")),
        ..Default::default()
    });
    let provider = HttpCompletionProvider::from_config("work", &cfg).unwrap();
    assert!(
        matches!(provider.run_single_shot(prompt()).await,Err(ProviderError::InvalidConfig{detail,..}) if detail.contains("read ca_cert"))
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(10), listener.accept())
            .await
            .is_err()
    );
}

#[test]
fn invalid_gateway_configuration_is_reported_before_use() {
    for (base, model) in [
        ("", "m"),
        ("not a URL", "m"),
        ("file:///tmp/prompt", "m"),
        ("https://alice:secret@example.org", "m"),
        ("https://example.org/?secret=x", "m"),
        ("https://example.org/path#part", "m"),
        ("https://example.org", " "),
    ] {
        let file = format!(
            "[agent.providers.work]\nadapter='http_openai'\nbase_url='{base}'\nmodel='{model}'"
        );
        let cfg = Config::parse(&file).unwrap();
        assert_eq!(cfg.warnings.len(), 1);
        assert!(!cfg.warnings[0].contains("secret"));
        assert!(matches!(
            HttpCompletionProvider::from_config("work", &cfg.agent.providers["work"]),
            Err(ProviderError::InvalidConfig { .. })
        ));
    }
}

#[tokio::test]
async fn configured_gateway_performs_mutual_tls_with_private_ca() {
    use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};
    use std::sync::Arc;
    use tokio_rustls::rustls::{
        pki_types::PrivatePkcs8KeyDer, server::WebPkiClientVerifier, RootCertStore, ServerConfig,
    };
    use tokio_rustls::TlsAcceptor;

    let authority_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&authority_key).unwrap();
    let issue = |usage| {
        let mut params = CertificateParams::new(vec!["127.0.0.1".to_owned()]).unwrap();
        params.extended_key_usages.push(usage);
        let key = KeyPair::generate().unwrap();
        let cert = params.signed_by(&key, &ca, &authority_key).unwrap();
        (cert, key)
    };
    let (service, service_key) = issue(ExtendedKeyUsagePurpose::ServerAuth);
    let (client, client_key) = issue(ExtendedKeyUsagePurpose::ClientAuth);
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("ca.pem");
    let cert = dir.path().join("client.pem");
    let key = dir.path().join("client.key");
    std::fs::write(&bundle, ca.pem()).unwrap();
    std::fs::write(&cert, client.pem()).unwrap();
    std::fs::write(&key, client_key.serialize_pem()).unwrap();

    let mut trusted = RootCertStore::empty();
    trusted.add(ca.der().clone()).unwrap();
    let verifier = WebPkiClientVerifier::builder(Arc::new(trusted))
        .build()
        .unwrap();
    let tls = ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![service.der().clone()],
            PrivatePkcs8KeyDer::from(service_key.serialize_der()).into(),
        )
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let (tcp, _) = listener.accept().await.unwrap();
        let socket = acceptor.accept(tcp).await.unwrap();
        assert_eq!(
            socket.get_ref().1.peer_certificates().unwrap(),
            std::slice::from_ref(client.der())
        );
        let first = serve_request(
            socket,
            "200 OK",
            "",
            r#"{"choices":[{"message":{"content":"secured"}}]}"#,
        )
        .await;
        let (tcp, _) = listener.accept().await.unwrap();
        let socket = acceptor.accept(tcp).await.unwrap();
        let downgrade = format!(
            "Location: http://{}/login\r\n",
            listener.local_addr().unwrap()
        );
        serve_request(socket, "307 Temporary Redirect", &downgrade, "").await;
        first
    });
    let mut entry = config("http_openai", &url);
    entry.tls = Some(ForgeTlsConfig {
        ca_cert: Some(bundle),
        client_cert: Some(cert),
        client_key: Some(key),
    });
    let provider = HttpCompletionProvider::from_config("work", &entry).unwrap();
    assert_eq!(provider.run_single_shot(prompt()).await.unwrap(), "secured");
    assert!(
        matches!(provider.run_single_shot(prompt()).await,Err(ProviderError::InvalidConfig{detail,..}) if detail.contains("insecure HTTP redirect"))
    );
    assert_eq!(server.await.unwrap().body["model"], "gpt-5.2");
}

#[cfg(unix)]
#[tokio::test]
async fn rejected_token_is_refreshed_before_retrying_the_original_endpoint() {
    let (base, listener) = endpoint().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token");
    std::fs::write(&path, "first-token").unwrap();
    let mut cfg = config("http_openai", &base);
    cfg.token_command = vec!["cat".into(), path.display().to_string()];
    let provider = HttpCompletionProvider::from_config("Corporate AI", &cfg).unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        std::fs::write(path, "second-token").unwrap();
        let first = serve_request(tcp, "401 Unauthorized", "", "{}").await;
        let second = serve(
            listener,
            "200 OK",
            "",
            r#"{"choices":[{"message":{"content":"done"}}]}"#,
        )
        .await;
        (first, second)
    });
    assert_eq!(provider.run_single_shot(prompt()).await.unwrap(), "done");
    let (first, second) = server.await.unwrap();
    assert_eq!(first.headers["authorization"], "Bearer first-token");
    assert_eq!(second.headers["authorization"], "Bearer second-token");
    assert_eq!((first.line, first.body), (second.line, second.body));
}

#[cfg(unix)]
#[tokio::test]
async fn total_timeout_includes_gateway_token_resolution() {
    let (base, listener) = endpoint().await;
    let mut cfg = config("http_openai", &base);
    cfg.token_command = vec!["sh".into(), "-c".into(), "sleep 10; printf token".into()];
    cfg.request_timeout_secs = Some(1);
    let provider = HttpCompletionProvider::from_config("work", &cfg).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), provider.run_single_shot(prompt()))
        .await
        .unwrap();
    assert!(
        matches!(result,Err(ProviderError::Network{message,..}) if message.contains("timed out"))
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(10), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn gateway_uses_first_nonempty_model_and_discovers_all_unique_models() {
    let mut entry = config("http_anthropic", "https://example.test/tenant%20a/v1////");
    entry.model = Some(" \t".into());
    entry.models = ["", " alpha ", "beta", "alpha"].map(str::to_owned).to_vec();
    let provider = HttpCompletionProvider::from_config("test", &entry).unwrap();
    assert_eq!(provider.default_model(), Some("alpha"));
    assert_eq!(provider.discover().await.unwrap().models, ["alpha", "beta"]);
    assert_eq!(
        provider.endpoint,
        "https://example.test/tenant%20a/v1/messages"
    );
    entry.model = Some("gamma".into());
    let provider = HttpCompletionProvider::from_config("test", &entry).unwrap();
    assert_eq!(
        provider.discover().await.unwrap().models,
        ["gamma", "alpha", "beta"]
    );
}

#[test]
fn configuration_warns_about_invalid_helper_executables_and_header_names() {
    for extra in [
        "token_command = ['   ']",
        "[agent.providers.work.access]\nheader_name = 'x-tenant'\nheader_command = ['']",
        "[agent.providers.work.access]\nheaders_json_command = ['   ']",
        "[agent.providers.work.access]\nheader_name = 'bad: header'\nheader_command = ['helper']",
    ] {
        let file=format!("[agent.providers.work]\nadapter = 'http_openai'\nmodel = 'm'\nbase_url = 'https://example.test'\n{extra}");
        let parsed = Config::parse(&file).unwrap();
        assert_eq!(parsed.warnings.len(), 1, "{extra}");
        assert!(matches!(
            HttpCompletionProvider::from_config("work", &parsed.agent.providers["work"]),
            Err(ProviderError::InvalidConfig { .. })
        ));
    }
}

#[tokio::test]
async fn successful_gateway_responses_are_bounded_even_without_a_content_length() {
    for chunked in [false, true] {
        let (base, listener) = endpoint().await;
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut BufReader::new(&mut socket)).await;
            if chunked {
                socket.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").await.unwrap();
                let block = vec![b'x'; 65536];
                for _ in 0..=MAX_COMPLETION_BYTES / block.len() {
                    socket.write_all(b"10000\r\n").await.unwrap();
                    socket.write_all(&block).await.unwrap();
                    socket.write_all(b"\r\n").await.unwrap();
                }
            } else {
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    MAX_COMPLETION_BYTES + 1
                );
                socket.write_all(headers.as_bytes()).await.unwrap();
            }
        });
        let provider =
            HttpCompletionProvider::from_config("test", &config("http_openai", &base)).unwrap();
        assert!(
            matches!(provider.run_single_shot(prompt()).await,Err(ProviderError::Decode{message,..}) if message.contains("response exceeds"))
        );
        server.await.unwrap();
    }
}
