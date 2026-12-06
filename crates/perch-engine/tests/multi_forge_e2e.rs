//! End-to-end mixed-forge integration test: runs mock public and Enterprise GitHub, self-hosted
//! GitLab (nested subgroup + corporate Access header), and Bitbucket Cloud
//! simultaneously through one `ForgeRegistry`, SQLite `Cache`, and
//! host-namespaced `perch-git` `Store`.

use std::sync::Arc;

use perch_cache::Cache;
use perch_core::{Config, ForgeKind, ItemKind, RepoKey, SubjectKey};
use perch_engine::forges::{build_registry, forge_for_repo_identity};
use perch_forge::ForgeCapabilities;
use perch_git::Store;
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

    let (gl_base, gl_srv) = mock_http(|path, request| {
        assert!(request.lines().any(|line| line.eq_ignore_ascii_case("private-token: glpat-e2e")));
        if path == "/api/v4/user" {
            r#"{"id":1,"username":"gl-user","avatar_url":""}"#.into()
        } else if path.contains("/merge_requests/42") {
            r#"{"iid":42,"title":"GitLab MR","state":"opened","draft":false,"web_url":"https://gitlab.internal.example/org/sub/service/-/merge_requests/42","sha":"aaa111","source_branch":"feat","target_branch":"main","author":{"id":1,"username":"gl-user","avatar_url":""}}"#.into()
        } else {
            "[]".into()
        }
    })
    .await;

    let (bb_base, bb_srv) = mock_http(|path, request| {
        // Basic authentication combines the configured email with the separately saved token.
        assert!(request.lines().any(|line| line == "authorization: Basic cGVyY2hAZXhhbXBsZS5jb206YmItZTJl"));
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

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        format!(
            r#"
        [forge.providers.github]
        kind = "github"
        host = "github.com"
        api_url = "{gh_base}"
        graphql_url = "{gh_base}/graphql"

        [forge.providers.github.auth]
        token = "gh-e2e"

        [forge.providers.work-gitlab]
        kind = "gitlab"
        host = "gitlab.internal.example"
        api_url = "{gl_base}/api/v4"
        git_protocol = "ssh"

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
        basic_username = "perch@example.com"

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
        ),
    )
    .unwrap();

    let credentials = [("bb-cloud", "bb-e2e"), ("work-gitlab", "glpat-e2e")].map(|(id, value)| {
        perch_core::Setting::ForgeToken {
            id: perch_core::ForgeId::new(id).unwrap(),
            token: Some(perch_core::WriteOnlyToken::new(value)),
        }
    });
    perch_core::write_settings(&path, &credentials, &[]).unwrap();
    let drivers = perch_forges::default_drivers();
    let loaded = Config::load_loaded_from_with(&path, drivers.as_ref());
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    let config = loaded.config;

    let (registry, mut summaries) = build_registry(&config, &drivers);
    assert_eq!(registry.len(), 5);
    assert_eq!(summaries.len(), 5);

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
    assert_eq!(probed.len(), 6);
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
    assert!(
        !perch_forge::capabilities(bb_forge.as_ref()).contains(ForgeCapabilities::NOTIFICATIONS)
    );

    // 3. Same leaf name (`service`) on three hosts never collides in `perch-git` `Store`.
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

/// Run with the same GITLAB_TEST_* fixture as the adapter's live CE suite.
/// The subprocess isolates the engine's home and credentials from other tests.
#[test]
#[ignore = "requires a live GitLab CE project with an MR, discussion and pipeline"]
fn gitlab_ce_engine_opens_and_refreshes_a_merge_request() {
    with_live_merge_request(
        "gitlab_ce_engine_opens_and_refreshes_a_merge_request",
        false,
    );
}

#[test]
#[ignore = "requires the writable live GitLab CE fixture"]
fn gitlab_ce_engine_posts_replies_reviews_and_reactions() {
    with_live_merge_request("gitlab_ce_engine_posts_replies_reviews_and_reactions", true);
}

const ISSUE_INBOX: &str = "gitlab_only_engine_polls_todos_and_updates_an_issue";

#[test]
#[ignore = "requires the writable live GitLab CE fixture"]
fn gitlab_only_engine_polls_todos_and_updates_an_issue() {
    with_live_merge_request(ISSUE_INBOX, false);
}

const LIFECYCLE: &str = "gitlab_ce_engine_merges_a_disposable_request";

#[test]
#[ignore = "requires the writable live GitLab CE fixture"]
fn gitlab_ce_engine_merges_a_disposable_request() {
    with_live_merge_request(LIFECYCLE, false);
}

const AUTO_MERGE: &str = "gitlab_ce_engine_queues_auto_merge_for_the_reviewed_head";

#[test]
#[ignore = "requires the writable live GitLab CE fixture"]
fn gitlab_ce_engine_queues_auto_merge_for_the_reviewed_head() {
    with_live_merge_request(AUTO_MERGE, false);
}

fn with_live_merge_request(test_name: &str, exercise_comments: bool) {
    use perch_engine::backend::{Backend, Engine, Event, Lifetime};
    use std::process::Command;
    use std::time::{Duration, Instant};

    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let exercise_summary = test_name == "gitlab_ce_engine_opens_and_refreshes_a_merge_request";
    let project = std::env::var("GITLAB_TEST_PROJECT").expect("set GITLAB_TEST_PROJECT");
    if std::env::var_os("PERCH_TEST_LIVE_ENGINE_CHILD").is_none() {
        let lifecycle = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../perch-forge-gitlab/tests/live_ce/lifecycle.py"
        );
        let queued = (test_name == AUTO_MERGE).then(|| {
            let setup = Command::new("python3")
                .args(["-B", lifecycle, "prepare-queued"])
                .output()
                .unwrap();
            assert!(
                setup.status.success(),
                "could not prepare pending GitLab pipeline"
            );
            serde_json::from_slice::<serde_json::Value>(&setup.stdout).unwrap()
        });
        let project = queued
            .as_ref()
            .and_then(|row| row["repo"].as_str())
            .unwrap_or(&project);
        let home = tempfile::tempdir().unwrap();
        let mut proxy = Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/live_ce/proxy.py"
            ))
            .arg(home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(proxy.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let url = line.trim();
        let address = url.strip_prefix("https://").expect("live mTLS gateway URL");
        let (host, subpath) = address.split_once('/').unwrap_or((address, ""));
        let token_file =
            std::env::var("GITLAB_TEST_TOKEN_FILE").expect("set GITLAB_TEST_TOKEN_FILE");
        let quote = |s: &str| toml::Value::String(s.to_owned()).to_string();
        let tls_path = |file| quote(home.path().join(file).to_str().unwrap());
        let summary_config = if exercise_summary {
            let binary = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/live_ce/summary_cli.py");
            format!(
                r#"
[agent]
binary = {}
models = ["ce-summary"]
summary_provider = "claude-code"
summary_model = "ce-summary"
[agent.env_commands]
PERCH_CE_SUMMARY_FIXTURE = ["printf", "fixture-cli"]
"#,
                quote(binary),
            )
        } else {
            "[agent]\nsummary_model = \"off\"\n".into()
        };
        std::fs::write(
            home.path().join("config.toml"),
            format!(
                r#"
[forge.providers.live]
kind = "gitlab"
host = {}
api_url = {}
web_base_path = {}
git_protocol = "https"
[forge.providers.live.auth]
token_command = ["cat", {}]
[forge.providers.live.tls]
ca_cert = {}
client_cert = {}
client_key = {}
[forge.providers.live.access]
header_name = "X-Perch-Live"
header_command = ["printf", "fixture-access"]
[[repo]]
forge = "live"
path = {}
{summary_config}
"#,
                quote(host),
                quote(&format!("{url}/api/v4")),
                quote(&format!("/{subpath}")),
                quote(&token_file),
                tls_path("ca.pem"),
                tls_path("client.pem"),
                tls_path("client.key"),
                quote(project)
            ),
        )
        .unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        if test_name == LIFECYCLE || test_name == ISSUE_INBOX {
            let setup = Command::new("python3")
                .arg("-B")
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../perch-forge-gitlab/tests/live_ce/lifecycle.py"
                ))
                .arg(if test_name == ISSUE_INBOX {
                    "prepare-issue"
                } else {
                    "prepare-engine"
                })
                .output()
                .unwrap();
            assert!(
                setup.status.success(),
                "fixture setup: {}",
                String::from_utf8_lossy(&setup.stderr)
            );
            let native_ids = std::str::from_utf8(&setup.stdout).unwrap().trim();
            let (number, todo) = native_ids.split_once(' ').unwrap_or((native_ids, ""));
            command.env("GITLAB_TEST_MR_IID", number);
            if test_name == ISSUE_INBOX {
                command.env(
                    "PERCH_TEST_TODO_ID",
                    todo.parse::<u64>().unwrap().to_string(),
                );
            }
        }
        if let Some(row) = &queued {
            command.env("GITLAB_TEST_PROJECT", project).env(
                "GITLAB_TEST_MR_IID",
                row["iid"].as_u64().unwrap().to_string(),
            );
        }
        let status = command
            .args(["--exact", test_name, "--ignored", "--nocapture"])
            .env("PERCH_HOME", home.path())
            .env("PERCH_TEST_LIVE_HOST", host)
            .env("GH_CONFIG_DIR", home.path().join("gh"))
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env("PERCH_TEST_LIVE_ENGINE_CHILD", "1")
            .status()
            .unwrap();
        drop(proxy.stdin.take());
        assert!(proxy.wait().unwrap().success());
        if let Some(row) = queued {
            let receipt = Command::new("python3")
                .args([
                    "-B",
                    lifecycle,
                    "finish-queued",
                    &row["iid"].as_u64().unwrap().to_string(),
                ])
                .status()
                .unwrap();
            assert!(
                receipt.success(),
                "the forge did not enable auto-merge on the open MR"
            );
        }
        assert!(status.success());
        if exercise_summary {
            assert!(home.path().join("cli-summary-requested").is_file());
            assert!(!home.path().join("duplicate-cli-summary").exists());
        }
        return;
    }
    let key = RepoKey::new(&std::env::var("PERCH_TEST_LIVE_HOST").unwrap(), &project).unwrap();
    let unstarted = Engine::build(Lifetime::Service, perch_forges::default_drivers()).unwrap();
    let (backend, events) = Backend::in_process(unstarted.engine());
    let engine = unstarted.start(|_, _| {});
    let window = backend.open_window();
    let number = std::env::var("GITLAB_TEST_MR_IID")
        .ok()
        .map(|s| s.parse().unwrap())
        .unwrap_or(1);
    if test_name == ISSUE_INBOX {
        live_issue_inbox(&window, &events, &key, number);
        engine.shutdown();
        engine.wait_stopped();
        return;
    }
    let nav = window.open_subject(&key, ItemKind::PullRequest, number);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut subject = None;
    let mut opened_diff = false;
    let mut checked_summary = !exercise_summary;
    let mut checked_cached_summary = !exercise_summary;
    let mut discussion_at = None;
    let mut checks_generation = None;
    let mut refresh = None;
    loop {
        let (_, event) = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("timed out opening or refreshing the GitLab merge request");
        match event {
            Event::PullRequestReady {
                item,
                pull_request,
                navigation_id,
            } if navigation_id == nav => {
                assert_eq!(pull_request.repo, key);
                subject = Some((item.id.clone(), pull_request.head_sha.clone()));
            }
            Event::ReviewReady {
                item,
                pull_request: Some(pull),
                navigation_id,
                files,
                offline,
                ..
            } if navigation_id == nav => {
                assert_eq!(pull.repo, key);
                if test_name == AUTO_MERGE {
                    assert!(!offline && files.iter().any(|f| f.path == ".gitlab-ci.yml"));
                    window.merge_pull_request(
                        &item.id,
                        &key,
                        number,
                        &pull.head_sha,
                        perch_core::MergeMethod::Merge,
                        false,
                        true,
                        None,
                    );
                    let mut queued = false;
                    let mut refresh = None;
                    loop {
                        match events
                            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                            .unwrap()
                            .1
                        {
                            Event::PullRequestMergeFailed { message, .. } => {
                                panic!("auto-merge failed: {message}")
                            }
                            Event::PullRequestUpdated {
                                item_id,
                                pull_request,
                                merge_attempt_id: Some(_),
                                ..
                            } if item_id == item.id => {
                                assert!(pull_request.is_open() && !pull_request.merged);
                                queued = true;
                            }
                            Event::PullRequestOverviewLoading {
                                item_id,
                                repo,
                                number: iid,
                                head_sha,
                                status_generation,
                            } if queued
                                && item.id == item_id
                                && repo == key
                                && iid == number
                                && head_sha == pull.head_sha =>
                            {
                                refresh = Some(status_generation);
                            }
                            Event::PullRequestOverviewFailed {
                                item_id,
                                status_generation,
                                message,
                                ..
                            } if item.id == item_id && refresh == Some(status_generation) => {
                                panic!("queued merge request overview failed: {message}");
                            }
                            Event::PullRequestOverviewReady {
                                item_id,
                                repo,
                                number: iid,
                                overview,
                                status_generation,
                            } if item.id == item_id && refresh == Some(status_generation) => {
                                assert_eq!(
                                    (&repo, iid, &overview.head_sha),
                                    (&key, number, &pull.head_sha)
                                );
                                assert!(overview.may_merge());
                                break;
                            }
                            _ => {}
                        }
                    }
                    break;
                }
                assert!(!offline && files.iter().any(|file| file.path == "perch.txt"));
                subject = Some((item.id.clone(), pull.head_sha.clone()));
                if test_name == LIFECYCLE {
                    live_lifecycle(&window, &events, &item.id, &key, number, &pull.head_sha);
                    break;
                }
                opened_diff = true;
            }
            Event::DiscussionReady {
                item_id,
                discussion,
                fetched_at: Some(at),
            } if subject.as_ref().is_some_and(|(id, _)| *id == item_id) => {
                if test_name == LIFECYCLE || test_name == AUTO_MERGE {
                    continue;
                }
                assert!(discussion
                    .comments
                    .iter()
                    .any(|comment| comment.body == "perch MR note 1"));
                discussion_at = Some(at);
            }
            Event::ChecksReady {
                item_id,
                repo,
                number: iid,
                head_sha,
                status_generation,
                checks,
            } if subject
                .as_ref()
                .is_some_and(|(id, sha)| id == &item_id && sha == &head_sha) =>
            {
                if test_name == LIFECYCLE || test_name == AUTO_MERGE {
                    continue;
                }
                assert_eq!((repo, iid), (key.clone(), number));
                assert_eq!(checks.state, perch_core::CheckState::Passing);
                assert!(checks.runs.iter().any(|job| job.name == "perch-bridge"
                    && job.state == perch_core::CheckRunState::Success));
                assert!(checks
                    .runs
                    .iter()
                    .any(|job| job.name == "perch-allowed-failure"
                        && job.state == perch_core::CheckRunState::Neutral));
                checks_generation = Some(status_generation);
            }
            Event::DescriptionRewrite { item_id, state }
                if exercise_summary && subject.as_ref().is_some_and(|(id, _)| *id == item_id) =>
            {
                match state {
                    perch_engine::backend::DescriptionRewrite::Ready {
                        model, body, fresh, ..
                    } => {
                        assert_eq!(model, "ce-summary");
                        assert_eq!(body, "Reviewed the CE fixture diff.");
                        if fresh {
                            assert!(
                                !checked_summary,
                                "only the first rewrite may be freshly generated"
                            );
                            checked_summary = true;
                        } else if let Some((initial_discussion, _)) = refresh {
                            if discussion_at > Some(initial_discussion) {
                                checked_cached_summary = true;
                            }
                        }
                    }
                    perch_engine::backend::DescriptionRewrite::Failed { message } => {
                        panic!("CLI rewrite failed: {message}")
                    }
                    _ => {}
                }
            }
            Event::ReviewFailed {
                message,
                navigation_id,
            } if navigation_id == nav => panic!("opening the MR failed: {message}"),
            Event::PullRequestOverviewFailed {
                repo,
                number: iid,
                message,
                ..
            } if repo == key && iid == number => panic!("the MR overview failed: {message}"),
            Event::Notice(message) if refresh.is_some() => {
                let message_lower = message.to_ascii_lowercase();
                assert!(
                    ![
                        "discussion",
                        "checks",
                        "pipeline",
                        "pull request",
                        "merge request",
                        "overview",
                        "offline"
                    ]
                    .iter()
                    .any(|part| message_lower.contains(part)),
                    "refresh emitted a notice: {message}"
                );
            }
            Event::OpenItemRefreshed { item_id }
                if subject.as_ref().is_some_and(|(id, _)| *id == item_id) =>
            {
                if let Some((initial_discussion, initial_generation)) = refresh {
                    assert!(
                        discussion_at > Some(initial_discussion),
                        "explicit refresh did not publish the discussion"
                    );
                    assert!(
                        checks_generation > Some(initial_generation),
                        "explicit refresh did not publish checks"
                    );
                    assert!(
                        checked_cached_summary,
                        "the refreshed discussion did not publish its SQLite rewrite"
                    );
                    break;
                }
            }
            _ => {}
        }
        if opened_diff && checked_summary && refresh.is_none() {
            if let (Some((id, _)), Some(at), Some(generation)) =
                (&subject, discussion_at, checks_generation)
            {
                refresh = Some((at, generation));
                window.refresh_open_item(id);
            }
        }
    }
    if exercise_comments {
        let (item_id, head) = subject.unwrap();
        live_review_actions(&window, &events, &item_id, &key, number, &head);
    }
    engine.shutdown();
    engine.wait_stopped();
}

fn live_issue_inbox(
    window: &perch_engine::backend::Backend,
    events: &std::sync::mpsc::Receiver<(
        perch_engine::backend::WindowId,
        perch_engine::backend::Event,
    )>,
    repo: &RepoKey,
    number: u64,
) {
    use perch_engine::backend::{Event, StateChange, Status};
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(75);
    let next = |waiting: &str| {
        let (_, event) = events
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .unwrap_or_else(|error| panic!("GitLab issue/inbox waiting for {waiting}: {error}"));
        assert!(
            !matches!(event, Event::Status(Status::NoToken { .. })),
            "GitLab-only startup asked for a GitHub token"
        );
        event
    };
    let mut viewer = None;
    let mut todo = None;
    while viewer.is_none() || todo.is_none() {
        match next("To-Do and authenticated viewer") {
            Event::Forges(snapshot) => {
                viewer = snapshot
                    .summaries
                    .into_iter()
                    .find(|s| s.id.as_str() == "live")
                    .and_then(|s| s.viewer_identity)
                    .map(|v| v.login)
            }
            Event::NotificationsPolled(rows) => {
                todo = rows
                    .into_iter()
                    .find(|r| r.is_about(repo, ItemKind::Issue, number))
            }
            _ => {}
        }
    }
    let todo = todo.unwrap();
    assert!(todo.id.starts_with("forge:live:gl:todo:"));
    let nav = window.open_notification(&todo).unwrap();
    let mut item_id = None;
    let mut read = false;
    while item_id.is_none() || !read {
        match next("open issue and local read confirmation") {
            Event::IssueReady {
                navigation_id,
                item,
                issue,
                offline: false,
                ..
            } if navigation_id == nav => {
                assert_eq!((issue.repo.clone(), issue.number), (repo.clone(), number));
                item_id = Some(item.id.clone());
            }
            Event::Notifications(rows) | Event::NotificationsPolled(rows) => {
                read |= rows
                    .iter()
                    .any(|r| r.id == todo.id && r.local_read && !r.unread);
            }
            _ => {}
        }
    }
    let item = item_id.unwrap();
    let verify_todo = |state: &str| {
        let status = std::process::Command::new("python3")
            .args([
                "-B",
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../perch-forge-gitlab/tests/live_ce/lifecycle.py"
                ),
                "check-todo",
                state,
            ])
            .arg(std::env::var("PERCH_TEST_TODO_ID").unwrap())
            .status()
            .unwrap();
        assert!(status.success(), "expected the GitLab To-Do to be {state}");
    };
    verify_todo("pending");
    window.done_notification(&todo);
    verify_todo("done");
    let login = viewer.unwrap();
    window.assignable_users(repo, number, ItemKind::Issue);
    loop {
        if let Event::AssignableUsers {
            users: Some(users), ..
        } = next("eligible assignees")
        {
            assert!(users.iter().any(|u| u.login == login));
            break;
        }
    }
    window.set_assigned(&item, &login, true);
    loop {
        if let Event::IssueUpdated { issue, .. } = next("confirmed assignment") {
            if issue.assignees.contains(&login) {
                break;
            }
        }
    }
    let sent = window.close_issue(
        &item,
        "Verified by the GitLab-only engine",
        perch_core::IssueCloseReason::Completed,
    );
    loop {
        if let Event::IssueClosed { token, result, .. } = next("close receipt") {
            if token == sent {
                result.unwrap();
                break;
            }
        }
    }
    window.change_state(&item, StateChange::Reopen);
    loop {
        if let Event::IssueUpdated { issue, .. } = next("reopen receipt") {
            if issue.is_open() {
                break;
            }
        }
    }
}

fn live_lifecycle(
    window: &perch_engine::backend::Backend,
    events: &std::sync::mpsc::Receiver<(
        perch_engine::backend::WindowId,
        perch_engine::backend::Event,
    )>,
    id: &str,
    repo: &RepoKey,
    number: u64,
    head: &str,
) {
    use perch_engine::backend::{Event, StateChange};
    let wait = |description: &str, matches: fn(&perch_core::PullRequest) -> bool| {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(45);
        loop {
            match events
                .recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
                .unwrap_or_else(|_| panic!("timed out waiting for {description}"))
                .1
            {
                Event::PullRequestUpdated {
                    item_id,
                    pull_request,
                    ..
                } if item_id == id && matches(&pull_request) => return,
                Event::PullRequestMergeFailed { message, .. } => panic!("{description}: {message}"),
                Event::Notice(message) => eprintln!("{description}: {message}"),
                _ => {}
            }
        }
    };
    window.set_draft(id, true);
    wait("draft", |pr| pr.draft);
    window.set_draft(id, false);
    wait("ready for review", |pr| !pr.draft);
    window.change_state(id, StateChange::ClosePullRequest);
    wait("closed", |pr| !pr.is_open());
    window.change_state(id, StateChange::Reopen);
    wait("reopened", |pr| pr.is_open());
    window.merge_pull_request(
        id,
        repo,
        number,
        head,
        perch_core::MergeMethod::Merge,
        false,
        false,
        None,
    );
    wait("merged", |pr| pr.merged);
}

fn live_review_actions(
    window: &perch_engine::backend::Backend,
    events: &std::sync::mpsc::Receiver<(
        perch_engine::backend::WindowId,
        perch_engine::backend::Event,
    )>,
    id: &str,
    repo: &RepoKey,
    number: u64,
    head: &str,
) {
    use perch_core::{CommentPlace, ReactionKind};
    use perch_engine::backend::Event;
    fn next<T>(
        events: &std::sync::mpsc::Receiver<(perch_engine::backend::WindowId, Event)>,
        action: &str,
        see: impl Fn(Event) -> Option<T>,
    ) -> T {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
        loop {
            let (_, e) = events
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .unwrap_or_else(|_| panic!("timed out waiting for {action}"));
            if let Event::PullRequestReviewFailed { message, .. } = &e {
                panic!("{action}: {message}");
            }
            if let Event::Notice(message) = &e {
                eprintln!("{action}: {message}");
            }
            if let Some(answer) = see(e) {
                return answer;
            }
        }
    }
    let unique = format!("Perch workflow {}", jiff::Timestamp::now().as_nanosecond());
    let mut created = Vec::new();
    for suffix in ["first", "second"] {
        let body = format!("{unique} {suffix}");
        let token = window.post_issue_comment(id, &body);
        let row = next(events, "posting a comment", |e| match e {
            Event::IssueCommentPosted {
                token: t, result, ..
            } if t == token => Some(result.unwrap()),
            _ => None,
        });
        assert_eq!(row.body, body);
        let key = row
            .target_key()
            .unwrap_or_else(|| panic!("posted comment missing target key: {row:?}"));
        assert!(row.id > 0 && !key.is_empty() && !row.user.is_empty());
        created.push(row);
    }
    assert_ne!(created[0].id, created[1].id);
    let first = &created[0];
    let first_key = first.remote_id.clone().unwrap();
    let edited = format!("{unique} edited");
    window.update_remote_comment(id, &first_key, CommentPlace::Conversation, &edited);
    next(events, "editing a comment", |e| match e {
        Event::DiscussionReady { discussion, .. }
            if discussion
                .comments
                .iter()
                .any(|c| c.id == first.id && c.body == edited)
                && discussion.comments.iter().any(|c| c.id == created[1].id) =>
        {
            Some(())
        }
        _ => None,
    });
    for add in [true, false] {
        window.set_reaction(id, &first_key, ReactionKind::Heart, add);
        next(events, "changing a reaction", |e| match e {
            Event::ReactionsUpdated {
                target, reactions, ..
            } if target == first_key => {
                assert_eq!(reactions.viewer_reacted(ReactionKind::Heart), add);
                Some(())
            }
            Event::Notice(message) if message.to_ascii_lowercase().contains("reaction") => {
                panic!("reaction refused (add={add}): {message}")
            }
            _ => None,
        });
    }

    let inline = format!("{unique} inline");
    window.save_draft(
        id,
        None,
        Some(perch_core::comments::Anchor {
            path: "perch.txt".into(),
            side: perch_core::Side::Right,
            start_line: 1,
            line: 1,
            commit_sha: head.into(),
        }),
        &inline,
        None,
    );
    let local_thread = next(events, "saving an inline draft", |e| match e {
        Event::CommentThreads { threads, .. } => threads
            .iter()
            .find(|t| t.messages.iter().any(|m| m.body == inline))
            .map(|t| t.id.clone()),
        _ => None,
    });
    let attempt = window
        .submit_pull_request_review(
            id,
            repo,
            number,
            head,
            "",
            perch_core::PullReviewEvent::Comment,
        )
        .unwrap();
    next(events, "submitting an inline review", |e| match e {
        Event::PullRequestReviewSubmitted {
            attempt_id,
            posted,
            unmatched,
            failed,
            ..
        } if attempt_id == attempt => {
            assert_eq!(posted, 1);
            assert!(unmatched.is_empty() && failed.is_empty());
            Some(())
        }
        _ => None,
    });
    let reply = format!("{unique} reply");
    let token = window.reply_to_thread(id, &local_thread, &reply);
    next(events, "replying to a posted draft", |e| match e {
        Event::ReplyPosted {
            token: t, result, ..
        } if t == token => {
            result.unwrap();
            Some(())
        }
        _ => None,
    });
    window.resolve_thread(id, &local_thread, true);
    next(events, "resolving a discussion", |e| match e {
        Event::CommentThreads { threads, .. }
            if threads.iter().any(|t| t.id == local_thread && t.resolved) =>
        {
            Some(())
        }
        _ => None,
    });
    // Remove only the notes created by this run, after verifying native read-back.
    window.refresh_open_item(id);
    let inline_nodes = next(events, "reading posted inline notes", |e| match e {
        Event::DiscussionReady { discussion, .. } => {
            let nodes = discussion
                .review_comments
                .iter()
                .filter(|c| c.body == inline || c.body == reply)
                .filter_map(|c| c.target_key().map(str::to_owned))
                .collect::<Vec<_>>();
            (nodes.len() == 2).then_some(nodes)
        }
        _ => None,
    });
    for (node, kind) in inline_nodes
        .into_iter()
        .rev()
        .map(|n| (n, CommentPlace::Line))
        .chain(created.into_iter().filter_map(|c| {
            c.target_key()
                .map(|k| (k.to_owned(), CommentPlace::Conversation))
        }))
    {
        window.delete_remote_comment(id, &perch_core::RemoteId::new(&node), kind);
        next(events, "deleting the fixture note", |e| match e {
            Event::DiscussionReady {
                discussion,
                fetched_at: Some(_),
                ..
            } if discussion.comments.iter().all(|c| !c.matches_target(&node))
                && discussion
                    .review_comments
                    .iter()
                    .all(|c| !c.matches_target(&node)) =>
            {
                Some(())
            }
            _ => None,
        });
    }
}
