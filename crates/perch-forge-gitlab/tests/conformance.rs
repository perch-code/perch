//! Conformance and self-hosted integration tests for `GitLabForge`,
//! covering nested subgroups, corporate Access proxy headers, inline diff
//! notes, draft notes + fallback, thread resolution, pipelines, and To-Dos.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use perch_core::{
    DiffRefs, ForgeAccessConfig, ForgeAuthConfig, ForgeConfig, ForgeId, ForgeKind, GitProtocol,
    ItemKind, RemoteId, RepoKey, Side, SubjectKey,
};
use perch_forge::{DiffAnchor, Forge, InlineCommentDraft, ReviewSubmission, ReviewVerdict};
use perch_forge_conformance::{
    assert_capability_consistency, assert_core_read_contract, assert_url_and_identity_contract,
};
use perch_forge_gitlab::GitLabForge;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn start_mock_gitlab(
    support_draft_notes: bool,
) -> (
    String,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let approvals = Arc::new(AtomicUsize::new(0));
    let bulk_publishes = Arc::new(AtomicUsize::new(0));
    let approvals_c = Arc::clone(&approvals);
    let bulk_c = Arc::clone(&bulk_publishes);

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let approvals_c = Arc::clone(&approvals_c);
            let bulk_c = Arc::clone(&bulk_c);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let lower = req.to_ascii_lowercase();
                assert!(
                    lower.contains("private-token: glpat-test"),
                    "missing PRIVATE-TOKEN in request: {req}"
                );
                assert!(
                    lower.contains("cf-access-token: access-jwt-ok"),
                    "missing cf-access-token in request: {req}"
                );

                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");

                let (status, body) = if path == "/api/v4/user" {
                    (
                        "200 OK",
                        r#"{"id":1,"username":"tyson","name":"Tyson","avatar_url":""}"#,
                    )
                } else if method == "GET" && path == "/api/v4/projects/111" {
                    ("200 OK", r#"{"path_with_namespace":"Team/Fork/Worker"}"#)
                } else if method == "GET" && path.ends_with("/merge_requests/42") {
                    (
                        "200 OK",
                        r#"{
                            "iid": 42,
                            "title": "Add nested subgroup support",
                            "description": "Supports self-hosted GitLab.",
                            "state": "opened",
                            "draft": false,
                            "web_url": "https://gitlab.internal.example/org/storage/r2/worker/-/merge_requests/42",
                            "sha": "head111",
                            "source_branch": "feat/gitlab",
                            "source_project_id": 111,
                            "target_project_id": 222,
                            "target_branch": "main",
                            "diff_refs": {"base_sha":"base000","start_sha":"start000","head_sha":"head111"},
                            "author": {"id":1,"username":"tyson","avatar_url":""},
                            "detailed_merge_status": "mergeable",
                            "has_conflicts": false,
                            "references": {"full":"org/storage/r2/worker!42"}
                        }"#,
                    )
                } else if method == "GET" && path.contains("/merge_requests/42/discussions") {
                    (
                        "200 OK",
                        r#"[{
                            "id": "disc-abc",
                            "notes": [{
                                "id": 501,
                                "body": "Check error handling here",
                                "author": {"id":2,"username":"reviewer","avatar_url":""},
                                "system": false,
                                "resolvable": true,
                                "resolved": false,
                                "position": {
                                    "head_sha": "head111",
                                    "old_path": "src/lib.rs",
                                    "new_path": "src/lib.rs",
                                    "new_line": 12
                                }
                            }]
                        }]"#,
                    )
                } else if method == "GET" && path.contains("/merge_requests?") {
                    (
                        "200 OK",
                        r#"[{
                            "iid": 42,
                            "title": "Add nested subgroup support",
                            "state": "opened",
                            "draft": false,
                            "web_url": "https://gitlab.internal.example/org/storage/r2/worker/-/merge_requests/42",
                            "author": {"id":1,"username":"tyson","avatar_url":""},
                            "references": {"full":"org/storage/r2/worker!42"}
                        }]"#,
                    )
                } else if method == "POST" && path.ends_with("/draft_notes") {
                    if support_draft_notes {
                        ("201 Created", r#"{"id":777}"#)
                    } else {
                        ("404 Not Found", r#"{"message":"404 Not Found"}"#)
                    }
                } else if method == "POST" && path.ends_with("/draft_notes/bulk_publish") {
                    bulk_c.fetch_add(1, Ordering::SeqCst);
                    ("204 No Content", "")
                } else if method == "POST" && path.ends_with("/merge_requests/42/discussions") {
                    (
                        "201 Created",
                        r#"{"id":"disc-new","notes":[{"id":601,"body":"Nit","system":false}]}"#,
                    )
                } else if method == "POST" && path.ends_with("/merge_requests/42/notes") {
                    ("201 Created", r#"{"id":602,"body":"LGTM","system":false}"#)
                } else if method == "POST" && path.ends_with("/merge_requests/42/approve") {
                    approvals_c.fetch_add(1, Ordering::SeqCst);
                    ("201 Created", r#"{"approved":true}"#)
                } else if method == "PUT" && path.ends_with("/discussions/disc-abc") {
                    ("200 OK", r#"{"id":"disc-abc"}"#)
                } else if method == "GET" && path.contains("/merge_requests/42/pipelines") {
                    (
                        "200 OK",
                        r#"[{"id":9001,"sha":"head111","status":"success","web_url":"https://gitlab.internal.example/org/storage/r2/worker/-/pipelines/9001"}]"#,
                    )
                } else if method == "GET" && path.contains("/pipelines/9001/jobs") {
                    (
                        "200 OK",
                        r#"[{"name":"cargo-test","stage":"test","status":"success","web_url":"https://gitlab.internal.example/job/1"}]"#,
                    )
                } else if method == "GET"
                    && (path.contains("/pipelines/9001/bridges")
                        || path.contains("/merge_requests/42/reviewers"))
                {
                    ("200 OK", "[]")
                } else if method == "GET" && path.starts_with("/api/v4/todos") {
                    (
                        "200 OK",
                        r#"[{"id":88,"action_name":"review_requested","target_type":"MergeRequest","target_url":"https://gitlab.internal.example/org/storage/r2/worker/-/merge_requests/42","body":"Review requested","state":"pending","project":{"path_with_namespace":"org/storage/r2/worker"},"target":{"iid":42,"title":"Add nested subgroup support"}}]"#,
                    )
                } else if method == "POST" && path.ends_with("/todos/88/mark_as_done") {
                    ("201 Created", r#"{"id":88,"state":"done"}"#)
                } else {
                    ("200 OK", "{}")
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
    (
        format!("http://{addr}/api/v4"),
        approvals,
        bulk_publishes,
        task,
    )
}

fn gitlab_config(api_url: String) -> ForgeConfig {
    ForgeConfig {
        id: ForgeId::new("work-gitlab").expect("valid forge ID"),
        kind: ForgeKind::GitLab,
        host: "gitlab.internal.example".into(),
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
            token: Some("glpat-test".into()),
        },
        access: Some(ForgeAccessConfig {
            header_name: Some("cf-access-token".into()),
            header_command: vec!["sh".into(), "-c".into(), "printf 'access-jwt-ok'".into()],
            headers_json_command: vec![],
            ttl_secs: 300,
            remediation: None,
        }),
        tls: None,
    }
}

#[tokio::test]
async fn gitlab_forge_passes_conformance_and_full_mr_review_workflow() {
    let (api_url, approvals, bulk_publishes, server) = start_mock_gitlab(true).await;
    let forge = GitLabForge::from_config(&gitlab_config(api_url)).unwrap();

    let repo = RepoKey::new("gitlab.internal.example", "org/storage/r2/worker").unwrap();
    assert_url_and_identity_contract(&forge, &repo, 42);
    assert_capability_consistency(&forge);

    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 42);
    assert_core_read_contract(&forge, &subject).await;
    assert_eq!(
        forge
            .fetch_change_request(&subject)
            .await
            .unwrap()
            .head_repo
            .unwrap()
            .as_str(),
        "gitlab.internal.example/Team/Fork/Worker"
    );

    // Submit review with batched draft note + summary + approve.
    forge
        .submit_review(
            &subject,
            ReviewSubmission {
                verdict: ReviewVerdict::Approve,
                body: Some("LGTM".into()),
                commit_sha: "head111".into(),
                comments: vec![InlineCommentDraft {
                    anchor: DiffAnchor {
                        path: "src/lib.rs".into(),
                        old_path: None,
                        side: Side::Right,
                        start_line: Some(10),
                        line: 12,
                        commit_sha: "head111".into(),
                        diff_refs: Some(DiffRefs {
                            base_sha: "base000".into(),
                            start_sha: "start000".into(),
                            head_sha: "head111".into(),
                        }),
                    },
                    body: "Nit".into(),
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(bulk_publishes.load(Ordering::SeqCst), 1);
    assert_eq!(approvals.load(Ordering::SeqCst), 1);

    // Resolve discussion thread.
    assert!(forge
        .set_discussion_resolved(&subject, &RemoteId::new("gl:disc:disc-abc"), true)
        .await
        .unwrap());

    // Fetch CI pipeline jobs.
    let checks = forge
        .ci()
        .unwrap()
        .fetch_checks(&subject, "head111")
        .await
        .unwrap();
    assert_eq!(checks.state, perch_core::CheckState::Passing);
    assert_eq!(checks.runs.len(), 1);
    assert_eq!(checks.runs[0].name, "cargo-test");

    // Poll To-Dos and mark done.
    let notifs = forge.notifications().unwrap();
    let poll = notifs.poll_notifications(None).await.unwrap();
    let perch_forge::Conditional::Changed { value, .. } = poll else {
        panic!("expected changed notifications");
    };
    assert_eq!(value.threads.len(), 1);
    assert_eq!(value.threads[0].id, "gl:todo:88");
    assert!(matches!(
        notifs.mark_done(&RemoteId::new("gl:todo:bad/id")).await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
    ));
    notifs
        .mark_done(&RemoteId::new("gl:todo:88"))
        .await
        .unwrap();

    server.abort();
}

#[tokio::test]
async fn gitlab_submit_review_falls_back_to_direct_discussions_when_draft_notes_unavailable() {
    let (api_url, approvals, bulk_publishes, server) = start_mock_gitlab(false).await;
    let forge = GitLabForge::from_config(&gitlab_config(api_url)).unwrap();
    let repo = RepoKey::new("gitlab.internal.example", "org/storage/r2/worker").unwrap();
    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 42);

    forge
        .submit_review(
            &subject,
            ReviewSubmission {
                verdict: ReviewVerdict::Comment,
                body: None,
                commit_sha: "head111".into(),
                comments: vec![InlineCommentDraft {
                    anchor: DiffAnchor {
                        path: "src/lib.rs".into(),
                        old_path: None,
                        side: Side::Right,
                        start_line: None,
                        line: 12,
                        commit_sha: "head111".into(),
                        diff_refs: None,
                    },
                    body: "Nit".into(),
                }],
            },
        )
        .await
        .unwrap();

    assert_eq!(bulk_publishes.load(Ordering::SeqCst), 0);
    assert_eq!(approvals.load(Ordering::SeqCst), 0);
    server.abort();
}

mod reads {
    use super::*;
    use perch_core::{CheckRunState, CheckState, ReviewDecision};
    use perch_forge::{Conditional, ForgeError};

    #[test]
    fn adapter_scopes_media_credentials_to_its_api_and_web_mounts() {
        let mut config = gitlab_config("https://gitlab.internal.example/tools/git/api/v4".into());
        config.web_base_path = Some("/tools/git".into());
        let forge = GitLabForge::from_config(&config).unwrap();
        for (path, expected) in [
            ("/tools/git/uploads/image", true),
            ("/tools/gitlab/image", false),
            ("/other/image", false),
        ] {
            assert_eq!(
                forge.authenticates_media(&format!("https://gitlab.internal.example{path}")),
                expected
            );
        }
        for mount in ["//foreign.example", "/x/../sibling", "/x%2f.."] {
            config.web_base_path = Some(mount.into());
            assert!(GitLabForge::from_config(&config).is_err());
        }
    }

    struct Reply {
        status: u16,
        headers: &'static str,
        body: String,
    }

    impl Reply {
        fn json(body: impl Into<String>) -> Self {
            Self {
                status: 200,
                headers: "",
                body: body.into(),
            }
        }

        fn with_headers(mut self, headers: &'static str) -> Self {
            self.headers = headers;
            self
        }

        fn status(code: u16) -> Self {
            Self {
                status: code,
                ..Self::json("{}")
            }
        }
    }

    struct Server(tokio::task::JoinHandle<()>);
    impl Drop for Server {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    async fn mock(
        respond: impl Fn(&str, &str) -> Reply + Send + Sync + 'static,
    ) -> (GitLabForge, Server) {
        mock_with(|_| (), respond).await
    }

    async fn mock_with(
        configure: impl FnOnce(&mut ForgeConfig),
        respond: impl Fn(&str, &str) -> Reply + Send + Sync + 'static,
    ) -> (GitLabForge, Server) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let respond = Arc::new(respond);
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let respond = respond.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0; 4096];
                    while !request.windows(4).any(|s| s == b"\r\n\r\n") {
                        let n = socket.read(&mut chunk).await.unwrap();
                        if n == 0 {
                            return;
                        }
                        request.extend(&chunk[..n]);
                    }
                    let request = String::from_utf8(request).unwrap();
                    let path = request.split_ascii_whitespace().nth(1).unwrap();
                    let reply = respond(path, &request.to_ascii_lowercase());
                    let wire = format!(
                        "HTTP/1.1 {} result\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                        reply.status,
                        reply.headers,
                        reply.body.len(),
                        reply.body
                    );
                    let _ = socket.write_all(wire.as_bytes()).await;
                });
            }
        });
        let mut config = gitlab_config(format!("http://{addr}/api/v4"));
        config.access = None;
        configure(&mut config);
        (GitLabForge::from_config(&config).unwrap(), Server(task))
    }

    fn key(kind: ItemKind, n: u64) -> SubjectKey {
        SubjectKey::new(
            RepoKey::new("gitlab.internal.example", "Team/Sub/Proj").unwrap(),
            kind,
            n,
        )
    }

    fn changed<T>(read: Conditional<T>) -> (T, String) {
        let Conditional::Changed {
            value,
            validator: Some(validator),
        } = read
        else {
            panic!("expected a changed read with a validator")
        };
        (value, validator)
    }

    #[tokio::test]
    async fn conditional_reads_include_the_issue_body_and_all_discussion_pages() {
        let version = Arc::new(AtomicUsize::new(0));
        let epoch = version.clone();
        let (forge, _server) = mock(move |path, headers| {
            let resource = path.strip_prefix("/api/v4/projects/Team%2FSub%2FProj/").unwrap();
            match resource {
                "merge_requests/42" if headers.contains("if-none-match: \"mr1\"") => Reply::status(304),
                "merge_requests/42" => Reply::json(r#"{"iid":42,"title":"PR","description":"MR body"}"#).with_headers("ETag: \"mr1\"\r\n"),
                "issues/42" if headers.contains("if-none-match: \"issue1\"") => Reply::status(304),
                "issues/42" => Reply::json(r#"{"iid":42,"description":"Issue body","web_url":"https://gitlab.internal.example/Team/Sub/Proj/-/issues/42"}"#).with_headers("ETag: \"issue1\"\r\n"),
                "issues/42/discussions?per_page=100&page=1" => Reply::json(r#"[{"id":"one","notes":[{"id":1,"body":"first"}]}]"#).with_headers("X-Next-Page: 2\r\nETag: \"constant-first-page\"\r\n"),
                "issues/42/discussions?per_page=100&page=2" => Reply::json(format!(r#"[{{"id":"two","notes":[{{"id":2,"body":"edit {}"}}]}}]"#,epoch.load(Ordering::SeqCst))),
                _ => Reply::status(404)
            }
        }).await;
        let issue = key(ItemKind::Issue, 42);
        let (discussion, validator) = changed(
            forge
                .fetch_discussion_conditional(&issue, None)
                .await
                .unwrap(),
        );
        assert_eq!(discussion.node_id, "gl:issue:42");
        assert_eq!(discussion.body, "Issue body");
        assert_eq!(discussion.comments.len(), 2);
        assert!(discussion.comments[1]
            .html_url
            .ends_with("/issues/42#note_2"));
        assert!(matches!(
            forge
                .fetch_discussion_conditional(&issue, Some(&validator))
                .await
                .unwrap(),
            Conditional::Unchanged
        ));
        version.store(1, Ordering::SeqCst);
        let (updated, _) = changed(
            forge
                .fetch_discussion_conditional(&issue, Some(&validator))
                .await
                .unwrap(),
        );
        assert_eq!(updated.comments[1].body, "edit 1");
        let mr = key(ItemKind::PullRequest, 42);
        let (pull, etag) = changed(
            forge
                .fetch_change_request_conditional(&mr, None)
                .await
                .unwrap(),
        );
        assert_eq!(pull.title, "PR");
        assert!(matches!(
            forge
                .fetch_change_request_conditional(&mr, Some(&etag))
                .await
                .unwrap(),
            Conditional::Unchanged
        ));
    }

    #[tokio::test]
    async fn overview_distinguishes_approval_states_and_reports_unavailable_credentials() {
        let (forge, _server) = mock(|path, _| {
            let resource = path.split_once("/merge_requests/").unwrap().1;
            let (number, field) = resource.split_once('/').unwrap_or((resource, ""));
            match (number, field.split('?').next().unwrap()) {
                ("1", "approvals") => Reply::json(r#"{"approved":false,"approvals_left":0}"#),
                ("2", "approvals") => Reply::json(r#"{"approved":null,"approvals_left":null}"#),
                ("3", "approvals") => Reply::json(r#"{"approved":true,"approvals_left":0}"#),
                ("4", "approvals") => Reply::status(401),
                ("5", "reviewers") => Reply::status(429).with_headers("Retry-After: 30\r\n"),
                ("6", "approvals") => Reply::status(404),
                ("7", "approvals") => Reply::json("<html><title>Login</title></html>")
                    .with_headers("Content-Type: text/html\r\n"),
                ("8", "approvals") => Reply::json(r#"{"approved":false,"approvals_left":1}"#),
                ("2", "reviewers") => Reply::json(r#"[{"state":"requested_changes"}]"#),
                ("3", "reviewers") => Reply::json(r#"[{"review_state":"changes_requested"}]"#),
                (_, "reviewers") => Reply::json("[]"),
                (_, "approvals") => Reply::json(r#"{"approved":true}"#),
                (_, "") => Reply::json(format!(r#"{{"iid":{number}}}"#)),
                _ => Reply::status(404),
            }
        })
        .await;
        for (n, expected) in [
            (1, None),
            (2, Some(ReviewDecision::ChangesRequested)),
            (3, Some(ReviewDecision::ChangesRequested)),
            (6, None),
            (8, Some(ReviewDecision::ReviewRequested)),
            (9, Some(ReviewDecision::Approved)),
        ] {
            assert_eq!(
                forge
                    .fetch_change_overview(&key(ItemKind::PullRequest, n))
                    .await
                    .unwrap()
                    .review_decision,
                expected,
                "MR {n}"
            );
        }
        assert!(matches!(
            forge
                .fetch_change_overview(&key(ItemKind::PullRequest, 4))
                .await,
            Err(ForgeError::Unauthorized { .. })
        ));
        assert!(matches!(
            forge
                .fetch_change_overview(&key(ItemKind::PullRequest, 5))
                .await,
            Err(ForgeError::RateLimited {
                retry_after_secs: Some(30),
                ..
            })
        ));
        assert!(matches!(
            forge
                .fetch_change_overview(&key(ItemKind::PullRequest, 7))
                .await,
            Err(ForgeError::AccessExpired { .. })
        ));
    }

    #[tokio::test]
    async fn checks_select_the_requested_head_and_page_jobs_and_downstream_bridges_in_its_project()
    {
        let version = Arc::new(AtomicUsize::new(0));
        let epoch = version.clone();
        let (forge,_server) = mock(move |path,_| {
            let resource = path.strip_prefix("/api/v4/projects/").unwrap();
            match resource {
                "Team%2FSub%2FProj/merge_requests/42/pipelines?per_page=100&page=1" => Reply::json(r#"[{"id":2,"sha":"newer","project_id":18,"status":"failed"}]"#).with_headers("X-Next-Page: 2\r\n"),
                "Team%2FSub%2FProj/merge_requests/42/pipelines?per_page=100&page=2" => Reply::json(r#"[{"id":1,"sha":"wanted","project_id":18,"status":"success"}]"#),
                "18/pipelines/1/jobs?per_page=100&page=1" => Reply::json(r#"[{"name":"lint","status":"failed","allow_failure":true}]"#).with_headers("X-Next-Page: 2\r\n"),
                "18/pipelines/1/jobs?per_page=100&page=2" => Reply::json(r#"[{"name":"test","status":"success"}]"#),
                "18/pipelines/1/bridges?per_page=100&page=1" => Reply::json(r#"[{"name":"deploy","status":"manual","allow_failure":true}]"#).with_headers("X-Next-Page: 2\r\n"),
                "18/pipelines/1/bridges?per_page=100&page=2" => {
                    let status = if epoch.load(Ordering::SeqCst) == 0 { "running" } else { "success" };
                    Reply::json(format!(r#"[{{"name":"child","status":"success","downstream_pipeline":{{"id":9,"status":"{status}","web_url":"https://gitlab.internal.example/child"}}}}]"#))
                }
                "18/pipelines/2/jobs?per_page=100&page=1" => Reply::status(403),
                "18/pipelines/2/bridges?per_page=100&page=1" => Reply::json("[]"),
                _ => Reply::status(404),
            }
        }).await;
        let key = key(ItemKind::PullRequest, 42);
        let ci = forge.ci().unwrap();
        let checks = ci.fetch_checks(&key, "wanted").await.unwrap();
        assert_eq!(checks.runs.len(), 4);
        assert_eq!(checks.runs[0].state, CheckRunState::Neutral);
        assert_eq!(checks.runs[2].state, CheckRunState::Neutral);
        assert_eq!(checks.runs[3].state, CheckRunState::Pending);
        assert_eq!(
            checks.runs[3].url.as_deref(),
            Some("https://gitlab.internal.example/child")
        );
        let (_, validator) = changed(ci.probe_checks(&key, "wanted", None).await.unwrap());
        assert!(matches!(
            ci.probe_checks(&key, "wanted", Some(&validator))
                .await
                .unwrap(),
            Conditional::Unchanged
        ));
        version.store(1, Ordering::SeqCst);
        let (updated, _) = changed(
            ci.probe_checks(&key, "wanted", Some(&validator))
                .await
                .unwrap(),
        );
        assert!(
            matches!(updated,perch_forge::CheckProbe::Complete(c) if c.runs[3].state == CheckRunState::Success)
        );
        assert_eq!(
            ci.fetch_checks(&key, "missing").await.unwrap().state,
            CheckState::Unknown
        );
        assert!(matches!(
            ci.fetch_checks(&key, "newer").await,
            Err(ForgeError::Forbidden(_))
        ));
    }
    #[tokio::test]
    async fn credential_rotation_discards_every_page_and_the_previous_accounts_validators() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_owned();
        std::fs::write(&path, "glpat-before").unwrap();
        let rotate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let rotate_now = rotate.clone();
        let token_file = path.clone();
        let malformed_was_sent = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let malformed = malformed_was_sent.clone();
        let (forge, _server) = mock_with(
            |config| {
                config.auth.token = None;
                config.auth.token_command = vec!["cat".into(), path.to_str().unwrap().into()];
            },
            move |url, headers| {
                let before = headers.contains("private-token: glpat-before");
                if headers.contains("if-none-match: *") {
                    malformed.store(true, Ordering::SeqCst);
                }
                if url.ends_with("/merge_requests/42") {
                    if headers.contains("if-none-match: \"same\"") {
                        return Reply::status(304);
                    }
                    return Reply::json(r#"{"iid":42,"title":"same"}"#)
                        .with_headers("ETag: \"same\"\r\n");
                }
                if url.ends_with("/issues/42") {
                    return Reply::json(r#"{"iid":42,"description":"body"}"#)
                        .with_headers("ETag: \"same\"\r\n");
                }
                let page = if url.ends_with("page=1") { 1 } else { 2 };
                if page == 2 && before && rotate_now.load(Ordering::SeqCst) {
                    std::fs::write(&token_file, "glpat-after").unwrap();
                    return Reply::status(401);
                }
                let who = if before { "before" } else { "after" };
                let reply = Reply::json(format!(
                    r#"[{{"id":"{page}","notes":[{{"id":{page},"body":"{who}"}}]}}]"#
                ));
                if page == 1 {
                    reply.with_headers("X-Next-Page: 2\r\n")
                } else {
                    reply
                }
            },
        )
        .await;
        let issue = key(ItemKind::Issue, 42);
        let mr = key(ItemKind::PullRequest, 42);
        let (_, mr_tag) = changed(
            forge
                .fetch_change_request_conditional(&mr, None)
                .await
                .unwrap(),
        );
        let (_, initial) = changed(
            forge
                .fetch_discussion_conditional(&issue, None)
                .await
                .unwrap(),
        );
        rotate.store(true, Ordering::SeqCst);
        let (fresh, _) = changed(
            forge
                .fetch_discussion_conditional(&issue, Some(&initial))
                .await
                .unwrap(),
        );
        assert_eq!(
            fresh
                .comments
                .iter()
                .map(|n| n.body.as_str())
                .collect::<Vec<_>>(),
            ["after", "after"]
        );
        let (_, current) = changed(
            forge
                .fetch_change_request_conditional(&mr, Some(&mr_tag))
                .await
                .unwrap(),
        );
        let mut corrupt: serde_json::Value = serde_json::from_str(&current).unwrap();
        corrupt["value"] = "gl:mr-etag:*".into();
        let corrupt = corrupt.to_string();
        changed(
            forge
                .fetch_change_request_conditional(&mr, Some(&corrupt))
                .await
                .unwrap(),
        );
        assert!(!malformed_was_sent.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn combined_issue_view_reads_one_metadata_document_and_rejects_foreign_keys() {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let (forge, _server) = mock(move |path, _| {
            if path.ends_with("/issues/42") {
                count.fetch_add(1, Ordering::SeqCst);
                Reply::json(r#"{"iid":42,"title":"issue","description":"same body"}"#)
            } else if path.ends_with("/discussions?per_page=100&page=1") {
                Reply::json("[]").with_headers("X-Next-Page: 99999\r\n")
            } else {
                Reply::status(404)
            }
        })
        .await;
        let key = key(ItemKind::Issue, 42);
        let view = forge
            .issues()
            .unwrap()
            .fetch_issue_view(&key)
            .await
            .unwrap();
        assert_eq!(view.issue.body, view.discussion.unwrap().body);
        assert!(!view.body_rights_authoritative);
        let wrong = SubjectKey::new(
            RepoKey::new("github.com", "Team/Proj").unwrap(),
            ItemKind::Issue,
            42,
        );
        assert!(matches!(
            forge.issues().unwrap().fetch_issue(&wrong).await,
            Err(ForgeError::InvalidRequest(_))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn oversized_pagination_is_reported_and_empty_pages_end_the_chain() {
        let (forge, _server) = mock(|path, _| {
            if path.contains("/pipelines?") {
                Reply::json(r#"[{"id":1,"sha":"abcdef","status":"success"}]"#)
            } else if path.contains("/jobs?") {
                Reply::json(r#"[{"name":"test","status":"success"}]"#)
                    .with_headers("X-Next-Page:  101  \r\n")
            } else {
                Reply::json("[]")
            }
        })
        .await;
        let key = key(ItemKind::PullRequest, 42);
        assert!(
            matches!(forge.ci().unwrap().fetch_checks(&key,"ABCDEF").await,Err(ForgeError::Decode(message)) if message.contains("100-page"))
        );
    }
}
