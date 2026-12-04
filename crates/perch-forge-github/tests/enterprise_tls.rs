//! Exercise the GitHub adapter through a real TLS handshake with private roots.

use std::sync::Arc;

use perch_core::{Config, ForgeTlsConfig};
use perch_forge::Forge;
use perch_forge_github::GitHubForge;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedKey, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_rustls::{
    rustls::{
        pki_types::PrivatePkcs8KeyDer, server::WebPkiClientVerifier, RootCertStore, ServerConfig,
    },
    TlsAcceptor,
};

fn authority(name: &str) -> CertifiedKey {
    let key_pair = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::new()).unwrap();
    params.distinguished_name.push(DnType::CommonName, name);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let cert = params.self_signed(&key_pair).unwrap();
    CertifiedKey { cert, key_pair }
}

fn end_entity(ca: &CertifiedKey, usage: ExtendedKeyUsagePurpose) -> CertifiedKey {
    let key_pair = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
    params.extended_key_usages.push(usage);
    let cert = params.signed_by(&key_pair, &ca.cert, &ca.key_pair).unwrap();
    CertifiedKey { cert, key_pair }
}

struct Request {
    path: String,
    client_certificate: bool,
    bearer: bool,
    access: bool,
}

/// The API requires a client certificate. The media host accepts anonymous
/// clients but also asks for a certificate, so an accidental disclosure is visible.
async fn server(
    ca: &CertifiedKey,
    redirect_to: Option<String>,
) -> (String, mpsc::UnboundedReceiver<Request>) {
    let mut roots = RootCertStore::empty();
    roots.add(ca.cert.der().clone()).unwrap();
    let verifier = WebPkiClientVerifier::builder(Arc::new(roots));
    let verifier = if redirect_to.is_some() {
        verifier
    } else {
        verifier.allow_unauthenticated()
    };
    let leaf = end_entity(ca, ExtendedKeyUsagePurpose::ServerAuth);
    let config = ServerConfig::builder()
        .with_client_cert_verifier(verifier.build().unwrap())
        .with_single_cert(
            vec![leaf.cert.der().clone()],
            PrivatePkcs8KeyDer::from(leaf.key_pair.serialize_der()).into(),
        )
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let Ok(socket) = acceptor.accept(tcp).await else {
                continue;
            };
            let client_certificate = socket
                .get_ref()
                .1
                .peer_certificates()
                .is_some_and(|chain| !chain.is_empty());
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            if socket.read_line(&mut line).await.unwrap_or(0) == 0 {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap().to_owned();
            let mut bearer = false;
            let mut access = false;
            loop {
                line.clear();
                if socket.read_line(&mut line).await.unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                access |= line
                    .trim()
                    .eq_ignore_ascii_case("x-perch-access: private-access");
                bearer |= line
                    .trim()
                    .eq_ignore_ascii_case("authorization: Bearer private-token");
            }
            let (status, headers, body) = match (path.as_str(), &redirect_to) {
                ("/api/v3/user", Some(_)) => (
                    "200 OK",
                    String::new(),
                    r#"{"login":"work","avatar_url":""}"#,
                ),
                ("/picture", Some(target)) => {
                    ("302 Found", format!("Location: {target}/asset\r\n"), "")
                }
                ("/asset" | "/sibling/picture" | "/tools/git/final", None) => {
                    ("200 OK", String::new(), "pixels")
                }
                ("/tools/git/start", None) => {
                    ("302 Found", "Location: /sibling/hop\r\n".into(), "")
                }
                ("/sibling/hop", None) => {
                    ("302 Found", "Location: /tools/git/final\r\n".into(), "")
                }
                _ => ("404 Not Found", String::new(), ""),
            };
            if tx
                .send(Request {
                    path,
                    client_certificate,
                    bearer,
                    access,
                })
                .is_err()
            {
                break;
            }
            let response = format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
            let _ = socket.get_mut().write_all(response.as_bytes()).await;
            let _ = socket.get_mut().shutdown().await;
        }
    });
    (url, rx)
}

#[tokio::test]
async fn enterprise_mtls_authenticates_the_viewer_and_keeps_its_identity_on_the_api_origin() {
    let ca = authority("enterprise");
    let unrelated = authority("unrelated");
    let identity = end_entity(&ca, ExtendedKeyUsagePurpose::ClientAuth);
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("bundle.pem");
    let cert = dir.path().join("client.pem");
    let key = dir.path().join("client.key");
    std::fs::write(
        &bundle,
        format!("{}{}", unrelated.cert.pem(), ca.cert.pem()),
    )
    .unwrap();
    std::fs::write(&cert, identity.cert.pem()).unwrap();
    std::fs::write(&key, identity.key_pair.serialize_pem()).unwrap();

    let (media_url, mut external) = server(&ca, None).await;
    let (api_url, mut api) = server(&ca, Some(media_url)).await;
    let host = api_url.strip_prefix("https://").unwrap();
    let mut config = Config::parse(&format!(
        r#"
        [forge.providers.work]
        kind = "github"
        host = "{host}"
        [forge.providers.work.auth]
        token = "private-token"
    "#
    ))
    .unwrap()
    .forge_by_id("work")
    .unwrap();
    config.connection.tls = Some(ForgeTlsConfig {
        ca_cert: Some(bundle.clone()),
        client_cert: Some(cert),
        client_key: Some(key),
    });
    let forge = GitHubForge::from_config(&config).unwrap();
    assert_eq!(forge.viewer().await.unwrap().login, "work");
    let viewer = api.recv().await.unwrap();
    assert_eq!(viewer.path, "/api/v3/user");
    assert!(viewer.client_certificate && viewer.bearer);

    assert_eq!(
        forge
            .fetch_media(&format!("{api_url}/picture"))
            .await
            .unwrap(),
        b"pixels"
    );
    let picture = api.recv().await.unwrap();
    assert!(picture.client_certificate && picture.bearer);
    let asset = external.recv().await.unwrap();
    assert_eq!(asset.path, "/asset");
    assert!(!asset.client_certificate && !asset.bearer);

    let mut anonymous = config.clone();
    anonymous.connection.tls = Some(ForgeTlsConfig {
        ca_cert: Some(bundle.clone()),
        ..Default::default()
    });
    assert!(GitHubForge::from_config(&anonymous)
        .unwrap()
        .viewer()
        .await
        .is_err());
    std::fs::write(&bundle, unrelated.cert.pem()).unwrap();
    assert!(GitHubForge::from_config(&config)
        .unwrap()
        .viewer()
        .await
        .is_err());
    std::fs::remove_file(&bundle).unwrap();
    assert!(matches!(
        GitHubForge::from_config(&config).unwrap().viewer().await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
    ));
    assert!(api.try_recv().is_err());
}

#[tokio::test]
async fn sibling_apps_on_one_tls_origin_do_not_receive_the_mounts_identity() {
    let ca = authority("internal-ca");
    let (origin, mut requests) = server(&ca, None).await;
    let identity = end_entity(&ca, ExtendedKeyUsagePurpose::ClientAuth);
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("ca.pem");
    let cert = dir.path().join("client.pem");
    let key = dir.path().join("client.key");
    std::fs::write(&bundle, ca.cert.pem()).unwrap();
    std::fs::write(&cert, identity.cert.pem()).unwrap();
    std::fs::write(&key, identity.key_pair.serialize_pem()).unwrap();
    let mut config = Config::default().resolved_forges().remove(0);
    config.connection.auth = perch_core::ForgeAuthConfig {
        token: Some("private-token".into()),
        ..Default::default()
    };
    config.connection.access = Some(perch_core::ForgeAccessConfig {
        header_name: Some("x-perch-access".into()),
        header_command: vec!["printf".into(), "private-access".into()],
        headers_json_command: vec![],
        ttl_secs: 60,
        remediation: None,
    });
    config.connection.tls = Some(ForgeTlsConfig {
        ca_cert: Some(bundle),
        client_cert: Some(cert),
        client_key: Some(key),
    });
    let mount = format!("{origin}/tools/git");
    let http = perch_forge::HttpClient::new(&config, perch_forge::AuthScheme::Bearer, &[&mount])
        .unwrap()
        .restrict_to_base_paths();
    for path in ["/sibling/picture", "/tools/git/start"] {
        assert_eq!(
            http.fetch_media(&format!("{origin}{path}"), 100)
                .await
                .unwrap(),
            b"pixels"
        );
    }
    for (path, trusted) in [
        ("/sibling/picture", false),
        ("/tools/git/start", true),
        ("/sibling/hop", false),
        ("/tools/git/final", false),
    ] {
        let r = requests.recv().await.unwrap();
        assert_eq!(r.path, path);
        assert_eq!(r.client_certificate, trusted, "{path}");
        assert_eq!(r.bearer, trusted, "{path}");
        assert_eq!(r.access, trusted, "{path}");
    }
    for path in [
        "/tools/gitlab/project",
        "/tools/git/%2e%2e%2fsibling/picture",
        "/tools/git/%252e%252e%252fsibling/picture",
    ] {
        assert!(
            !http.authenticates_media(&format!("{origin}{path}")),
            "{path}"
        );
    }
    assert!(http.authenticates_media(&format!("{mount}/api/v4/projects/Org%2FSub%2FApp")));
}
