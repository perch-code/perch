//! End-to-end mixed-forge integration test: runs mock public and Enterprise GitHub, self-hosted
//! GitLab (nested subgroup + corporate Access header), and Bitbucket Cloud
//! simultaneously through one `ForgeRegistry`, SQLite v42 `Cache`, and
//! host-namespaced `perch-git` `Store`.

use std::sync::Arc;

use perch_cache::Cache;
use perch_core::{Config, ForgeKind, ItemKind, RepoKey, SubjectKey};
use perch_engine::forges::{build_registry, forge_for_repo_identity};
use perch_forge::ForgeCapabilities;
use perch_git::Store;
use perch_github::GitHub;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn mock_http(
    response_fn: impl Fn(&str, &str) -> String + Send + Sync + 'static,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let f = Arc::new(response_fn);
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let f = Arc::clone(&f);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");
                let body = f(path, &req);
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
async fn simultaneous_github_gitlab_and_bitbucket_work_without_collisions() {
    let (gh_base, gh_srv) = mock_http(|path, _| {
        if path == "/user" {
            r#"{"login":"gh-user","avatar_url":""}"#.into()
        } else {
            "{}".into()
        }
    })
    .await;

    let (enterprise_base, enterprise_srv) = mock_http(|path, request| {
        assert!(request.lines().any(|line| line.eq_ignore_ascii_case("Authorization: Bearer enterprise-e2e")));
        assert!(request.lines().any(|line| line.eq_ignore_ascii_case("X-Corp-Access: session-e2e")));
        match path {
            "/api/v3/user" => r#"{"login":"enterprise-user","avatar_url":""}"#.into(),
            "/api/v3/repos/acme/service/issues/7" => r#"{"number":7,"title":"Enterprise issue","state":"open","updated_at":"2026-08-01T00:00:00Z"}"#.into(),
            _ => panic!("unexpected Enterprise endpoint {path}"),
        }
    }).await;

    let (gl_base, gl_srv) = mock_http(|path, _| {
        if path == "/api/v4/user" {
            r#"{"id":1,"username":"gl-user","avatar_url":""}"#.into()
        } else if path.contains("/merge_requests/42") {
            r#"{"iid":42,"title":"GitLab MR","state":"opened","draft":false,"web_url":"https://gitlab.internal.example/org/sub/service/-/merge_requests/42","sha":"aaa111","source_branch":"feat","target_branch":"main","author":{"id":1,"username":"gl-user","avatar_url":""}}"#.into()
        } else {
            "[]".into()
        }
    })
    .await;

    let (bb_base, bb_srv) = mock_http(|path, _| {
        if path == "/2.0/user" {
            r#"{"username":"bb-user"}"#.into()
        } else if path == "/2.0/repositories/ws/service/commit/bbb222bbb222" {
            r#"{"hash":"bbb222bbb2220000000000000000000000000000"}"#.into()
        } else if path.ends_with("/pullrequests/5") {
            r#"{"id":5,"title":"Bitbucket PR","state":"OPEN","draft":false,"author":{"username":"bb-user"},"source":{"repository":{"full_name":"ws/service"},"branch":{"name":"feat"},"commit":{"hash":"bbb222bbb222"}},"destination":{"branch":{"name":"main"},"commit":{"hash":"ccc333"}}}"#.into()
        } else {
            r#"{"values":[]}"#.into()
        }
    })
    .await;

    let config = Config::parse(&format!(
        r#"
        [forge.providers.work-gitlab]
        kind = "gitlab"
        host = "gitlab.internal.example"
        api_url = "{gl_base}/api/v4"
        git_protocol = "ssh"

        [forge.providers.work-gitlab.auth]
        token = "glpat-e2e"

        [forge.providers.work-gitlab.access]
        header_name = "cf-access-token"
        header_command = ["sh", "-c", "printf 'e2e-jwt'"]

        [forge.providers.enterprise]
        kind = "github"
        host = "enterprise.example"
        api_url = "{enterprise_base}/api/v3"

        [forge.providers.enterprise.auth]
        token = "enterprise-e2e"

        [forge.providers.enterprise.access]
        header_name = "X-Corp-Access"
        header_command = ["sh", "-c", "printf session-e2e"]

        [forge.providers.bb-cloud]
        kind = "bitbucket_cloud"
        host = "bitbucket.org"
        api_url = "{bb_base}/2.0"

        [forge.providers.bb-cloud.auth]
        token = "bb-e2e"

        [[repo]]
        github = "acme/service"

        [[repo]]
        forge = "work-gitlab"
        path = "org/sub/service"
        name = "gl-service"

        [[repo]]
        forge = "bb-cloud"
        path = "ws/service"
        name = "bb-service"
        "#
    ))
    .unwrap();

    assert!(config.warnings.is_empty(), "{:?}", config.warnings);

    let gh_client = Arc::new(GitHub::with_base_uri("gh-e2e", &gh_base).unwrap());
    let (registry, mut summaries) = build_registry(&config, Some(gh_client));
    assert_eq!(registry.len(), 4);
    assert_eq!(summaries.len(), 4);

    // 1. All four accounts authenticate independently in one session.
    let (gh_forge, gh_key) = forge_for_repo_identity(&registry, &config, "acme/service").unwrap();
    let (gl_forge, gl_key) = forge_for_repo_identity(
        &registry,
        &config,
        "gitlab.internal.example/org/sub/service",
    )
    .unwrap();
    let (bb_forge, bb_key) =
        forge_for_repo_identity(&registry, &config, "bitbucket.org/ws/service").unwrap();

    assert_eq!(gh_forge.viewer().await.unwrap().login, "gh-user");
    assert_eq!(gl_forge.viewer().await.unwrap().login, "gl-user");
    assert_eq!(bb_forge.viewer().await.unwrap().login, "bb-user");

    let (enterprise, enterprise_key) =
        forge_for_repo_identity(&registry, &config, "enterprise.example/acme/service").unwrap();
    let issue = enterprise
        .issues()
        .unwrap()
        .fetch_issue(&SubjectKey::new(enterprise_key, ItemKind::Issue, 7))
        .await
        .unwrap();
    assert_eq!(
        issue.repo,
        "enterprise.example/acme/service".parse().unwrap()
    );
    assert_eq!(issue.title, "Enterprise issue");

    // The same image in a comment can appear on any forge. Its server must
    // receive neither the API token nor the corporate access headers.
    let (cdn, pictures) = mock_http(|path, request| {
        assert_eq!(path, "/picture");
        let request = request.to_ascii_lowercase();
        for header in [
            "authorization:",
            "private-token:",
            "cf-access-token:",
            "x-corp-access:",
        ] {
            assert!(!request.contains(header), "media request carried {header}");
        }
        "image".to_owned()
    })
    .await;
    for forge in registry.iter() {
        assert_eq!(
            forge.fetch_media(&format!("{cdn}/picture")).await.unwrap(),
            b"image"
        );
    }
    pictures.abort();

    let mut failed = summaries
        .iter()
        .find(|s| s.host == "gitlab.internal.example")
        .unwrap()
        .clone();
    failed.id = perch_core::ForgeId::new(failed.id.as_str().to_uppercase()).unwrap();
    failed.auth_status = perch_forge::ForgeAuthStatus::Error {
        message: "invalid provider".into(),
    };
    summaries.push(failed.clone());
    let probed = perch_engine::forges::probe_forge_summaries(&registry, summaries).await;
    assert_eq!(probed.len(), 5);
    assert_eq!(probed.last(), Some(&failed));
    assert!(probed.iter().any(|s| s.host == "enterprise.example"
        && s.auth_status
            == perch_forge::ForgeAuthStatus::Connected {
                viewer: Some("enterprise-user".into())
            }));
    assert!(probed.iter().any(|s| {
        s.host == "gitlab.internal.example"
            && s.auth_status
                == perch_forge::ForgeAuthStatus::Connected {
                    viewer: Some("gl-user".into()),
                }
    }));

    // 2. Fetch live change requests from GitLab (nested subgroup) and Bitbucket Cloud.
    let gl_mr = gl_forge
        .fetch_change_request(&SubjectKey::new(gl_key.clone(), ItemKind::PullRequest, 42))
        .await
        .unwrap();
    assert_eq!(gl_mr.title, "GitLab MR");
    assert_eq!(gl_forge.kind(), ForgeKind::GitLab);

    let bb_pr = bb_forge
        .fetch_change_request(&SubjectKey::new(bb_key.clone(), ItemKind::PullRequest, 5))
        .await
        .unwrap();
    assert_eq!(bb_pr.title, "Bitbucket PR");
    let bb_spec = bb_forge.change_ref_for_pull(&bb_key, &bb_pr).unwrap();
    assert_eq!(bb_spec.fallback_sha(), bb_pr.head_sha);
    assert_eq!(bb_spec.source_repo(), Some(&bb_key));
    assert_eq!(bb_spec.source_branch(), Some("feat"));
    assert_eq!(bb_pr.head_sha, "bbb222bbb2220000000000000000000000000000");
    assert!(!bb_forge
        .capabilities()
        .contains(ForgeCapabilities::NOTIFICATIONS));

    // 3. Same leaf name (`service`) on three hosts never collides in `perch-git` `Store`.
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    let bare_paths = [
        store.bare_path(&gh_key),
        store.bare_path(&gl_key),
        store.bare_path(&bb_key),
    ];
    assert_ne!(bare_paths[0], bare_paths[1]);
    assert_ne!(bare_paths[1], bare_paths[2]);
    assert_ne!(bare_paths[0], bare_paths[2]);

    let wt_paths = [
        store.worktree_path(&gh_key, "main"),
        store.worktree_path(&gl_key, "main"),
        store.worktree_path(&bb_key, "main"),
    ];
    assert_ne!(wt_paths[0], wt_paths[1]);
    assert_ne!(wt_paths[1], wt_paths[2]);

    // 4. SQLite v42 cache opens cleanly alongside multi-forge config.
    let cache = Cache::open(&dir.path().join("cache.db"), None).unwrap();
    drop(cache);

    // Unused RepoKey import guard
    let _: RepoKey = gh_key;

    enterprise_srv.abort();
    gh_srv.abort();
    gl_srv.abort();
    bb_srv.abort();
}
