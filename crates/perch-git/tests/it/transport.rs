//! Exercise Git's own smart HTTP, credential lookup and TLS negotiation.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use perch_core::{ChangeRefSpec, RepoKey};
use perch_git::{GitTlsPaths, HttpsCredentials, Preparer, RemoteTransport, Store};
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedKey, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_rustls::{
    rustls::{
        pki_types::PrivatePkcs8KeyDer, server::WebPkiClientVerifier, RootCertStore, ServerConfig,
    },
    TlsAcceptor,
};

use crate::support::git;

fn authority() -> CertifiedKey {
    let key_pair = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(DnType::CommonName, "Perch fixture");
    let cert = params.self_signed(&key_pair).unwrap();
    CertifiedKey { cert, key_pair }
}

fn leaf(ca: &CertifiedKey, usage: ExtendedKeyUsagePurpose) -> CertifiedKey {
    let key_pair = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
    params.extended_key_usages.push(usage);
    let cert = params.signed_by(&key_pair, &ca.cert, &ca.key_pair).unwrap();
    CertifiedKey { cert, key_pair }
}

struct SmartHttp {
    host: String,
    tls: GitTlsPaths,
    requests: Arc<Mutex<Vec<String>>>,
}

impl SmartHttp {
    async fn start(root: &Path) -> Self {
        let ca = authority();
        let client = leaf(&ca, ExtendedKeyUsagePurpose::ClientAuth);
        let server = leaf(&ca, ExtendedKeyUsagePurpose::ServerAuth);
        let ca_file = root.join("ca.pem");
        let cert = root.join("client.pem");
        let key = root.join("client.key");
        std::fs::write(&ca_file, ca.cert.pem()).unwrap();
        std::fs::write(&cert, client.cert.pem()).unwrap();
        std::fs::write(&key, client.key_pair.serialize_pem()).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(ca.cert.der().clone()).unwrap();
        let verified = WebPkiClientVerifier::builder(Arc::new(roots))
            .build()
            .unwrap();
        let tls = ServerConfig::builder()
            .with_client_cert_verifier(verified)
            .with_single_cert(
                vec![server.cert.der().clone()],
                PrivatePkcs8KeyDer::from(server.key_pair.serialize_der()).into(),
            )
            .unwrap();
        let tls = TlsAcceptor::from(Arc::new(tls));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let root = root.to_owned();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let Ok(tcp) = tls.accept(tcp).await else {
                    continue;
                };
                let mut socket = BufReader::new(tcp);
                let mut first = String::new();
                if socket.read_line(&mut first).await.is_err() {
                    continue;
                }
                let mut words = first.split_whitespace();
                let (Some(method), Some(url)) = (words.next(), words.next()) else {
                    continue;
                };
                let mut headers = HashMap::new();
                loop {
                    let mut line = String::new();
                    if socket.read_line(&mut line).await.unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                seen.lock().unwrap().push(url.into());
                let length = headers
                    .get("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let mut input = vec![0u8; length];
                socket.read_exact(&mut input).await.unwrap();
                let fork = url.starts_with("/gate/team/fork.git/");
                let access = if fork { "fork-gate" } else { "allowed" };
                let authorization = if url.starts_with("/gate/team/datacenter.git/") {
                    "Bearer dc-token"
                } else if fork {
                    "Basic dXNlcjpmb3JrcGFzcw=="
                } else {
                    "Basic dXNlcjpwYXNz"
                };
                let (status, extra, body) = if url.starts_with("/gate/team/redirect.git/") {
                    (
                        "302 Found",
                        "Location: /sibling/info/refs\r\n".to_string(),
                        Vec::new(),
                    )
                } else if headers.get("x-access").map(String::as_str) != Some(access) {
                    ("403 Forbidden", String::new(), Vec::new())
                } else if headers.get("authorization").map(String::as_str) != Some(authorization) {
                    (
                        "401 Unauthorized",
                        "WWW-Authenticate: Basic realm=\"git\"\r\n".to_string(),
                        Vec::new(),
                    )
                } else {
                    let (path, query) = url.split_once('?').unwrap_or((url, ""));
                    let mut command = tokio::process::Command::new("git");
                    command
                        .arg("http-backend")
                        .env("GIT_PROJECT_ROOT", &root)
                        .env("GIT_HTTP_EXPORT_ALL", "1")
                        .env("PATH_INFO", path)
                        .env("QUERY_STRING", query)
                        .env("REQUEST_METHOD", method)
                        .env(
                            "CONTENT_TYPE",
                            headers
                                .get("content-type")
                                .map(String::as_str)
                                .unwrap_or(""),
                        )
                        .env("CONTENT_LENGTH", length.to_string())
                        .env("REMOTE_USER", "user")
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::piped());
                    if let Some(protocol) = headers.get("git-protocol") {
                        command.env("HTTP_GIT_PROTOCOL", protocol);
                    }
                    let mut child = command.spawn().unwrap();
                    child.stdin.take().unwrap().write_all(&input).await.unwrap();
                    let out = child.wait_with_output().await.unwrap().stdout;
                    let boundary = out.windows(4).position(|p| p == b"\r\n\r\n").unwrap();
                    (
                        "200 OK",
                        String::from_utf8(out[..boundary + 2].into()).unwrap(),
                        out[boundary + 4..].to_vec(),
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let stream = socket.get_mut();
                if stream.write_all(response.as_bytes()).await.is_ok() {
                    let _ = stream.write_all(&body).await;
                }
                let _ = stream.shutdown().await;
            }
        });
        Self {
            host,
            requests,
            tls: GitTlsPaths {
                ca_bundle: Some(ca_file),
                client_cert: Some(cert),
                client_key: Some(key),
            },
        }
    }

    fn transport(&self, repo: &RepoKey) -> RemoteTransport {
        RemoteTransport {
            clone_url: format!("https://{}/gate/{}.git", self.host, repo.path()),
            https_auth: Some(HttpsCredentials::Basic {
                username: "user".into(),
                token: "pass".into(),
            }),
            tls: Some(self.tls.clone()),
            extra_headers: vec![("X-Access".into(), "allowed".into())],
        }
    }
}

fn seed(root: &Path) -> (PathBuf, String, String) {
    let remote = root.join("gate/team/project.git");
    std::fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare", "-b", "main"]);
    let local = root.join("seed");
    std::fs::create_dir(&local).unwrap();
    git(&local, &["init", "-b", "main"]);
    std::fs::write(local.join("test"), "old").unwrap();
    git(&local, &["add", "test"]);
    git(&local, &["commit", "-m", "initial"]);
    let previous = git(&local, &["rev-parse", "HEAD"]);
    git(&local, &["push", remote.to_str().unwrap(), "main"]);
    std::fs::write(local.join("test"), "new").unwrap();
    git(&local, &["commit", "-am", "change"]);
    git(
        &local,
        &[
            "push",
            remote.to_str().unwrap(),
            "HEAD:refs/merge-requests/7/head",
        ],
    );
    let head = git(&local, &["rev-parse", "HEAD"]);
    (remote, previous, head)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scoped_git_uses_mtls_headers_and_credentials_for_real_smart_http_reads_and_writes() {
    let dir = tempfile::tempdir().unwrap();
    let (remote, stale, head) = seed(dir.path());
    let server = SmartHttp::start(dir.path()).await;
    let repo = RepoKey::new(&server.host, "team/project").unwrap();
    let store = Store::new(dir.path().join("perch"));
    let local = Preparer::new(store.clone(), None);
    let mut incomplete = server.transport(&repo);
    incomplete.tls.as_mut().unwrap().client_cert = None;
    incomplete.tls.as_mut().unwrap().client_key = None;
    assert!(local
        .with_transport(&repo, incomplete)
        .unwrap()
        .default_branch(&repo)
        .await
        .is_err());
    let mut wrong = server.transport(&repo);
    wrong.extra_headers.clear();
    assert!(local
        .with_transport(&repo, wrong)
        .unwrap()
        .default_branch(&repo)
        .await
        .is_err());
    let preparer = local
        .with_transport(&repo, server.transport(&repo))
        .unwrap();
    assert_eq!(preparer.default_branch(&repo).await.unwrap(), "main");
    let bare = preparer.ensure_bare(&repo, |_| {}).await.unwrap();
    let pinned = preparer.clone_url(&repo).unwrap();
    assert_eq!(git(&bare, &["remote", "get-url", "origin"]), pinned);
    let stored = git(&bare, &["config", "--local", "--list"]);
    assert!(
        !stored.contains("allowed") && !stored.contains("pass") && !stored.contains("client.key")
    );
    let foreign = format!("https://{}/sibling.git", server.host);
    git(&bare, &["remote", "set-url", "origin", &foreign]);
    git(&bare, &["remote", "set-url", "--push", "origin", &foreign]);
    git(&bare, &["remote", "add", "other", &foreign]);
    assert_eq!(preparer.remote_bases(&repo, "main").await.unwrap().len(), 1);
    let spec = ChangeRefSpec::gitlab(7, &stale).unwrap();
    let prefetched = preparer
        .prefetch(&repo, 7, &spec, "main", |_| {})
        .await
        .unwrap();
    let checked = preparer
        .prepare_change_after(
            &repo,
            7,
            &spec,
            "main",
            "perch/review",
            Some(prefetched),
            None,
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(checked.head_sha, head);
    assert_eq!(git(&checked.worktree, &["rev-parse", "HEAD"]), head);
    assert!(preparer
        .push_branch(&checked.worktree, "other", "published", false)
        .await
        .is_err());
    assert!(preparer
        .fetch_change(&repo, &bare, "other", 7, &spec, "main")
        .await
        .is_err());
    preparer
        .push_branch(&checked.worktree, "origin", "published", false)
        .await
        .unwrap();
    assert_eq!(git(&remote, &["rev-parse", "published"]), head);
    assert!(!server
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|u| u.starts_with("/sibling")));
    let requests_before = server.requests.lock().unwrap().len();
    let push_rewrite = format!("url.{foreign}.pushInsteadOf");
    git(&bare, &["config", &push_rewrite, &pinned]);
    assert!(preparer
        .push_branch(&checked.worktree, "origin", "redirected", false)
        .await
        .is_err());
    git(&bare, &["config", "--unset", &push_rewrite]);
    let fetch_rewrite = format!("url.{foreign}.insteadOf");
    git(&bare, &["config", &fetch_rewrite, &pinned]);
    assert!(preparer.remote_bases(&repo, "main").await.is_err());
    git(&bare, &["config", "--unset", &fetch_rewrite]);
    assert_eq!(server.requests.lock().unwrap().len(), requests_before);

    let redirect = RepoKey::new(&server.host, "team/redirect").unwrap();
    let redirected = local
        .with_transport(&redirect, server.transport(&redirect))
        .unwrap();
    assert!(redirected.default_branch(&redirect).await.is_err());
    assert!(!server
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|u| u.starts_with("/sibling")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn private_fork_fallback_uses_only_the_fork_account() {
    let dir = tempfile::tempdir().unwrap();
    let (_base, base_sha, _) = seed(dir.path());
    let fork_path = dir.path().join("gate/team/fork.git");
    std::fs::create_dir_all(&fork_path).unwrap();
    git(&fork_path, &["init", "--bare", "-b", "main"]);
    let seed = dir.path().join("seed");
    std::fs::write(seed.join("fork-only"), "a commit absent from the base").unwrap();
    git(&seed, &["add", "fork-only"]);
    git(&seed, &["commit", "-m", "fork"]);
    git(
        &seed,
        &["push", fork_path.to_str().unwrap(), "HEAD:refs/heads/topic"],
    );
    let fork_head = git(&seed, &["rev-parse", "HEAD"]);
    let server = SmartHttp::start(dir.path()).await;
    let base = RepoKey::new(&server.host, "team/project").unwrap();
    let fork = RepoKey::new(&server.host, "team/fork").unwrap();
    let preparer = Preparer::new(Store::new(dir.path().join("perch")), None)
        .with_transport(&base, server.transport(&base))
        .unwrap();
    let bare = preparer.ensure_bare(&base, |_| {}).await.unwrap();
    let spec = ChangeRefSpec::sha_only(&fork_head)
        .unwrap()
        .with_source(fork.clone(), "topic")
        .unwrap();
    assert!(preparer
        .fetch_change(&base, &bare, "origin", 9, &spec, "main")
        .await
        .is_err());
    let denied = preparer
        .with_source_transport_result(&fork, Err("fork account requires sign-in".into()))
        .unwrap();
    let error = denied
        .fetch_change(&base, &bare, "origin", 9, &spec, "main")
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("fork account requires sign-in"), "{error}");
    let available = ChangeRefSpec::sha_only(&base_sha)
        .unwrap()
        .with_source(fork.clone(), "topic")
        .unwrap();
    denied
        .fetch_change(&base, &bare, "origin", 10, &available, "main")
        .await
        .unwrap();
    assert!(!server
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|path| path.starts_with("/gate/team/fork.git/")));
    let mut transport = server.transport(&fork);
    transport.https_auth = Some(HttpsCredentials::Basic {
        username: "user".into(),
        token: "forkpass".into(),
    });
    transport.extra_headers[0].1 = "fork-gate".into();
    let prep = preparer.with_source_transport(&fork, transport).unwrap();
    prep.fetch_change(&base, &bare, "origin", 9, &spec, "main")
        .await
        .unwrap();
    assert_eq!(
        git(&bare, &["rev-parse", "refs/perch/pull/9/head"]),
        fork_head
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bearer_only_git_authenticates_without_a_basic_username() {
    let dir = tempfile::tempdir().unwrap();
    let (seeded, _, _) = seed(dir.path());
    std::fs::rename(&seeded, seeded.with_file_name("datacenter.git")).unwrap();
    let server = SmartHttp::start(dir.path()).await;
    let repo = RepoKey::new(&server.host, "team/datacenter").unwrap();
    let local = Preparer::new(Store::new(dir.path().join("store")), None);
    let mut transport = server.transport(&repo);
    assert!(local
        .with_transport(&repo, transport.clone())
        .unwrap()
        .default_branch(&repo)
        .await
        .is_err());
    transport.https_auth = Some(HttpsCredentials::Bearer {
        token: "dc-token".into(),
    });
    let prep = local.with_transport(&repo, transport).unwrap();
    let bare = prep.ensure_bare(&repo, |_| {}).await.unwrap();
    assert!(!git(&bare, &["config", "--local", "--list"]).contains("dc-token"));
    let home = prep.ensure_home(&repo, "main").await.unwrap();
    assert_eq!(std::fs::read_to_string(home.join("test")).unwrap(), "old");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn private_blobless_review_downloads_base_deleted_files_and_historical_scope_through_pinned_url(
) {
    let dir = tempfile::tempdir().unwrap();
    let (remote, base, middle) = seed(dir.path());
    git(&remote, &["config", "uploadpack.allowFilter", "true"]);
    git(
        &remote,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    let seed = dir.path().join("seed");
    git(&seed, &["rm", "test"]);
    std::fs::write(seed.join("replacement"), "third").unwrap();
    git(&seed, &["add", "replacement"]);
    git(&seed, &["commit", "-m", "replace"]);
    git(
        &seed,
        &[
            "push",
            remote.to_str().unwrap(),
            "HEAD:refs/heads/change",
            "HEAD:refs/merge-requests/7/head",
        ],
    );
    let head = git(&seed, &["rev-parse", "HEAD"]);

    let server = SmartHttp::start(dir.path()).await;
    let repo = RepoKey::new(&server.host, "team/project").unwrap();
    let prep = Preparer::new(Store::new(dir.path().join("store")), None)
        .with_transport(&repo, server.transport(&repo))
        .unwrap();
    prep.clone_partially(&repo);
    let bare = prep.ensure_bare(&repo, |_| {}).await.unwrap();
    assert!(prep
        .missing_blobs(&bare, &[&base, &middle, &head])
        .await
        .unwrap()
        .is_some());
    // A stale persisted origin cannot serve any of the promised files.
    git(
        &bare,
        &[
            "remote",
            "set-url",
            "origin",
            &format!("https://{}/sibling.git", server.host),
        ],
    );
    let review = prep
        .prepare_change_after(
            &repo,
            7,
            &ChangeRefSpec::gitlab(7, &head).unwrap(),
            "main",
            "review",
            None,
            None,
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(
        git(&review.worktree, &["show", &format!("{base}:test")]),
        "old"
    );
    assert_eq!(
        std::fs::read_to_string(review.worktree.join("replacement")).unwrap(),
        "third"
    );
    assert!(prep
        .missing_blobs(&bare, &[&base, &head])
        .await
        .unwrap()
        .is_none());
    let files = perch_git::changed_files(
        prep.git(),
        &review.worktree,
        &perch_git::Scope::Branch,
        &base,
        &head,
    )
    .await
    .unwrap();
    assert!(files.iter().any(|f| f.path == "test"));
    let missing = prep
        .missing_blobs(&bare, &[&middle])
        .await
        .unwrap()
        .expect("intermediate revision remains lazy");
    prep.fetch_missing_blobs(&bare, missing, |_| {})
        .await
        .unwrap();
    assert_eq!(git(&bare, &["show", &format!("{middle}:test")]), "new");

    let home = prep.ensure_home(&repo, "main").await.unwrap();
    assert_eq!(std::fs::read_to_string(home.join("test")).unwrap(), "old");
    git(&seed, &["push", remote.to_str().unwrap(), "HEAD:main"]);
    let updated = prep.ensure_home(&repo, "main").await.unwrap();
    assert_eq!(git(&updated, &["rev-parse", "HEAD"]), head);
    let before = server.requests.lock().unwrap().len();
    assert!(prep.ensure_home(&repo, "--tags").await.is_err());
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), before);
    assert!(!requests.iter().any(|url| url.starts_with("/sibling")));
}
