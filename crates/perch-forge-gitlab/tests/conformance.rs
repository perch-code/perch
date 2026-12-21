//! Conformance and self-hosted integration tests for `GitLabForge`,
//! covering nested subgroups, corporate Access proxy headers, inline diff
//! notes, review submissions, thread resolution, pipelines, and To-Dos.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use perch_core::{
    DiffRefs, ForgeAccessConfig, ForgeAuthConfig, ForgeConfig, ForgeConnectionConfig, ForgeId,
    ForgeKind, ForgeRouteConfig, GitProtocol, ItemKind, RemoteId, RepoKey, Side, SubjectKey,
};
use perch_forge::{
    ChangeStateForge, DiffAnchor, Forge, InlineCommentDraft, ReviewSubmission, ReviewVerdict,
    ThreadResolutionForge,
};
use perch_forge_conformance::{
    assert_capability_consistency, assert_core_read_contract, assert_notification_ignore_contract,
    assert_url_and_identity_contract, assert_wrong_kinds_are_invalid_requests,
};
use perch_forge_gitlab::GitLabForge;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn read_request(socket: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let count = socket.read(&mut chunk).await.unwrap();
        if count == 0 {
            break;
        }
        request.extend_from_slice(&chunk[..count]);
        if let Some(end) = request.windows(4).position(|v| v == b"\r\n\r\n") {
            let headers = std::str::from_utf8(&request[..end]).unwrap();
            let body_len = headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                .map(|(_, len)| len.trim().parse::<usize>().unwrap())
                .unwrap_or_default();
            if request.len() >= end + 4 + body_len {
                break;
            }
        }
    }
    String::from_utf8(request).unwrap()
}

async fn start_mock_gitlab(
    fail_second_comment: bool,
) -> (
    String,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let approvals = Arc::new(AtomicUsize::new(0));
    let comment_posts = Arc::new(AtomicUsize::new(0));
    let published_discussions: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let pending_drafts: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let approvals_c = Arc::clone(&approvals);
    let posts_c = Arc::clone(&comment_posts);
    let published_c = Arc::clone(&published_discussions);
    let drafts_c = Arc::clone(&pending_drafts);

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let approvals_c = Arc::clone(&approvals_c);
            let posts_c = Arc::clone(&posts_c);
            let published_c = Arc::clone(&published_c);
            let drafts_c = Arc::clone(&drafts_c);
            tokio::spawn(async move {
                let req = read_request(&mut socket).await;
                if req.is_empty() {
                    return;
                }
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
                let req_body = req.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");

                let owned_body: String;
                let (status, body): (&str, &str) = if path == "/api/v4/user" {
                    (
                        "200 OK",
                        r#"{"id":1,"username":"tyson","name":"Tyson","avatar_url":""}"#,
                    )
                } else if path == "/api/graphql" && req.contains("PerchMergeStats") {
                    (
                        "200 OK",
                        r#"{"data":{"currentUser":{"username":"tyson"},"project":{"mergeRequest":{"diffHeadSha":"1111111111111111111111111111111111111111","diffStatsSummary":{"additions":17,"deletions":3,"fileCount":2}}}}}"#,
                    )
                } else if method == "POST"
                    && path == "/api/graphql"
                    && req.contains("PerchMergeSource")
                {
                    let variables = serde_json::from_str::<serde_json::Value>(req_body).unwrap();
                    assert_eq!(
                        variables["variables"],
                        serde_json::json!({"path":"org/storage/r2/worker","iid":"42"})
                    );
                    (
                        "200 OK",
                        r#"{"data":{"project":{"mergeRequest":{"sourceProject":{"id":"gid://gitlab/Project/111","fullPath":"Team/Fork/Worker"}}}}}"#,
                    )
                } else if method == "GET"
                    && path
                        .trim_end_matches("?with_labels_details=true")
                        .ends_with("/merge_requests/42")
                {
                    (
                        "200 OK",
                        r#"{
                            "iid": 42,
                            "title": "Add nested subgroup support",
                            "description": "Supports self-hosted GitLab.",
                            "state": "opened",
                            "draft": false,
                            "web_url": "https://gitlab.internal.example/org/storage/r2/worker/-/merge_requests/42",
                            "sha": "1111111111111111111111111111111111111111",
                            "source_branch": "feat/gitlab",
                            "source_project_id": 111,
                            "target_project_id": 222,
                            "target_branch": "main",
                            "diff_refs": {"base_sha":"2222222222222222222222222222222222222222","start_sha":"3333333333333333333333333333333333333333","head_sha":"1111111111111111111111111111111111111111"},
                            "author": {"id":1,"username":"tyson","avatar_url":""},
                            "detailed_merge_status": "mergeable",
                            "has_conflicts": false,
                            "references": {"full":"org/storage/r2/worker!42"}
                        }"#,
                    )
                } else if method == "GET" && path.contains("/merge_requests/42/discussions") {
                    let mut all = vec![serde_json::json!({
                        "id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        "notes": [{
                            "id": 501,
                            "body": "Check error handling here",
                            "author": {"id":2,"username":"reviewer","avatar_url":""},
                            "system": false,
                            "resolvable": true,
                            "resolved": false,
                            "position": {
                                "head_sha": "1111111111111111111111111111111111111111",
                                "old_path": "src/lib.rs",
                                "new_path": "src/lib.rs",
                                "new_line": 12
                            }
                        }]
                    })];
                    all.extend(published_c.lock().unwrap().iter().cloned());
                    owned_body = serde_json::Value::Array(all).to_string();
                    ("200 OK", owned_body.as_str())
                } else if method == "GET" && path.ends_with("/merge_requests/42/draft_notes") {
                    owned_body =
                        serde_json::Value::Array(drafts_c.lock().unwrap().clone()).to_string();
                    ("200 OK", owned_body.as_str())
                } else if method == "POST" && path.ends_with("/merge_requests/42/draft_notes") {
                    assert!(req.contains("position") && req.contains("src/old.rs"));
                    posts_c.fetch_add(1, Ordering::SeqCst);
                    let parsed: serde_json::Value = serde_json::from_str(req_body).unwrap();
                    let mut drafts = drafts_c.lock().unwrap();
                    let draft_id = 700 + drafts.len() as u64 + 1;
                    let draft = serde_json::json!({
                        "id": draft_id,
                        "author_id": 1,
                        "note": parsed["note"],
                        "position": parsed["position"],
                    });
                    drafts.push(draft.clone());
                    owned_body = draft.to_string();
                    ("201 Created", owned_body.as_str())
                } else if method == "POST"
                    && path.ends_with("/merge_requests/42/draft_notes/bulk_publish")
                {
                    let drafts: Vec<_> = drafts_c.lock().unwrap().drain(..).collect();
                    let mut published = published_c.lock().unwrap();
                    for draft in drafts {
                        let note_id = 601 + published.len() as u64;
                        published.push(serde_json::json!({
                            "id": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                            "individual_note": false,
                            "notes": [{
                                "id": note_id,
                                "body": draft["note"],
                                "author": {"id": 1, "username": "tyson", "avatar_url": ""},
                                "system": false,
                                "resolvable": true,
                                "resolved": false,
                                "position": draft["position"],
                            }]
                        }));
                    }
                    ("204 No Content", "")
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
                } else if path == "/api/graphql" {
                    ("404 Not Found", "{}")
                } else if method == "GET" && path.ends_with("/versions?per_page=100&page=1") {
                    (
                        "200 OK",
                        r#"[{"id":7,"base_commit_sha":"2222222222222222222222222222222222222222","start_commit_sha":"3333333333333333333333333333333333333333","head_commit_sha":"1111111111111111111111111111111111111111"}]"#,
                    )
                } else if method == "GET" && path.ends_with("/versions/7") {
                    (
                        "200 OK",
                        r#"{"diffs":[{"old_path":"src/old.rs","new_path":"src/lib.rs","diff":null}]}"#,
                    )
                } else if method == "POST" && path.ends_with("/merge_requests/42/discussions") {
                    assert!(req.contains("position") && req.contains("src/old.rs"));
                    posts_c.fetch_add(1, Ordering::SeqCst);
                    (
                        "201 Created",
                        r#"{"id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","notes":[{"id":601,"body":"Nit","position":{"new_line":12,"new_path":"src/lib.rs"}}]}"#,
                    )
                } else if method == "POST" && path.ends_with("/merge_requests/42/notes") {
                    posts_c.fetch_add(1, Ordering::SeqCst);
                    if fail_second_comment {
                        ("403 Forbidden", "{}")
                    } else {
                        (
                            "201 Created",
                            r#"{"id":602,"body":"LGTM","system":false,"resolvable":false}"#,
                        )
                    }
                } else if method == "POST" && path.ends_with("/merge_requests/42/approve") {
                    approvals_c.fetch_add(1, Ordering::SeqCst);
                    ("201 Created", r#"{"approved":true}"#)
                } else if method == "PUT"
                    && path.ends_with("/discussions/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
                {
                    (
                        "200 OK",
                        r#"{"id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","notes":[{"id":501,"resolvable":true,"resolved":true}]}"#,
                    )
                } else if method == "GET" && path.contains("/merge_requests/42/pipelines") {
                    (
                        "200 OK",
                        r#"[{"id":9001,"sha":"1111111111111111111111111111111111111111","status":"success","web_url":"https://gitlab.internal.example/org/storage/r2/worker/-/pipelines/9001"}]"#,
                    )
                } else if method == "GET" && path.contains("/pipelines/9001/jobs") {
                    (
                        "200 OK",
                        r#"[{"name":"cargo-test","stage":"test","status":"success","web_url":"https://gitlab.internal.example/job/1"}]"#,
                    )
                } else if method == "GET"
                    && (path.contains("/pipelines/9001/bridges")
                        || path.contains("/statuses?")
                        || path.contains("/merge_requests/42/reviewers"))
                {
                    ("200 OK", "[]")
                } else if method == "GET" && path.starts_with("/api/v4/todos") {
                    (
                        "200 OK",
                        r#"[{"id":88,"action_name":"review_requested","target_type":"MergeRequest","target_url":"https://gitlab.internal.example/org/storage/r2/worker/-/merge_requests/42","body":"Review requested","state":"pending","project":{"id":12,"path_with_namespace":"org/storage/r2/worker"},"target":{"iid":42,"title":"Add nested subgroup support"}}]"#,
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
        comment_posts,
        task,
    )
}

fn gitlab_config(api_url: String) -> ForgeConfig {
    ForgeConfig {
        id: ForgeId::new("work-gitlab").expect("valid forge ID"),
        connection: ForgeConnectionConfig {
            kind: ForgeKind::GitLab,
            host: "gitlab.internal.example".into(),
            plain_http: None,
            api_url: Some(api_url),
            graphql_url: None,
            connect_timeout_secs: None,
            request_timeout_secs: None,
            git_protocol: GitProtocol::Ssh,
            ssh_port: None,
            ssh_user: None,
            web_base_path: None,
            auth: ForgeAuthConfig {
                basic_username: None,
                token: Some("glpat-test".into()),
                ..Default::default()
            },
            access: Some(ForgeAccessConfig {
                header_name: Some("cf-access-token".into()),
                header_command: vec!["sh".into(), "-c".into(), "printf 'access-jwt-ok'".into()],
                headers_json_command: vec![],
                ttl_secs: 300,
                remediation: None,
            }),
            tls: None,
            ambient_discovery: false,
            login_shell_fallback: false,
        },
        routing: ForgeRouteConfig::default(),
    }
}

#[tokio::test]
async fn gitlab_forge_passes_conformance_and_full_mr_review_workflow() {
    let (api_url, approvals, comment_posts, server) = start_mock_gitlab(false).await;
    let forge = GitLabForge::from_config(&gitlab_config(api_url)).unwrap();

    let repo = RepoKey::new("gitlab.internal.example", "org/storage/r2/worker").unwrap();
    assert_url_and_identity_contract(&forge, &repo, 42);
    assert_capability_consistency(&forge, &repo).await;
    assert_wrong_kinds_are_invalid_requests(&forge, &repo).await;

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

    let submitted = forge
        .submit_review(
            &subject,
            ReviewSubmission {
                verdict: ReviewVerdict::Approve,
                body: Some("LGTM".into()),
                commit_sha: "1111111111111111111111111111111111111111".into(),
                comments: vec![InlineCommentDraft {
                    anchor: DiffAnchor {
                        path: "src/lib.rs".into(),
                        old_path: None,
                        side: Side::Right,
                        start_line: Some(10),
                        line: Some(12),
                        opposite_line: Some(12),
                        start_side: None,
                        start_opposite_line: Some(10),
                        commit_sha: "1111111111111111111111111111111111111111".into(),
                        diff_refs: Some(DiffRefs {
                            base_sha: "2222222222222222222222222222222222222222".into(),
                            start_sha: "3333333333333333333333333333333333333333".into(),
                            head_sha: "1111111111111111111111111111111111111111".into(),
                        }),
                    },
                    body: "Nit".into(),
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(comment_posts.load(Ordering::SeqCst), 2);
    assert_eq!(submitted.comments.len(), 1);
    let summary = submitted.summary.as_ref().unwrap();
    assert!(summary.target.thread.is_none());
    assert!(
        matches!(&summary.data,Some(perch_forge::PostedCommentData::Conversation(row)) if row.viewer_can_update && row.viewer_can_delete)
    );
    assert!(
        matches!(&submitted.comments[0].as_ref().unwrap().data,Some(perch_forge::PostedCommentData::Inline(row)) if row.viewer_can_update && row.viewer_can_delete)
    );
    assert!(submitted.warning.is_none());
    assert_eq!(approvals.load(Ordering::SeqCst), 1);

    // Resolve discussion thread.
    assert!(forge
        .set_discussion_resolved(
            &perch_core::ThreadRef {
                subject: subject.clone(),
                id: RemoteId::new("gl:note:501"),
                handle: perch_core::RemoteHandle::new(
                    "gl:disc:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                ),
            },
            true
        )
        .await
        .unwrap());

    // Fetch CI pipeline jobs.
    let checks = forge
        .ci()
        .unwrap()
        .fetch_checks(&subject, "1111111111111111111111111111111111111111")
        .await
        .unwrap();
    assert_eq!(checks.state, perch_core::CheckState::Passing);
    assert_eq!(
        checks.url.as_deref(),
        Some("https://gitlab.internal.example/org/storage/r2/worker/-/pipelines/9001")
    );
    assert_eq!(checks.runs.len(), 1);
    assert_eq!(checks.runs[0].name, "cargo-test");
    assert!(!forge.is_app_avatar_url("https://avatars.githubusercontent.com/in/15368?v=4"));

    // Poll To-Dos, verify ignore() contract, and mark done.
    let notifs = forge.notifications().unwrap();
    let poll = notifs.poll_notifications(None).await.unwrap();
    let perch_forge::Conditional::Changed { value, .. } = poll.threads else {
        panic!("expected changed notifications");
    };
    assert_eq!(value.len(), 1);
    assert_eq!(value[0].id, "gl:todo:12:mr:42");
    assert_notification_ignore_contract(&forge, &RemoteId::new("gl:todo:12:mr:42")).await;
    assert!(matches!(
        notifs.mark_done(&RemoteId::new("gl:todo:bad/id")).await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
    ));
    notifs
        .mark_done(&RemoteId::new("gl:todo:12:mr:42"))
        .await
        .unwrap();

    server.abort();
}

#[tokio::test]
async fn gitlab_review_retains_published_inline_after_the_summary_is_rejected() {
    let (api_url, approvals, comment_posts, server) = start_mock_gitlab(true).await;
    let forge = GitLabForge::from_config(&gitlab_config(api_url)).unwrap();
    let repo = RepoKey::new("gitlab.internal.example", "org/storage/r2/worker").unwrap();
    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 42);

    let submitted = forge
        .submit_review(
            &subject,
            ReviewSubmission {
                verdict: ReviewVerdict::Comment,
                body: Some("summary".into()),
                commit_sha: "1111111111111111111111111111111111111111".into(),
                comments: vec![InlineCommentDraft {
                    anchor: DiffAnchor {
                        path: "src/lib.rs".into(),
                        old_path: None,
                        side: Side::Right,
                        start_line: None,
                        line: Some(12),
                        opposite_line: Some(12),
                        start_side: None,
                        start_opposite_line: None,
                        commit_sha: "1111111111111111111111111111111111111111".into(),
                        diff_refs: None,
                    },
                    body: "Nit".into(),
                }],
            },
        )
        .await
        .unwrap();

    assert_eq!(comment_posts.load(Ordering::SeqCst), 2);
    assert_eq!(submitted.comments.len(), 1);
    assert_eq!(
        submitted.comments[0].as_ref().unwrap().target.id,
        RemoteId::new("gl:note:601")
    );
    assert!(submitted.warning.is_some());
    assert_eq!(approvals.load(Ordering::SeqCst), 0);
    server.abort();
}

#[path = "conformance/write_contract.rs"]
mod write_contract;

mod reads {
    use super::*;
    use perch_core::{CheckRunState, CheckState, ReviewDecision};
    use perch_forge::{AssigneeForge, Conditional, ForgeError, MergeForge, ReviewerForge};

    #[test]
    fn adapter_scopes_media_credentials_to_its_api_and_web_mounts() {
        let mut config = gitlab_config("https://gitlab.internal.example/tools/git/api/v4".into());
        config.connection.web_base_path = Some("/tools/git".into());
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
            config.connection.web_base_path = Some(mount.into());
            assert!(GitLabForge::from_config(&config).is_err());
        }
    }

    struct Reply {
        status: u16,
        headers: String,
        body: String,
    }

    impl Reply {
        fn json(body: impl Into<String>) -> Self {
            Self {
                status: 200,
                headers: String::new(),
                body: body.into(),
            }
        }

        fn with_headers(mut self, headers: impl Into<String>) -> Self {
            self.headers = headers.into();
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
                    let request = read_request(&mut socket).await;
                    if request.is_empty() {
                        return;
                    }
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
        config.connection.access = None;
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
    async fn history_removes_a_missing_issue_only_while_the_project_is_readable() {
        for readable in [true, false] {
            let (forge, _server) = mock(move |path, _| {
                if readable && path.to_ascii_lowercase().ends_with("/team%2fsub%2fproj") {
                    return Reply::json(r#"{"path_with_namespace":"Team/Sub/Proj"}"#);
                }
                Reply::status(404)
            })
            .await;
            let subject = key(ItemKind::Issue, 7);
            let entry = perch_core::history::HistorySubject {
                kind: subject.kind,
                number: 7,
            };
            let found = forge
                .history()
                .unwrap()
                .fetch_history_subject(&subject.repo, &subject.repo, entry)
                .await;
            if readable {
                assert!(found.unwrap().is_none());
            } else {
                assert!(
                    matches!(found, Err(perch_forge::ForgeError::Forbidden(_))),
                    "{found:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn hash_reference_search_stays_in_the_gitlab_issue_namespace() {
        let (forge, _server) = mock(|path, _| {
            assert!(
                path.contains("/issues?"),
                "unexpected reference lookup: {path}"
            );
            Reply::json("[]")
        })
        .await;
        assert!(forge
            .issue_references(&key(ItemKind::Issue, 7).repo, "title", 10)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn bang_reference_search_stays_in_the_gitlab_merge_request_namespace() {
        let (forge, _server) = mock(|path, _| {
            assert!(
                path.contains("/merge_requests?"),
                "unexpected MR lookup: {path}"
            );
            Reply::json("[]")
        })
        .await;
        let repo = key(ItemKind::PullRequest, 7).repo;
        assert!(forge
            .browse_references(&repo, ItemKind::PullRequest, "title", 10)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn assignment_changes_only_the_requested_subject_and_user() {
        for (kind, operation, add) in [
            (ItemKind::Issue, "issuesetassignees", true),
            (ItemKind::PullRequest, "mergerequestsetassignees", false),
        ] {
            let (forge, _server) = mock(move |path, request| {
                assert_eq!(path, "/api/graphql");
                let body: serde_json::Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                assert!(body["query"].as_str().unwrap().contains(&format!("result: {operation}(")));
                let input = &body["variables"]["input"];
                assert_eq!(input["iid"], "7");
                assert_eq!(input["operationmode"], if add { "append" } else { "remove" });
                assert_eq!(input["assigneeusernames"], serde_json::json!(["dev"]));
                let users = if add { vec!["dev","maintainer"] } else { vec!["maintainer"] };
                Reply::json(serde_json::json!({"data":{"result":{"errors":[],"subject":{
                    "iid":"7","updatedAt":"2026-09-17T18:00:00Z","assignees":{"nodes":
                        users.into_iter().map(|u| serde_json::json!({"username":u})).collect::<Vec<_>>()
                    }
                }}}}).to_string())
            }).await;
            let result = forge
                .change_assignee(&key(kind, 7), "dev", add)
                .await
                .unwrap();
            assert!(result.assignees.iter().any(|s| s == "maintainer"));
            assert_eq!(result.assignees.iter().any(|s| s == "dev"), add);
        }
    }

    #[tokio::test]
    async fn browse_mentions_use_a_project_scoped_snapshot_and_bound_completed_todos() {
        use perch_forge::{BrowseQuery, Involvement};
        let requests = Arc::new(AtomicUsize::new(0));
        let sent = requests.clone();
        let (forge,_server)=mock(move |path,_| {
            if path.ends_with("/projects/Team%2FSub%2FProj") {return Reply::json(r#"{"id":19}"#);}
            if path.contains("/todos?") {
                assert!(path.contains("project_id=19"),"{path}");
                sent.fetch_add(1,Ordering::SeqCst);
                if path.contains("state=done&action=mentioned&") {
                    let id=path.rsplit_once("page=").unwrap().1.parse::<u64>().unwrap();
                    assert!(id<=5,"historical scans must stop at the stated window");
                    return Reply::json(serde_json::json!([{"id":id,"action_name":"mentioned","target_type":"Issue","project":{"id":19,"path_with_namespace":"Team/Sub/Proj"},"target":{"iid":id}}]).to_string())
                        .with_headers(match id {1=>"X-Next-Page: 2\r\n",2=>"X-Next-Page: 3\r\n",3=>"X-Next-Page: 4\r\n",4=>"X-Next-Page: 5\r\n",_=>"X-Next-Page: 6\r\n"});
                }
                return Reply::json("[]");
            }
            if path.contains("/issues?") {
                assert!(path.contains("iids%5B%5D=5"));
                let n=path.rsplit_once("page=").unwrap().1;
                return Reply::json(format!(r#"[{{"iid":{n},"state":"opened"}}]"#))
                    .with_headers(if n=="1" {"X-Next-Page: 2\r\n"}else{""});
            }
            Reply::status(404)
        }).await;
        let q = BrowseQuery {
            repos: vec![key(ItemKind::Issue, 1).repo],
            involvement: Involvement::MentioningMe,
            limit: Some(1),
            ..Default::default()
        };
        let first = forge.browse(&q, None).await.unwrap();
        let after_first = requests.load(Ordering::SeqCst);
        assert_eq!(after_first, 8);
        let last = forge
            .browse(&q, first.next_cursor.as_deref())
            .await
            .unwrap();
        assert_eq!(last.hits[0].number, 2);
        assert!(last.next_cursor.is_none());
        assert_eq!(
            requests.load(Ordering::SeqCst),
            after_first,
            "continuations must not rescan To-Dos"
        );
    }

    #[tokio::test]
    async fn pull_metadata_uses_the_reviewed_head_and_native_labels_and_milestone() {
        let (forge, _server) = mock(|path, _| {
            if path.ends_with("/merge_requests/1?with_labels_details=true") {
                Reply::json(r##"{"iid":1,"sha":"abc","changes_count":"1000+","milestone":{"title":"1.0"},"reviewers":[{"username":"reader"}],"labels":[{"name":"docs","color":"#1abcde"}]}"##)
            } else if path.contains("/reviewers?") {
                Reply::json(r#"[{"state":"unreviewed"}]"#)
            } else if path == "/api/graphql" {
                Reply::json(r#"{"data":{"project":{"mergeRequest":{"diffHeadSha":"abc","diffStatsSummary":{"additions":17,"deletions":3,"fileCount":1041}}}}}"#)
            } else { Reply::status(404) }
        }).await;
        let pr = forge
            .fetch_change_request(&key(ItemKind::PullRequest, 1))
            .await
            .unwrap();
        assert_eq!(
            (pr.additions, pr.deletions, pr.changed_files),
            (17, 3, 1041)
        );
        assert!(pr.review_requested);
        assert_eq!(pr.milestone.as_deref(), Some("1.0"));
        assert_eq!(pr.labels[0].color, "1abcde");
    }

    #[tokio::test]
    async fn blob_previews_read_a_bounded_authenticated_prefix_of_large_files() {
        use perch_forge::preview::{Preview, Target};
        let (forge, _server) = mock(|path, request| {
            assert!(
                request.contains("private-token: glpat-test")
                    || request.contains("authorization: bearer glpat-test")
            );
            assert!(path.contains("/repository/files/"), "{path}");
            if path.ends_with("/empty/raw?ref=main") {
                return Reply::status(416).with_headers("Content-Range: bytes */0\r\n");
            }
            if path.contains("oversized") {
                assert!(request.contains("range: bytes=0-262144"));
                return Reply::json("a complete line\n".repeat(32 * 1024));
            }
            if path.contains("login") {
                return Reply::json("<html>Sign in</html>")
                    .with_headers("Content-Type: text/html\r\n");
            }
            assert!(
                path.to_ascii_lowercase()
                    .ends_with("/repository/files/docs%2freadme%2emd/raw?ref=main"),
                "{path}"
            );
            Reply::json("hello\n")
        })
        .await;
        let blob = |path: &str| Target::Blob {
            repo: key(ItemKind::PullRequest, 1).repo,
            rev: "main".into(),
            path: path.into(),
            line: None,
            end_line: None,
        };
        assert!(
            matches!(forge.link_preview(&blob("docs/readme.md")).await.unwrap(),Some(Preview::Blob {lines,binary:false,..}) if lines == ["hello"])
        );
        assert!(matches!(forge.link_preview(&blob("empty")).await.unwrap(),
            Some(Preview::Blob { lines, binary: false, truncated: false, .. }) if lines.is_empty()));
        for path in ["../secret", "docs/%252e%252e/private", "docs\\private"] {
            assert!(matches!(
                forge.link_preview(&blob(path)).await,
                Err(ForgeError::InvalidRequest(_))
            ));
        }
        assert!(
            matches!(forge.link_preview(&blob("oversized")).await.unwrap(),
            Some(Preview::Blob { truncated: true, total_lines, lines, binary: false, .. })
                if total_lines < 32 * 1024 && lines.first().is_some_and(|line|line == "a complete line"))
        );
        assert!(matches!(
            forge.link_preview(&blob("login")).await,
            Err(ForgeError::AccessExpired { .. })
        ));
    }

    #[tokio::test]
    async fn participants_limit_each_subject_and_skip_inaccessible_issues() {
        let (forge, _server) = mock(|path, _| {
            assert!(path.ends_with("/participants?per_page=3&page=1"));
            if path.contains("/issues/1/") { return Reply::status(403); }
            assert!(path.contains("/merge_requests/1/"));
            Reply::json(r#"[{"username":"first"},{"username":"second"},{"username":"third"},{"username":"fourth"}]"#)
        }).await;
        let repo = key(ItemKind::PullRequest, 1).repo;
        let subjects = [
            (repo.clone(), ItemKind::Issue, 1),
            (repo, ItemKind::PullRequest, 1),
        ];
        let users = forge
            .participants()
            .unwrap()
            .fetch_participants(&subjects)
            .await
            .unwrap();
        assert_eq!(users[0].0, subjects[0]);
        assert!(users[0].1.is_empty());
        assert_eq!(users[1].0, subjects[1]);
        assert_eq!(
            users[1]
                .1
                .iter()
                .map(|u| u.login.as_str())
                .collect::<Vec<_>>(),
            ["first", "second", "third"]
        );
    }

    #[tokio::test]
    async fn older_diff_schemas_keep_rest_metadata_and_issue_keys_never_request_mrs() {
        for field in ["fileCount", "diffHeadSha"] {
            let (forge, _server)=mock(move |path,_| {
                if path == "/api/graphql" {
                    return Reply::json(serde_json::json!({"errors":[{"message":"field unavailable","extensions":{"code":"undefinedField","fieldName":field}}]}).to_string());
                }
                assert!(path.ends_with("/merge_requests/3?with_labels_details=true"), "{path}");
                Reply::json(r#"{"iid":3,"sha":"abc","changes_count":"42"}"#)
            }).await;
            assert_eq!(
                forge
                    .fetch_change_request(&key(ItemKind::PullRequest, 3))
                    .await
                    .unwrap()
                    .changed_files,
                42
            );
            let issue = key(ItemKind::Issue, 1);
            assert!(matches!(
                forge.fetch_change_request(&issue).await,
                Err(ForgeError::InvalidRequest(_))
            ));
            assert!(matches!(
                forge.fetch_change_overview(&issue).await,
                Err(ForgeError::InvalidRequest(_))
            ));
            assert!(matches!(
                forge
                    .fetch_change_request_conditional(&issue, Some("cached"))
                    .await,
                Err(ForgeError::InvalidRequest(_))
            ));
        }
    }

    #[tokio::test]
    async fn preview_treats_missing_subjects_as_absent_and_browse_includes_both_finished_states() {
        use perch_forge::{preview::Target, BrowseQuery, FilterState};
        let (forge, _server) = mock(|path, _| {
            if path.contains("/issues?") {
                assert!(path.contains("state=closed"));
                Reply::json(r#"[{"iid":1,"state":"closed"}]"#)
            } else if path.contains("/merge_requests?") && path.contains("state=merged") {
                Reply::json(r#"[{"iid":2,"state":"merged"}]"#)
            } else if path.contains("/merge_requests?") && path.contains("state=closed") {
                Reply::json(r#"[{"iid":3,"state":"closed"}]"#)
            } else {
                Reply::status(404)
            }
        })
        .await;
        let repo = key(ItemKind::Issue, 1).repo;
        let page = forge
            .browse(
                &BrowseQuery {
                    repos: vec![repo.clone()],
                    state: Some(FilterState::ClosedOrMerged),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(page.hits.len(), 3);
        assert!(page.hits.iter().any(|hit| hit.merged));
        for target in [
            Target::ChangeRequest {
                repo: repo.clone(),
                number: 99,
            },
            Target::Subject {
                repo: repo.clone(),
                number: 99,
            },
        ] {
            assert!(forge.link_preview(&target).await.unwrap().is_none());
        }
    }
    #[tokio::test]
    async fn browse_uses_each_native_next_page_and_never_broadens_a_reviewer_filter() {
        use perch_forge::{BrowseQuery, BrowseSort, Involvement};
        let (forge,_server)=mock(|path,_| {
            if path.ends_with("/user") {return Reply::status(403);}
            let issue=path.contains("/issues?");
            assert!(issue || path.contains("/merge_requests?"),"{path}");
            assert!(path.contains("sort=asc") && path.contains("order_by=created_at") && path.contains("per_page=1"),"{path}");
            let (iid,next)= match (issue,path.rsplit_once("page=").unwrap().1) {
                (true,"1") => (1,Some("X-Next-Page:  7\r\n")),
                (true,"7") => (4,None),
                (false,"1") => (2,Some("X-Next-Page: 3\r\n")),
                (false,"3") => (3,None),
                _ => return Reply::status(400)
            };
            let date=format!("2026-01-0{iid}T00:00:00Z");
            Reply::json(serde_json::json!([{"iid":iid,"state":"opened","created_at":date,"updated_at":"2026-01-01T00:00:00Z"}]).to_string())
                .with_headers(next.unwrap_or(""))
        }).await;
        let issue = ItemKind::Issue;
        let mr = ItemKind::PullRequest;
        let mut q = BrowseQuery {
            repos: vec![key(issue, 1).repo],
            sort: BrowseSort::CreatedAsc,
            limit: Some(1),
            ..Default::default()
        };
        perch_forge_conformance::assert_browse_pagination(
            &forge,
            &q,
            &[key(issue, 1), key(mr, 2), key(mr, 3), key(issue, 4)],
        )
        .await;
        let cursor = forge.browse(&q, None).await.unwrap().next_cursor.unwrap();
        q.text = Some("different".into());
        assert!(matches!(
            forge.browse(&q, Some(&cursor)).await,
            Err(ForgeError::InvalidRequest(_))
        ));
        q.involvement = Involvement::ReviewRequestedFromMe;
        assert!(matches!(
            forge.browse(&q, None).await,
            Err(ForgeError::Forbidden(_))
        ));
    }

    #[tokio::test]
    async fn todo_groups_span_pages_and_done_reconstructs_only_the_matching_target() {
        let done = Arc::new(std::sync::Mutex::new(Vec::<u64>::new()));
        let seen = done.clone();
        let (forge,_server)=mock(move |path,_| {
            if path.ends_with("/mark_as_done") {
                seen.lock().unwrap().push(path.split('/').rev().nth(1).unwrap().parse().unwrap());
                return Reply::json("{}");
            }
            assert!(path.contains("/todos?state=pending"));
            let row=|id,iid,reason,day| serde_json::json!({"id":id,"action_name":reason,"target_type":"MergeRequest","state":"pending",
                "updated_at":format!("2026-01-0{day}T00:00:00Z"),"project":{"id":42,"path_with_namespace":"Team/Sub/Proj"},
                "target":{"iid":iid,"title":"MR","state":"opened"},"target_url":format!("https://gitlab.internal.example/Team/Sub/Proj/-/merge_requests/{iid}#note_{id}")});
            if path.ends_with("page=1") { Reply::json(serde_json::json!([row(8,2,"mentioned",1),row(11,3,"assigned",1)]).to_string()).with_headers("X-Next-Page: 4\r\n") }
            else if path.ends_with("page=4") {Reply::json(serde_json::json!([row(9,2,"review_requested",2)]).to_string())}
            else {Reply::status(400)}
        }).await;
        let actions = forge.notifications().unwrap();
        // The action does not depend on an earlier poll or in-memory group membership.
        actions
            .mark_done(&RemoteId::new("gl:todo:42:mr:2"))
            .await
            .unwrap();
        assert_eq!(*done.lock().unwrap(), [8, 9]);
        done.lock().unwrap().clear();
        actions
            .mark_done(&RemoteId::new("gl:todo:8"))
            .await
            .unwrap();
        assert_eq!(
            *done.lock().unwrap(),
            [8, 9],
            "cached legacy IDs clear pending duplicates too"
        );
        let poll = actions.poll_notifications(None).await.unwrap();
        assert_eq!(
            poll.legacy_ids.get("gl:todo:8").map(String::as_str),
            Some("gl:todo:42:mr:2")
        );
        assert_eq!(
            poll.legacy_ids.get("gl:todo:9").map(String::as_str),
            Some("gl:todo:42:mr:2")
        );
        let (threads, tag) = changed(poll.threads);
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0].id, "gl:todo:42:mr:2");
        assert_eq!(threads[0].number_hint(), Some(2));
        assert_eq!(threads[0].reason, perch_core::Reason::ReviewRequested);
        assert!(matches!(
            actions
                .poll_notifications(Some(&tag))
                .await
                .unwrap()
                .threads,
            Conditional::Unchanged
        ));
        for invalid in [
            "gl:todo:01",
            "gl:todo:0:mr:2",
            "gl:todo:42:MR:2",
            "gl:todo:42:mr:02",
            "gl:todo:42:mr:2:x",
        ] {
            assert!(
                !perch_forge_gitlab::valid_notification_id(invalid),
                "{invalid}"
            );
        }
    }
    #[tokio::test]
    async fn conditional_reads_include_the_issue_body_and_all_discussion_pages() {
        let version = Arc::new(AtomicUsize::new(0));
        let epoch = version.clone();
        let (forge, _server) = mock(move |path, headers| {
            if path=="/api/graphql" {return Reply::status(404);}
            let resource = path.strip_prefix("/api/v4/projects/Team%2FSub%2FProj/").unwrap();
            match resource {
                "merge_requests/42?with_labels_details=true" if headers.contains("if-none-match: \"mr1\"") => Reply::status(304),
                "merge_requests/42?with_labels_details=true" => Reply::json(r#"{"iid":42,"title":"PR","description":"MR body","sha":"abc"}"#).with_headers("ETag: \"mr1\"\r\n"),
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
        assert_eq!(discussion.target_key(), Some("gl:issue:42"));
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
        // A persistent REST ETag must not indefinitely hide changes to
        // independently fetched statistics or reviewers.
        let mut expired: serde_json::Value = serde_json::from_str(&etag).unwrap();
        expired["value"] = "gl:mr-v3:0:\"mr1\"".into();
        let (refreshed, _) = changed(
            forge
                .fetch_change_request_conditional(&mr, Some(&expired.to_string()))
                .await
                .unwrap(),
        );
        assert_eq!(refreshed.title, "PR");
    }

    #[tokio::test]
    async fn overview_distinguishes_approval_states_and_reports_unavailable_credentials() {
        let (forge, _server) = mock(|path, request| {
            if path == "/api/graphql" {
                let payload:serde_json::Value=serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                if payload["variables"]["iid"]=="9" {return Reply::json(r#"{"errors":[{"extensions":{"code":"undefinedField","typeName":"MergeRequestPermissions","fieldName":"updateMergeRequest"}}]}"#);}
                return Reply::status(403);
            }
            if path.ends_with("/projects/Team%2FSub%2FProj") { return Reply::json("{}"); }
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
    async fn mergeability_rechecks_transient_heads_and_uses_target_branch_permission_only() {
        let (forge, _server) = mock(|path, _| {
            if path=="/api/graphql"{ return Reply::json(r#"{"data":{"project":{"mergeRequest":{"userPermissions":{"updateMergeRequest":true}}}}}"#);}
            if path.ends_with("/projects/Team%2FSub%2FProj") {
                return Reply::json(r#"{"permissions":{"group_access":{"access_level":30}},"merge_method":"ff","squash_option":"never"}"#);
            }
            if path.contains("/reviewers?") || path.contains("/pipelines?") || path.contains("/statuses?") {
                return Reply::json("[]");
            }
            if path.ends_with("/approvals") {
                return Reply::json(r#"{"approved":true}"#);
            }
            let tail = path.rsplit('/').next().unwrap();
            let (iid, query) = tail.split_once('?').unwrap_or((tail, ""));
            let recheck = query == "with_merge_status_recheck=true";
            let state = if recheck || iid == "2" {
                "mergeable"
            } else {
                "checking"
            };
            let sha = if recheck && iid == "3" {
                "moved"
            } else {
                "current"
            };
            let payload = serde_json::json!({
                "iid": iid.parse::<u64>().unwrap(), "state": "opened", "sha": sha,
                "detailed_merge_status": state, "user": {"can_merge": iid == "1"}
            });
            Reply::json(payload.to_string())
        })
        .await;
        let allowed = forge
            .fetch_change_overview(&key(ItemKind::PullRequest, 1))
            .await
            .unwrap();
        assert!(allowed.may_merge());
        assert_eq!(allowed.viewer_can_update_change, Some(true));
        assert_eq!(allowed.mergeable, perch_core::MergeableState::Mergeable);
        assert!(allowed.viewer_can_push_head());
        assert!(!allowed.viewer_can_merge_as_admin);
        // The app only offers the methods the overview allows, and merge_mr
        // treats Rebase as a caller bug on that basis.
        assert_eq!(
            allowed.allowed_merge_methods,
            perch_core::MergeMethods {
                merge: true,
                squash: false,
                rebase: false,
            }
        );
        let denied = forge
            .fetch_change_overview(&key(ItemKind::PullRequest, 2))
            .await
            .unwrap();
        assert!(!denied.may_merge());
        assert!(matches!(
            forge
                .fetch_change_overview(&key(ItemKind::PullRequest, 3))
                .await,
            Err(ForgeError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn overview_marks_required_ci_as_blocked_and_reports_auto_merge_queue() {
        let (forge, _server) = mock(|path, _| {
            if path == "/api/graphql" {
                return Reply::json(
                    r#"{"data":{"project":{"mergeRequest":{"userPermissions":{"updateMergeRequest":true}}}}}"#,
                );
            }
            if path.ends_with("/projects/Team%2FSub%2FProj") {
                return Reply::json(
                    r#"{"permissions":{"project_access":{"access_level":30}},"merge_method":"merge"}"#,
                );
            }
            if path.contains("/reviewers?")
                || path.contains("/pipelines?")
                || path.contains("/statuses?")
            {
                return Reply::json("[]");
            }
            if path.ends_with("/approvals") {
                return Reply::json(r#"{"approved":true}"#);
            }
            let tail = path.rsplit('/').next().unwrap();
            let iid = tail.split_once('?').map_or(tail, |(id, _)| id);
            let payload = match iid {
                "1" => serde_json::json!({
                    "iid": 1, "state": "opened", "sha": "abc",
                    "merge_status": "can_be_merged",
                    "detailed_merge_status": "ci_still_running",
                    "auto_merge_enabled": true,
                    "user": {"can_merge": true}
                }),
                _ => serde_json::json!({
                    "iid": 2, "state": "opened", "sha": "abc",
                    "merge_status": "can_be_merged",
                    "detailed_merge_status": "ci_must_pass",
                    "merge_when_pipeline_succeeds": true,
                    "user": {"can_merge": true}
                }),
            };
            Reply::json(payload.to_string())
        })
        .await;

        let running = forge
            .fetch_change_overview(&key(ItemKind::PullRequest, 1))
            .await
            .unwrap();
        assert_eq!(running.merge_state, perch_core::MergeState::Blocked);
        assert_eq!(running.auto_merge_allowed, Some(true));
        assert!(running.auto_merge_enabled);

        let must_pass = forge
            .fetch_change_overview(&key(ItemKind::PullRequest, 2))
            .await
            .unwrap();
        assert_eq!(must_pass.merge_state, perch_core::MergeState::Blocked);
        assert_eq!(must_pass.auto_merge_allowed, Some(true));
        assert!(must_pass.auto_merge_enabled);
    }

    #[tokio::test]
    async fn merged_results_and_trains_select_the_verified_merge_head_on_older_servers() {
        for (kind, current) in [("merge", true), ("train", true), ("train", false)] {
            let (forge, _server) = mock(move |path, _| {
                if path.ends_with("/version") { return Reply::json(r#"{"version":"17.8.1-ee"}"#); }
                let resource = path.split_once("/projects/").unwrap().1;
                match resource {
                    "Team%2FSub%2FProj/merge_requests/42" => Reply::json(format!(r#"{{"sha":"source","head_pipeline":{{"id":9,"sha":"synthetic","project_id":18,"ref":"refs/merge-requests/42/{kind}","status":"success"}}}}"#)),
                    "Team%2FSub%2FProj/merge_requests/42/pipelines?per_page=100&page=1" => Reply::json(r#"[{"id":9,"sha":"synthetic"},{"id":5,"sha":"source","project_id":18,"status":"failed"}]"#),
                    "18/repository/commits/synthetic" if current => Reply::json(r#"{"parent_ids":["target","source"]}"#),
                    "18/repository/commits/synthetic" => Reply::json(r#"{"parent_ids":["other-target","old-head"]}"#),
                    "18/pipelines/5/jobs?per_page=100&page=1" => Reply::json(r#"[{"id":55,"name":"exact source","status":"failed"}]"#),
                    "18/pipelines/5/bridges?per_page=100&page=1" |
                    "18/repository/commits/source/statuses?pipeline_id=5&per_page=100&page=1" => Reply::json("[]"),
                    "18/pipelines/9/jobs?per_page=100&page=1" => Reply::json(r#"[{"id":44,"name":"current","status":"success"}]"#),
                    "18/pipelines/9/bridges?per_page=100&page=1" => Reply::json("[]"),
                    "18/repository/commits/synthetic/statuses?pipeline_id=9&per_page=100&page=1" => Reply::json(r#"[{"id":33,"name":"other pipeline","status":"failed"},{"id":45,"pipeline_id":9,"name":"external","status":"success"}]"#),
                    "18/pipelines?sha=synthetic&per_page=100&page=1" => Reply::json(r#"[{"id":9,"sha":"synthetic"},{"id":8,"sha":"synthetic"}]"#),
                    _ => Reply::status(404)
                }
            }).await;
            let checks = forge
                .ci()
                .unwrap()
                .fetch_checks(&key(ItemKind::PullRequest, 42), "source")
                .await
                .unwrap();
            if current {
                assert_eq!(checks.state, perch_core::CheckState::Passing);
                assert_eq!(
                    checks
                        .runs
                        .iter()
                        .map(|run| run.name.as_str())
                        .collect::<Vec<_>>(),
                    ["current", "external"]
                );
            } else {
                assert!(matches!(
                    checks.state,
                    perch_core::CheckState::Failing { .. }
                ));
                assert_eq!(checks.runs[0].name, "exact source");
            }
        }
    }

    #[tokio::test]
    async fn green_external_status_cannot_clear_a_manual_or_cancelled_pipeline() {
        for state in ["canceled", "manual"] {
            let (forge, _server) = mock(move |path, _| {
                if path.contains("/merge_requests/42/pipelines?") {
                    return Reply::json(
                        serde_json::json!([{"id": 9, "sha": "source", "status": state}])
                            .to_string(),
                    );
                }
                if path.contains("/statuses?") {
                    return Reply::json(
                        r#"[{"id":1,"pipeline_id":9,"name":"lint","status":"success"}]"#,
                    );
                }
                Reply::json("[]")
            })
            .await;
            let checks = forge
                .ci()
                .unwrap()
                .fetch_checks(&key(ItemKind::PullRequest, 42), "source")
                .await
                .unwrap();
            assert_ne!(checks.state, perch_core::CheckState::Passing);
            assert_eq!(checks.runs[0].name, "lint");
        }
    }

    #[tokio::test]
    async fn optional_graphql_failure_keeps_the_rest_merge_request_and_write_receipt() {
        let (forge, _server) = mock(|path, req| {
            if path == "/api/graphql" {
                return Reply::json(r#"{"errors":[{"message":"statistics unavailable"}]}"#);
            }
            if path.contains("/merge_requests/42") {
                return Reply::json(if req.starts_with("put ") {
                    r#"{"iid":42,"sha":"abc","source_project_id":22,"target_project_id":11,"title":"confirmed","state":"closed"}"#
                } else {
                    r#"{"iid":42,"sha":"abc","source_project_id":22,"target_project_id":11,"title":"confirmed","state":"opened"}"#
                });
            }
            Reply::status(404)
        })
        .await;
        let key = key(ItemKind::PullRequest, 42);
        let pr = forge.fetch_change_request(&key).await.unwrap();
        assert_eq!(pr.title, "confirmed");
        assert!(pr.head_repo.is_none());
        assert!(!forge
            .change_state()
            .unwrap()
            .set_change_state(&key, perch_forge::ChangeStateAction::Close)
            .await
            .unwrap()
            .unwrap()
            .is_open());
    }

    #[tokio::test]
    async fn checks_select_the_requested_head_and_page_jobs_and_downstream_bridges_in_its_project()
    {
        let version = Arc::new(AtomicUsize::new(0));
        let epoch = version.clone();
        let (forge,_server) = mock(move |path,_| {
            if path == "/api/v4/version" { return Reply::json(r#"{"version":"17.9.0-ee"}"#); }
            let resource = path.strip_prefix("/api/v4/projects/").unwrap();
            match resource {
                "Team%2FSub%2FProj/merge_requests/42/pipelines?per_page=100&page=1" => Reply::json(r#"[{"id":2,"sha":"newer","project_id":18,"status":"failed"}]"#).with_headers("X-Next-Page: 2\r\n"),
                "Team%2FSub%2FProj/merge_requests/42/pipelines?per_page=100&page=2" => Reply::json(r#"[{"id":1,"sha":"wanted","project_id":18,"status":"success"}]"#),
                "18/repository/commits/wanted/statuses?pipeline_id=1&per_page=100&page=1" => Reply::json(r#"[{"id":21,"pipeline_id":2,"name":"old failure","status":"failed"},{"id":5,"name":"lint","status":"failed"},{"id":6,"name":"external scanner","status":"failed"},{"id":8,"name":"external scanner","status":"success","target_url":"https://scanner.example/run"}]"#),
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
        assert_eq!(checks.runs.len(), 5);
        assert_eq!(checks.runs[4].kind, perch_core::CheckKind::StatusContext);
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
                config.connection.auth.token = None;
                config.connection.auth.token_command =
                    vec!["cat".into(), path.to_str().unwrap().into()];
            },
            move |url, headers| {
                if url == "/api/graphql" {
                    return Reply::status(404);
                }
                let before = headers.contains("private-token: glpat-before");
                if headers.contains("if-none-match: *") {
                    malformed.store(true, Ordering::SeqCst);
                }
                if url.ends_with("/merge_requests/42?with_labels_details=true") {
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
        corrupt["value"] = "gl:mr-v2-etag:*".into();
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
        let discussion = view.discussion.unwrap();
        assert_eq!(view.issue.body, discussion.body);
        // The description is named and acted on as the issue's discussion
        // names it, which edits and reactions on it are keyed by.
        assert_eq!(view.issue.target_key(), Some("gl:issue:42"));
        assert_eq!(view.issue.target_key(), discussion.target_key());
        assert_eq!(view.issue.handle, discussion.handle);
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
    #[tokio::test]
    async fn review_distinguishes_an_absent_mutation_from_auth_and_validation_errors() {
        let mode = Arc::new(AtomicUsize::new(0));
        let response = mode.clone();
        let (forge,_server)=mock(move |path,_|match path {
            "/api/graphql"=>match response.load(Ordering::SeqCst) {
                0=>Reply::json(r#"{"errors":[{"message":"unknown field","extensions":{"code":"undefinedField","fieldName":"mergeRequestRequestChanges"}},{"message":"input unused","extensions":{"code":"variableNotUsed"}}]}"#),
                1=>Reply::json(r#"{"data":{"mergeRequestRequestChanges":{"mergeRequest":null,"errors":["permission denied"]}}}"#),
                2=>Reply::status(403),
                _=>Reply::json(r#"{"data":{"mergeRequestRequestChanges":{"mergeRequest":{"iid":"42"},"errors":[]}}}"#)
            },
            _ if path.ends_with("/merge_requests/42")=>Reply::json(r#"{"iid":42,"sha":"1111111111111111111111111111111111111111"}"#),
            _=>panic!("unexpected route {path}"),
        }).await;
        let key = key(ItemKind::PullRequest, 42);
        for i in 0..4 {
            mode.store(i, Ordering::SeqCst);
            let result = forge
                .submit_review(
                    &key,
                    ReviewSubmission {
                        verdict: ReviewVerdict::RequestChanges,
                        body: (i == 0).then(|| {
                            "keep this summary private if the verdict is unsupported".into()
                        }),
                        commit_sha: String::new(),
                        comments: Vec::new(),
                    },
                )
                .await;
            match i {
                0 => assert!(matches!(result, Err(ForgeError::Unsupported(_)))),
                1 => assert!(matches!(result, Err(ForgeError::Graphql(_)))),
                2 => assert!(matches!(result, Err(ForgeError::Forbidden(_)))),
                _ => assert!(result.unwrap().warning.is_none()),
            }
        }
    }

    #[tokio::test]
    async fn reaction_requires_an_authenticated_viewer_and_matches_only_their_alias() {
        let state = Arc::new((
            AtomicUsize::new(0),
            AtomicUsize::new(0),
            AtomicUsize::new(0),
        ));
        let seen = state.clone();
        let (forge, _server) = mock(move |path, request| {
            if path == "/api/v4/user" {
                seen.1.fetch_add(1, Ordering::SeqCst);
                return if seen.0.load(Ordering::SeqCst) == 0 {
                    Reply::status(403)
                } else {
                    Reply::json(r#"{"id":7,"username":"alice"}"#)
                };
            }
            if path.ends_with("/award_emoji?per_page=100&page=1") {
                return Reply::json(
                    r#"[{"id":19,"name":"thumbsup","user":{"username":"someone_else"}}]"#,
                )
                .with_headers("X-Next-Page: 2\r\n");
            }
            if path.ends_with("/award_emoji?per_page=100&page=2") {
                return if seen.2.load(Ordering::SeqCst) == 0 {
                    Reply::json(r#"[{"id":22,"name":"+1","user":{"username":"alice"}}]"#)
                } else {
                    Reply::json("[]")
                };
            }
            assert!(request.starts_with("delete ") && path.ends_with("/award_emoji/22"));
            seen.2.fetch_add(1, Ordering::SeqCst);
            Reply::status(204)
        })
        .await;
        let key = key(ItemKind::Issue, 42);
        let target = perch_core::CommentRef {
            subject: key,
            kind: perch_core::CommentKind::Conversation,
            id: RemoteId::new("gl:note:11"),
            handle: perch_core::RemoteHandle::new("gl:note:11"),
            thread: None,
        };
        let reactions = forge.reactions().unwrap();
        assert!(matches!(
            reactions
                .set_reaction(&target, perch_core::ReactionKind::ThumbsUp, false)
                .await,
            Err(ForgeError::Forbidden(_))
        ));
        assert_eq!(state.2.load(Ordering::SeqCst), 0);
        state.0.store(1, Ordering::SeqCst);
        for _ in 0..2 {
            let value = reactions
                .set_reaction(&target, perch_core::ReactionKind::ThumbsUp, false)
                .await
                .unwrap();
            assert_eq!(value.groups[0].count, 1);
            assert!(!value.groups[0].viewer_reacted);
        }
        assert_eq!(state.2.load(Ordering::SeqCst), 1);
        assert_eq!(state.1.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn repository_metadata_is_reached_through_repositories() {
        let (forge, _server) = mock(|path, _| match path {
            "/api/v4/projects/Fork%2FProj" => Reply::json(
                r#"{"path_with_namespace":"Fork/Proj","forked_from_project":{"path_with_namespace":"Team/Sub/Proj"}}"#,
            ),
            "/api/v4/projects/Team%2FSub%2FProj" => {
                Reply::json(r#"{"path_with_namespace":"Team/Sub/Proj"}"#)
            }
            "/api/v4/projects/Team%2FSub%2FProj?statistics=true" => Reply::json(
                r#"{"path_with_namespace":"Team/Sub/Proj","statistics":{"repository_size":2049}}"#,
            ),
            other => panic!("unexpected request to {other}"),
        })
        .await;
        // The engine finds fork roots and sizes clones only through the
        // accessor, so a GitLab forge must hand it out.
        let meta = forge
            .repositories()
            .expect("GitLab reads repository metadata");
        let root = key(ItemKind::PullRequest, 1).repo;
        let fork = RepoKey::new("gitlab.internal.example", "Fork/Proj").unwrap();
        assert_eq!(meta.fork_root(&fork).await.unwrap(), root);
        assert_eq!(meta.fork_root(&root).await.unwrap(), root);
        assert!(matches!(
            meta.fork_root_within(&fork, &|repo| *repo == fork).await,
            Err(ForgeError::Forbidden(_))
        ));
        assert_eq!(meta.repository_size_kb(&root).await.unwrap(), 3);
        // Issue engagement is GitHub's alone.
        assert!(forge.issues().unwrap().engagement().is_none());
    }

    #[tokio::test]
    async fn unsafe_ids_foreign_discussions_and_description_deletion_make_no_requests() {
        use perch_core::{CommentKind, CommentRef, RemoteHandle, ThreadRef};
        let (forge, _server) = mock(|path, _| panic!("unexpected request to {path}")).await;
        let subject = key(ItemKind::Issue, 42);
        for raw in [
            "5",
            "gl:note:0",
            "gl:note:01",
            "gl:note:+4",
            "gl:mr:42",
            "gl:note:1/../5",
            "gl:note:1?override",
            "gl:disc:abc",
        ] {
            let target = CommentRef {
                subject: subject.clone(),
                kind: CommentKind::Conversation,
                id: RemoteId::new(raw),
                handle: RemoteHandle::new(raw),
                thread: None,
            };
            assert!(matches!(
                forge.delete_comment(&target).await,
                Err(ForgeError::InvalidRequest(_))
            ));
            assert!(matches!(
                forge.update_comment(&target, "edit").await,
                Err(ForgeError::InvalidRequest(_))
            ));
            assert!(matches!(
                forge
                    .reactions()
                    .unwrap()
                    .set_reaction(&target, perch_core::ReactionKind::Heart, false)
                    .await,
                Err(ForgeError::InvalidRequest(_))
            ));
        }
        // A well-formed description ref is refused as a description, not as
        // a malformed id: it is edited through its subject, never deleted.
        let target = CommentRef {
            subject: subject.clone(),
            kind: CommentKind::IssueBody,
            id: RemoteId::new("gl:issue:42"),
            handle: RemoteHandle::new("gl:issue:42"),
            thread: None,
        };
        assert!(matches!(
            forge.delete_comment(&target).await,
            Err(ForgeError::InvalidRequest(m)) if m.contains("description is not deleted")
        ));
        assert!(matches!(
            forge.update_comment(&target, "edit").await,
            Err(ForgeError::InvalidRequest(m)) if m.contains("description is edited through its subject")
        ));
        let mr_body = CommentRef {
            subject: key(ItemKind::PullRequest, 42),
            kind: CommentKind::PullRequestBody,
            id: RemoteId::new("gl:mr:42"),
            handle: RemoteHandle::new("gl:mr:42"),
            thread: None,
        };
        assert!(matches!(
            forge.delete_comment(&mr_body).await,
            Err(ForgeError::InvalidRequest(m)) if m.contains("description is not deleted")
        ));
        assert!(matches!(
            forge.update_comment(&mr_body, "edit").await,
            Err(ForgeError::InvalidRequest(m)) if m.contains("description is edited through its subject")
        ));
        // An issue's discussions are never resolvable, so resolving one is a
        // caller bug, refused before any request.
        let issue_thread = ThreadRef {
            subject: subject.clone(),
            id: RemoteId::new(format!("gl:disc:{}", "a".repeat(40))),
            handle: RemoteHandle::new(format!("gl:disc:{}", "a".repeat(40))),
        };
        assert!(matches!(
            forge.set_discussion_resolved(&issue_thread, true).await,
            Err(ForgeError::InvalidRequest(_))
        ));
        let thread = ThreadRef {
            subject,
            id: RemoteId::new("gl:disc:bad/1"),
            handle: RemoteHandle::new("gl:disc:bad/1"),
        };
        assert!(matches!(
            forge.reply_to_discussion(&thread, "oops").await,
            Err(ForgeError::InvalidRequest(_))
        ));
        // A thread named by its root note's `RemoteId` alone has no discussion
        // to reply under or resolve.
        let by_root = ThreadRef {
            subject: key(ItemKind::PullRequest, 42),
            id: RemoteId::new("gl:note:5"),
            handle: RemoteHandle::new("gl:note:5"),
        };
        assert!(matches!(
            forge.reply_to_discussion(&by_root, "oops").await,
            Err(ForgeError::InvalidRequest(_))
        ));
        assert!(matches!(
            forge.set_discussion_resolved(&by_root, true).await,
            Err(ForgeError::InvalidRequest(_))
        ));
        let mut misnamed = CommentRef {
            subject: key(ItemKind::PullRequest, 42),
            kind: CommentKind::Line,
            id: RemoteId::new("gl:note:6"),
            handle: RemoteHandle::new("gl:note:7"),
            thread: Some(by_root),
        };
        assert!(matches!(
            forge.delete_comment(&misnamed).await,
            Err(ForgeError::InvalidRequest(_))
        ));
        misnamed.handle = RemoteHandle::new("gl:note:6");
        misnamed.thread = Some(ThreadRef {
            subject: key(ItemKind::PullRequest, 42),
            id: RemoteId::new("gl:note:5"),
            handle: RemoteHandle::new("gl:disc:bad"),
        });
        assert!(matches!(
            forge.delete_comment(&misnamed).await,
            Err(ForgeError::InvalidRequest(_))
        ));
        // A note well named in a thread named by its root note is refused
        // the same way whatever is asked of it: deleting and reacting as
        // well as editing.
        let in_root_thread = CommentRef {
            subject: key(ItemKind::PullRequest, 42),
            kind: CommentKind::Line,
            id: RemoteId::new("gl:note:6"),
            handle: RemoteHandle::new("gl:note:6"),
            thread: Some(ThreadRef {
                subject: key(ItemKind::PullRequest, 42),
                id: RemoteId::new("gl:note:5"),
                handle: RemoteHandle::new("gl:note:5"),
            }),
        };
        assert!(matches!(
            forge.delete_comment(&in_root_thread).await,
            Err(ForgeError::InvalidRequest(_))
        ));
        assert!(matches!(
            forge.update_comment(&in_root_thread, "edit").await,
            Err(ForgeError::InvalidRequest(_))
        ));
        assert!(matches!(
            forge
                .reactions()
                .unwrap()
                .set_reaction(&in_root_thread, perch_core::ReactionKind::Heart, true)
                .await,
            Err(ForgeError::InvalidRequest(_))
        ));
    }

    #[tokio::test]
    async fn stray_file_anchor_fields_are_rejected_before_any_request() {
        let (forge, _server) = mock(|path, _| panic!("unexpected call to {path}")).await;
        let key = key(ItemKind::PullRequest, 42);
        for (start_line, start_side, opposite_line, start_opposite_line) in [
            (Some(1), None, None, None),
            (None, Some(Side::Left), None, None),
            (None, None, Some(1), None),
            (None, None, None, Some(1)),
        ] {
            let draft = InlineCommentDraft {
                anchor: DiffAnchor {
                    path: "changed.rs".into(),
                    old_path: None,
                    side: Side::Right,
                    line: None,
                    start_line,
                    start_side,
                    opposite_line,
                    start_opposite_line,
                    commit_sha: String::new(),
                    diff_refs: None,
                },
                body: "x".into(),
            };
            assert!(matches!(
                forge.create_inline_comment(&key, draft).await,
                Err(ForgeError::InvalidRequest(_))
            ));
        }
    }

    #[tokio::test]
    async fn missing_or_mismatched_diff_refs_fail_before_any_write() {
        let calls = Arc::new(AtomicUsize::new(0));
        let requests = calls.clone();
        let (forge, _server) = mock(move |path, req| {
            assert!(req.starts_with("get ") && path.ends_with("/merge_requests/42"));
            requests.fetch_add(1, Ordering::SeqCst);
            Reply::json(r#"{"iid":42,"sha":"1111111111111111111111111111111111111111"}"#)
        })
        .await;
        let key = key(ItemKind::PullRequest, 42);
        let draft = InlineCommentDraft {
            anchor: DiffAnchor {
                path: "x".into(),
                old_path: None,
                commit_sha: "1111111111111111111111111111111111111111".into(),
                line: Some(1),
                side: Side::Right,
                diff_refs: None,
                start_line: None,
                start_side: None,
                start_opposite_line: None,
                opposite_line: None,
            },
            body: "comment".into(),
        };
        assert!(matches!(
            forge
                .submit_review(
                    &key,
                    ReviewSubmission {
                        verdict: ReviewVerdict::Comment,
                        commit_sha: String::new(),
                        body: None,
                        comments: vec![draft.clone(), draft]
                    }
                )
                .await,
            Err(ForgeError::InvalidRequest(_))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn edit_receipt_survives_unavailable_delete_permission() {
        let edits = Arc::new(AtomicUsize::new(0));
        let count = edits.clone();
        let (forge, _server) = mock(move |path, request| {
            if path == "/api/graphql" {
                return Reply::status(403);
            }
            assert!(request.starts_with("put ") && path.ends_with("/merge_requests/42/notes/11"));
            count.fetch_add(1, Ordering::SeqCst);
            Reply::json(r#"{"id":11,"body":"edited","author":{"username":"note-author"}}"#)
        })
        .await;
        let target = perch_core::CommentRef {
            subject: key(ItemKind::PullRequest, 42),
            kind: perch_core::CommentKind::Conversation,
            id: RemoteId::new("gl:note:11"),
            handle: perch_core::RemoteHandle::new("gl:note:11"),
            thread: None,
        };
        let confirmed = forge.update_comment(&target, "edited").await.unwrap();
        assert_eq!(confirmed.target, target);
        assert!(
            matches!(confirmed.data,Some(perch_forge::PostedCommentData::Conversation(row)) if row.viewer_can_update && !row.viewer_can_delete)
        );
        assert_eq!(edits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn older_gitlab_schema_reads_note_awards_through_the_rest_api() {
        let requests = Arc::new(AtomicUsize::new(0));
        let calls = requests.clone();
        let (forge,_server)=mock(move|path,_|{
            if path=="/api/graphql"{
                if calls.fetch_add(1,Ordering::SeqCst)==0 {
                    return Reply::json(r#"{"errors":[{"extensions":{"code":"undefinedField","typeName":"Note","fieldName":"awardEmoji"}}]}"#);
                }
                return Reply::json(r#"{"data":{"currentUser":{"username":"alice"},"project":{"subject":{"userPermissions":{"update":true},"notes":{"nodes":[{"id":"gid://gitlab/DiscussionNote/12","system":false,"userPermissions":{"adminNote":true,"resolveNote":true}},{"id":"gid://gitlab/Note/14","system":true,"userPermissions":{"adminNote":false,"resolveNote":false}}],"pageInfo":{"hasNextPage":false}}}}}}"#);
            }
            if path.ends_with("/notes/12/award_emoji?per_page=100&page=1"){
                return Reply::json(r#"[{"id":1,"name":"heart","user":{"username":"alice"}}]"#);
            }
            assert!(!path.contains("/notes/14/"),"system notes have no award collection");
            if path.contains("/award_emoji?"){return Reply::json("[]");}
            if path.ends_with("/discussions?per_page=100&page=1"){
                return Reply::json(r#"[{"id":"0123456789012345678901234567890123456789","notes":[{"id":12,"body":"test"},{"id":14,"body":"assigned to Alice","system":true}]}]"#);
            }
            Reply::json(r#"{"iid":42,"description":"body"}"#)
        }).await;
        let view = forge
            .fetch_discussion(&key(ItemKind::Issue, 42))
            .await
            .unwrap();
        let row = &view.comments[0];
        assert!(row.viewer_can_update && row.reactions.groups[0].viewer_reacted);
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        assert_eq!(view.events.len(), 1);
    }

    #[tokio::test]
    async fn branch_lookup_skips_other_projects_and_closed_mrs_across_pages() {
        let (forge,_server)=mock(|path,_|{
            if path.ends_with("/projects/Fork%2FSub%2FProj"){return Reply::json(r#"{"id":2}"#);}
            assert!(path.contains("/projects/Team%2FSub%2FProj/merge_requests?state=opened&source_branch=feature%2Fone&per_page=100&page="),"{path}");
            if path.ends_with("page=1"){
                Reply::json(r#"[{"iid":10,"state":"opened","source_project_id":1},{"iid":11,"state":"closed","source_project_id":2}]"#).with_headers("x-next-page: 2\r\n")
            }else{
                Reply::json(r#"[{"iid":12,"state":"opened","source_project_id":2,"source_branch":"feature/one","target_branch":"main"}]"#)
            }
        }).await;
        let repo = key(ItemKind::PullRequest, 1).repo;
        let fork = RepoKey::new(repo.host(), "Fork/Sub/Proj").unwrap();
        let (found, tag) = changed(
            forge
                .find_change_for_branch(&repo, &fork, "feature/one", None)
                .await
                .unwrap(),
        );
        let found = found.unwrap();
        assert_eq!(found.number, 12);
        assert_eq!(found.head_repo.as_ref(), Some(&fork));
        assert!(matches!(
            forge
                .find_change_for_branch(&repo, &fork, "feature/one", Some(&tag))
                .await
                .unwrap(),
            Conditional::Unchanged
        ));
        let foreign = RepoKey::new("other.example", "Fork/Sub/Proj").unwrap();
        assert!(matches!(
            forge
                .find_change_for_branch(&repo, &foreign, "feature/one", None)
                .await,
            Err(ForgeError::InvalidRequest(_))
        ));
    }

    #[tokio::test]
    async fn branch_lookup_reports_an_inconclusive_search_at_its_page_limit() {
        let (forge, _server) = mock(|path, _| {
            if path.ends_with("/projects/Fork%2FProj") {
                return Reply::json(r#"{"id":2}"#);
            }
            assert!(path.contains("state=opened"));
            let page: usize = path.rsplit('=').next().unwrap().parse().unwrap();
            assert!(page <= 5);
            Reply::json(r#"[{"iid":10,"state":"opened","source_project_id":1}]"#)
                .with_headers(format!("X-Next-Page: {}\r\n", page + 1))
        })
        .await;
        let repo = key(ItemKind::PullRequest, 1).repo;
        let fork = RepoKey::new(repo.host(), "Fork/Proj").unwrap();
        assert!(
            matches!(forge.find_change_for_branch(&repo, &fork, "topic", None).await,
            Err(ForgeError::Conflict(message)) if message.contains("by number or URL"))
        );
    }

    #[tokio::test]
    async fn auto_merge_uses_the_supported_field_when_an_old_server_or_proxy_hides_the_version() {
        for known in [true, false] {
            let (forge, _server) = mock(move |path, req| {
                if path == "/api/v4/version" {
                    return if known {
                        Reply::json(r#"{"version":"17.10.5-ee"}"#)
                    } else {
                        Reply::status(403)
                    };
                }
                assert!(path.ends_with("/merge_requests/12/merge") && req.starts_with("put "));
                let body: serde_json::Value =
                    serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
                assert_eq!(body["sha"], "a".repeat(40));
                assert_eq!(body["merge_when_pipeline_succeeds"], true);
                assert!(body.get("auto_merge").is_none());
                Reply::json(r#"{"state":"opened","merge_when_pipeline_succeeds":true}"#)
            })
            .await;
            let result = forge
                .merge_change_request(
                    &key(ItemKind::PullRequest, 12),
                    perch_forge::MergeOptions {
                        head_sha: "a".repeat(40),
                        method: perch_core::MergeMethod::Merge,
                        commit_message: None,
                        auto_merge: true,
                        admin_bypass: false,
                        delete_source_branch: false,
                    },
                )
                .await
                .unwrap();
            assert!(!result.merged);
        }
    }

    #[tokio::test]
    async fn merge_options_serialize_actual_squash_receipts_and_queued_merges() {
        use perch_core::{CommitMessage, MergeMethod};
        use perch_forge::MergeOptions;
        let head = "a".repeat(40);
        let (forge,_server)=mock(|path,req|{
            if path == "/api/v4/version" { return Reply::json(r#"{"version":"17.11.0-ee"}"#); }
            assert!(path.ends_with("/merge_requests/12/merge") && req.starts_with("put "));
            let body:serde_json::Value=serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(body["sha"],"a".repeat(40));assert_eq!(body["squash"],true);
            assert_eq!(body["squash_commit_message"],"summary\n\nbody");
            assert_eq!(body["should_remove_source_branch"],true);
            assert!(body.get("merge_commit_message").is_none());
            if body["auto_merge"]==true {
                Reply::json(r#"{"state":"opened","merge_when_pipeline_succeeds":true,"squash_commit_sha":"stale"}"#)
            }else{
                Reply::json(serde_json::json!({"state":"merged","merge_commit_sha":"b".repeat(40),"squash_commit_sha":"c".repeat(40)}).to_string())
            }
        }).await;
        let key = key(ItemKind::PullRequest, 12);
        let opts = MergeOptions {
            head_sha: head,
            method: MergeMethod::Squash,
            commit_message: Some(CommitMessage {
                title: "summary".into(),
                body: "body".into(),
            }),
            auto_merge: false,
            admin_bypass: false,
            delete_source_branch: true,
        };
        // The overview never offers Rebase, so asking for it is a caller
        // bug; admin bypass is a merge feature GitLab lacks.
        assert!(matches!(
            forge
                .merge_change_request(
                    &key,
                    MergeOptions {
                        method: MergeMethod::Rebase,
                        ..opts.clone()
                    }
                )
                .await,
            Err(ForgeError::InvalidRequest(_))
        ));
        assert!(!MergeForge::features(&forge).admin_bypass);
        assert!(matches!(
            forge
                .merge_change_request(
                    &key,
                    MergeOptions {
                        admin_bypass: true,
                        ..opts.clone()
                    }
                )
                .await,
            Err(ForgeError::Unsupported(_))
        ));
        let queued = forge
            .merge_change_request(
                &key,
                MergeOptions {
                    auto_merge: true,
                    ..opts.clone()
                },
            )
            .await
            .unwrap();
        assert!(!queued.merged);
        assert!(queued.sha.is_none());
        let merged = perch_forge_conformance::assert_merge_contract(&forge, &key, opts).await;
        assert_eq!(merged.sha, Some("b".repeat(40)));
    }

    #[tokio::test]
    async fn file_writes_check_the_branch_and_file_revision_and_return_the_created_sha() {
        let (forge,_server)=mock(|path,req|{
            if path.ends_with("/repository/branches/topic%2Fone"){
                Reply::json(serde_json::json!({"commit":{"id":"a".repeat(40)}}).to_string())
            }else if path.contains("/repository/files/new%20file?ref="){
                Reply::status(404)
            }else if path.contains("/repository/files/existing?ref="){
                Reply::json(r#"{"last_commit_id":"earlier-file-revision","encoding":"base64","content":"aGVs\nbG8="}"#)
            }else if path.ends_with("/repository/commits"){
                assert!(req.starts_with("post "));
                let payload:serde_json::Value=serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
                assert_eq!(payload["branch"],"topic/one");let action=&payload["actions"][0];
                assert_eq!(action["content"],"hello");
                if action["file_path"]=="existing"{
                    assert_eq!(action["action"],"update");assert_eq!(action["last_commit_id"],"earlier-file-revision");
                }else{
                    assert_eq!(action["file_path"],"new file");assert_eq!(action["action"],"create");assert!(action.get("last_commit_id").is_none());
                }
                Reply::json(serde_json::json!({"id":"b".repeat(40)}).to_string())
            }else{panic!("unexpected request {path}")}
        }).await;
        let files = forge.remote_files().unwrap();
        let repo = key(ItemKind::PullRequest, 1).repo;
        assert_eq!(
            files
                .read_file(&repo, "main", "existing")
                .await
                .unwrap()
                .as_deref(),
            Some("hello")
        );
        for path in ["new file", "existing"] {
            assert_eq!(
                files
                    .commit_file(&repo, "topic/one", &"a".repeat(40), path, "hello", "edit")
                    .await
                    .unwrap(),
                "b".repeat(40)
            );
        }
        assert!(matches!(
            files
                .commit_file(
                    &repo,
                    "topic/one",
                    &"d".repeat(40),
                    "existing",
                    "hello",
                    "stale"
                )
                .await,
            Err(ForgeError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn lifecycle_requires_confirmed_state_and_merge_receipts() {
        use perch_core::MergeMethod;
        use perch_forge::{ChangeStateAction, MergeOptions};
        let (forge, _server) = mock(|path, _| {
            let sha = "a".repeat(40);
            let receipt = if path.ends_with("/1/merge") {
                serde_json::json!({"state":"merged","sha":sha})
            } else if path.ends_with("/2/merge") {
                serde_json::json!({"state":"merged","sha":sha,"squash_commit_sha":"b".repeat(40)})
            } else if path.ends_with("/3/merge") {
                serde_json::json!({"state":"opened","auto_merge_enabled":false})
            } else if path.ends_with("/merge_requests/4") {
                serde_json::json!({"iid":4,"state":"merged"})
            } else if path.ends_with("/issues/5") {
                serde_json::json!({"iid":5,"state":"closed"})
            } else {
                serde_json::json!({"iid":100,"state":"closed"})
            };
            Reply::json(receipt.to_string())
        })
        .await;
        let opts = MergeOptions {
            head_sha: "a".repeat(40),
            method: MergeMethod::Merge,
            commit_message: None,
            auto_merge: false,
            delete_source_branch: false,
            admin_bypass: false,
        };
        for (number, sha) in [(1, "a"), (2, "b")] {
            let receipt = forge
                .merge_change_request(&key(ItemKind::PullRequest, number), opts.clone())
                .await
                .unwrap();
            assert!(receipt.merged);
            assert_eq!(receipt.sha, Some(sha.repeat(40)));
        }
        assert!(matches!(
            forge
                .merge_change_request(
                    &key(ItemKind::PullRequest, 3),
                    MergeOptions {
                        auto_merge: true,
                        ..opts
                    }
                )
                .await,
            Err(ForgeError::Conflict(_))
        ));
        for number in [4, 6] {
            assert!(matches!(
                forge
                    .set_change_state(
                        &key(ItemKind::PullRequest, number),
                        ChangeStateAction::Close
                    )
                    .await,
                Err(ForgeError::Conflict(_))
            ));
        }
        let issues = forge.issues().unwrap();
        assert!(matches!(
            issues.reopen_issue(&key(ItemKind::Issue, 5)).await,
            Err(ForgeError::Conflict(_))
        ));
        assert!(matches!(
            issues.close_issue(&key(ItemKind::Issue, 6), None).await,
            Err(ForgeError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn lifecycle_prerequisite_reads_never_authorize_writes_by_a_new_account() {
        let access = tempfile::NamedTempFile::new().unwrap();
        let file = access.path().to_owned();
        for step in ["reviewers", "file", "fork"] {
            std::fs::write(&file, "first").unwrap();
            let changing = file.clone();
            let writes = Arc::new(AtomicUsize::new(0));
            let attempts = writes.clone();
            let (forge, _server) = mock_with(
                |cfg| {
                    cfg.connection.access = Some(ForgeAccessConfig {
                        header_name: Some("x-session".into()),
                        header_command: vec!["cat".into(), file.to_string_lossy().into_owned()],
                        ttl_secs: 0,
                        headers_json_command: Vec::new(),
                        remediation: None,
                    })
                },
                move |path, request| {
                    if !request.starts_with("get ") {
                        attempts.fetch_add(1, Ordering::SeqCst);
                        return Reply::status(500);
                    }
                    if path.contains("/branches/") {
                        return Reply::json(
                            serde_json::json!({"commit":{"id":"a".repeat(40)}}).to_string(),
                        );
                    }
                    std::fs::write(&changing, "second").unwrap();
                    if path.contains("/users?") {
                        Reply::json(r#"[{"id":1,"username":"reviewer"}]"#)
                    } else if path.contains("/files/") {
                        Reply::status(404)
                    } else {
                        Reply::json(r#"{"id":1}"#)
                    }
                },
            )
            .await;
            let key = key(ItemKind::PullRequest, 1);
            let error = match step {
                "reviewers" => forge
                    .set_requested_reviewers(&key, &["reviewer".into()])
                    .await
                    .unwrap_err(),
                "file" => forge
                    .remote_files()
                    .unwrap()
                    .commit_file(
                        &key.repo,
                        "main",
                        &"a".repeat(40),
                        "file.txt",
                        "text",
                        "add",
                    )
                    .await
                    .unwrap_err(),
                _ => forge
                    .create_change_request(perch_forge::CreateChangeRequest {
                        repo: key.repo.clone(),
                        head_repo: Some(RepoKey::new(key.repo.host(), "Fork/Project").unwrap()),
                        head_branch: "feature".into(),
                        base_branch: "main".into(),
                        title: "open".into(),
                        body: "text".into(),
                        draft: false,
                    })
                    .await
                    .unwrap_err(),
            };
            assert!(matches!(error, ForgeError::Conflict(_)), "{step}: {error}");
            assert_eq!(writes.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn probe_capabilities_updates_request_changes_and_retains_static_default_on_failure() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_owned();
        std::fs::write(&path, "glpat-v1").unwrap();
        let token_file = path.clone();
        let next_token = Arc::new(std::sync::Mutex::new(None::<String>));
        let next_token_copy = next_token.clone();

        let mode = Arc::new(AtomicUsize::new(0));
        let posts = Arc::new(AtomicUsize::new(0));
        let mode_copy = mode.clone();
        let posts_copy = posts.clone();
        let (forge, _server) = mock_with(
            |config| {
                config.connection.auth.token = None;
                config.connection.auth.token_command =
                    vec!["cat".into(), path.to_str().unwrap().into()];
            },
            move |path, request| {
                if request.starts_with("get ") && path == "/api/v4/user" {
                    let mut next = next_token_copy.lock().unwrap();
                    if let Some(rotated) = next.take() {
                        std::fs::write(&token_file, rotated).unwrap();
                        return Reply::status(401);
                    }
                    return Reply::json(r#"{"username":"alice"}"#);
                }
                if request.starts_with("post ") && path == "/api/graphql" {
                    posts_copy.fetch_add(1, Ordering::SeqCst);
                    match mode_copy.load(Ordering::SeqCst) {
                        // Older schema omitting `mergeRequestRequestChanges`
                        0 => {
                            Reply::json(r#"{"data":{"__type":{"fields":[{"name":"createNote"}]}}}"#)
                        }
                        // Newer schema advertising `mergeRequestRequestChanges`
                        1 => Reply::json(
                            r#"{"data":{"__type":{"fields":[{"name":"mergeRequestRequestChanges"}]}}}"#,
                        ),
                        // Transient error must preserve previous definitive state
                        _ => Reply::status(500),
                    }
                } else {
                    Reply::status(404)
                }
            },
        )
        .await;
        assert!(perch_forge::capabilities(&forge)
            .contains(perch_forge::ForgeCapabilities::REVIEW_REQUEST_CHANGES));

        // 1. Initial probe learns schema lacks `mergeRequestRequestChanges`.
        forge.probe_capabilities().await;
        assert!(!perch_forge::capabilities(&forge)
            .contains(perch_forge::ForgeCapabilities::REVIEW_REQUEST_CHANGES));
        assert_eq!(posts.load(Ordering::SeqCst), 1);

        // submit_review with RequestChanges fails before touching HTTP.
        let err = forge
            .submit_review(
                &key(ItemKind::PullRequest, 5),
                ReviewSubmission {
                    commit_sha: "a".repeat(40),
                    verdict: ReviewVerdict::RequestChanges,
                    body: Some("blocked".into()),
                    comments: Vec::new(),
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ForgeError::Unsupported(_)), "{err:?}");
        assert_eq!(posts.load(Ordering::SeqCst), 1);

        // 2. Repeated probe on the same credential version is memoized (no extra POST).
        mode.store(1, Ordering::SeqCst);
        forge.probe_capabilities().await;
        assert_eq!(posts.load(Ordering::SeqCst), 1);
        assert!(!perch_forge::capabilities(&forge)
            .contains(perch_forge::ForgeCapabilities::REVIEW_REQUEST_CHANGES));

        // 3. Rotate credentials, then fail transiently (500): UNSUPPORTED must be preserved!
        *next_token.lock().unwrap() = Some("glpat-v2".into());
        forge.viewer().await.unwrap();
        mode.store(2, Ordering::SeqCst);
        forge.probe_capabilities().await;
        assert_eq!(posts.load(Ordering::SeqCst), 2);
        assert!(
            !perch_forge::capabilities(&forge)
                .contains(perch_forge::ForgeCapabilities::REVIEW_REQUEST_CHANGES),
            "transient error must not erase prior definitive UNSUPPORTED result"
        );

        // 4. Subsequent retry (since error didn't lock v2) sees newer schema -> SUPPORTED.
        mode.store(1, Ordering::SeqCst);
        forge.probe_capabilities().await;
        assert_eq!(posts.load(Ordering::SeqCst), 3);
        assert!(perch_forge::capabilities(&forge)
            .contains(perch_forge::ForgeCapabilities::REVIEW_REQUEST_CHANGES));

        // 5. Rotate credentials again, then fail transiently: SUPPORTED stays preserved.
        *next_token.lock().unwrap() = Some("glpat-v3".into());
        forge.viewer().await.unwrap();
        mode.store(2, Ordering::SeqCst);
        forge.probe_capabilities().await;
        assert!(perch_forge::capabilities(&forge)
            .contains(perch_forge::ForgeCapabilities::REVIEW_REQUEST_CHANGES));
    }
}

mod draft_notes_batching {
    use super::*;
    use perch_forge::{ForgeError, PostedCommentData};
    use serde_json::{json, Value};
    use std::sync::Mutex;

    const BASE: &str = "2222222222222222222222222222222222222222";
    const START: &str = "3333333333333333333333333333333333333333";
    const HEAD: &str = "1111111111111111111111111111111111111111";

    fn mr_key() -> SubjectKey {
        SubjectKey::new(
            RepoKey::new("gitlab.internal.example", "org/review/proj").unwrap(),
            ItemKind::PullRequest,
            12,
        )
    }

    fn inline_draft(path: &str, line: Option<u32>, body: &str) -> InlineCommentDraft {
        InlineCommentDraft {
            anchor: DiffAnchor {
                path: path.into(),
                old_path: Some(path.into()),
                side: Side::Right,
                start_line: None,
                line,
                opposite_line: line,
                start_side: None,
                start_opposite_line: None,
                commit_sha: HEAD.into(),
                diff_refs: Some(DiffRefs {
                    base_sha: BASE.into(),
                    start_sha: START.into(),
                    head_sha: HEAD.into(),
                }),
            },
            body: body.into(),
        }
    }

    #[derive(Clone)]
    struct DraftEntry {
        id: u64,
        author_id: u64,
        note: String,
        position: Value,
    }

    struct BatchServerState {
        discussions: Vec<Value>,
        draft_notes: Vec<DraftEntry>,
        next_draft_id: u64,
        next_note_id: u64,
        drafts_404: bool,
        fail_create_at: Option<usize>,
        create_attempts: usize,
        fail_bulk_publish_status: Option<u16>,
        skip_publish_draft_index: Option<usize>,
        requests: Vec<String>,
        deleted_drafts: Vec<u64>,
        bulk_publish_calls: usize,
        direct_discussion_posts: usize,
        approve_calls: usize,
    }

    impl Default for BatchServerState {
        fn default() -> Self {
            Self {
                discussions: Vec::new(),
                draft_notes: Vec::new(),
                next_draft_id: 100,
                next_note_id: 500,
                drafts_404: false,
                fail_create_at: None,
                create_attempts: 0,
                fail_bulk_publish_status: None,
                skip_publish_draft_index: None,
                requests: Vec::new(),
                deleted_drafts: Vec::new(),
                bulk_publish_calls: 0,
                direct_discussion_posts: 0,
                approve_calls: 0,
            }
        }
    }

    impl BatchServerState {
        fn add_published(&mut self, body: &str, author_id: u64, position: Value) -> (String, u64) {
            self.next_note_id += 1;
            let id = self.next_note_id;
            let hash = format!("d15c{id:036x}");
            self.discussions.push(json!({
                "id": hash,
                "individual_note": false,
                "notes": [{
                    "id": id,
                    "body": body,
                    "author": {"id": author_id, "username": if author_id == 7 { "alice" } else { "bob" }, "avatar_url": ""},
                    "created_at": "2026-10-01T10:00:00Z",
                    "updated_at": "2026-10-01T10:00:00Z",
                    "system": false,
                    "resolvable": true,
                    "resolved": false,
                    "position": position,
                }]
            }));
            (hash, id)
        }

        fn handle(&mut self, method: &str, path: &str, body: &str) -> (u16, String) {
            let route = path.split('?').next().unwrap_or(path);
            let mr_prefix = "/api/v4/projects/org%2Freview%2Fproj/merge_requests/12";
            let rest = route.strip_prefix(mr_prefix).unwrap_or(route);
            self.requests.push(format!("{method} {rest}"));
            let data: Value = serde_json::from_str(body).unwrap_or(Value::Null);

            match (method, rest) {
                ("GET", "") => (
                    200,
                    json!({
                        "iid": 12,
                        "title": "Batch test",
                        "state": "opened",
                        "sha": HEAD,
                        "web_url": "https://gitlab.internal.example/org/review/proj/-/merge_requests/12",
                        "diff_refs": {"base_sha": BASE, "start_sha": START, "head_sha": HEAD},
                    })
                    .to_string(),
                ),
                ("GET", "/discussions") => (200, Value::Array(self.discussions.clone()).to_string()),
                ("GET", "/draft_notes") => {
                    if self.drafts_404 {
                        return (404, json!({"message": "404 Not Found"}).to_string());
                    }
                    let items: Vec<Value> = self
                        .draft_notes
                        .iter()
                        .map(|d| {
                            json!({
                                "id": d.id,
                                "author_id": d.author_id,
                                "note": d.note,
                                "position": d.position,
                            })
                        })
                        .collect();
                    (200, Value::Array(items).to_string())
                }
                ("POST", "/draft_notes") => {
                    if self.drafts_404 {
                        return (404, json!({"message": "404 Not Found"}).to_string());
                    }
                    let attempt = self.create_attempts;
                    self.create_attempts += 1;
                    if self.fail_create_at == Some(attempt) {
                        return (
                            400,
                            json!({"message": "400 Bad request - invalid position"}).to_string(),
                        );
                    }
                    self.next_draft_id += 1;
                    let entry = DraftEntry {
                        id: self.next_draft_id,
                        author_id: 7,
                        note: data["note"].as_str().unwrap_or_default().to_owned(),
                        position: data["position"].clone(),
                    };
                    let reply = json!({
                        "id": entry.id,
                        "author_id": entry.author_id,
                        "note": entry.note,
                        "position": entry.position,
                    });
                    self.draft_notes.push(entry);
                    (201, reply.to_string())
                }
                ("DELETE", p) if p.starts_with("/draft_notes/") => {
                    let id: u64 = p.trim_start_matches("/draft_notes/").parse().unwrap_or(0);
                    self.deleted_drafts.push(id);
                    let before = self.draft_notes.len();
                    self.draft_notes.retain(|d| d.id != id);
                    if self.draft_notes.len() == before {
                        (404, json!({"message": "404 Draft Note Not Found"}).to_string())
                    } else {
                        (204, String::new())
                    }
                }
                ("POST", "/draft_notes/bulk_publish") => {
                    self.bulk_publish_calls += 1;
                    if let Some(code) = self.fail_bulk_publish_status {
                        return (
                            code,
                            json!({"message": format!("{code} bulk publish rejected")}).to_string(),
                        );
                    }
                    let drafts = std::mem::take(&mut self.draft_notes);
                    for (idx, draft) in drafts.into_iter().enumerate() {
                        if self.skip_publish_draft_index == Some(idx) {
                            // Simulate GitLab's PublishService keeping an unpersisted draft.
                            self.draft_notes.push(draft);
                            continue;
                        }
                        self.add_published(&draft.note, draft.author_id, draft.position);
                    }
                    (204, String::new())
                }
                ("POST", "/discussions") => {
                    self.direct_discussion_posts += 1;
                    let note_body = data["body"].as_str().unwrap_or_default();
                    let pos = data["position"].clone();
                    self.add_published(note_body, 7, pos);
                    (201, self.discussions.last().unwrap().to_string())
                }
                ("POST", "/notes") => {
                    self.next_note_id += 1;
                    let id = self.next_note_id;
                    let note_body = data["body"].as_str().unwrap_or_default();
                    (
                        201,
                        json!({
                            "id": id,
                            "body": note_body,
                            "author": {"id": 7, "username": "alice", "avatar_url": ""},
                            "created_at": "2026-10-01T10:00:00Z",
                            "updated_at": "2026-10-01T10:00:00Z",
                            "system": false,
                            "resolvable": false,
                            "resolved": false,
                        })
                        .to_string(),
                    )
                }
                ("POST", "/approve") => {
                    self.approve_calls += 1;
                    (201, json!({"approved": true}).to_string())
                }
                _ => (404, json!({"message": format!("unexpected {method} {path}")}).to_string()),
            }
        }
    }

    async fn start_batch_mock(
        state: Arc<Mutex<BatchServerState>>,
    ) -> (GitLabForge, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shared = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let state = shared.clone();
                tokio::spawn(async move {
                    let req = read_request(&mut socket).await;
                    if req.is_empty() {
                        return;
                    }
                    let (head, body) = req.split_once("\r\n\r\n").unwrap_or((req.as_str(), ""));
                    let mut line = head.lines().next().unwrap_or_default().split_whitespace();
                    let method = line.next().unwrap_or_default();
                    let path = line.next().unwrap_or_default();
                    let (status, reply) = state.lock().unwrap().handle(method, path, body);
                    let wire = format!(
                        "HTTP/1.1 {status} mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    let _ = socket.write_all(wire.as_bytes()).await;
                });
            }
        });
        let mut config = gitlab_config(format!("http://{addr}/api/v4"));
        config.connection.access = None;
        (GitLabForge::from_config(&config).unwrap(), task)
    }

    #[tokio::test]
    async fn batched_review_publishes_multiple_draft_notes_and_reconciles_receipts() {
        let state = Arc::new(Mutex::new(BatchServerState::default()));
        // Pre-existing identical comment on the same line must NOT be mistaken for the new one.
        state.lock().unwrap().add_published(
            "Same nit",
            7,
            json!({
                "base_sha": BASE, "start_sha": START, "head_sha": HEAD,
                "old_path": "src/a.rs", "new_path": "src/a.rs",
                "position_type": "text", "old_line": 10, "new_line": 10,
            }),
        );
        let (forge, server) = start_batch_mock(state.clone()).await;

        let submitted = forge
            .submit_review(
                &mr_key(),
                ReviewSubmission {
                    verdict: ReviewVerdict::Approve,
                    body: Some("Ship it".into()),
                    commit_sha: HEAD.into(),
                    comments: vec![
                        inline_draft("src/a.rs", Some(10), "Same nit"),
                        inline_draft("src/a.rs", Some(10), "Second nit on same line"),
                        inline_draft("src/b.rs", None, "Whole file note"),
                    ],
                },
            )
            .await
            .unwrap();

        assert!(submitted.warning.is_none());
        assert_eq!(submitted.comments.len(), 3);
        let receipts: Vec<_> = submitted
            .comments
            .iter()
            .map(|c| c.as_ref().expect("confirmed receipt"))
            .collect();
        // Pre-existing note was 501; new notes are 502, 503, 504 in submission order.
        assert_eq!(receipts[0].target.id, RemoteId::new("gl:note:502"));
        assert_eq!(receipts[1].target.id, RemoteId::new("gl:note:503"));
        assert_eq!(receipts[2].target.id, RemoteId::new("gl:note:504"));
        assert_eq!(receipts[0].body, "Same nit");
        assert_eq!(receipts[1].body, "Second nit on same line");
        assert_eq!(receipts[2].body, "Whole file note");
        assert_eq!(
            receipts[2].target.kind,
            perch_core::CommentKind::FileComment
        );
        assert!(receipts.iter().all(|r| {
            r.target.thread.is_some()
                && matches!(&r.data, Some(PostedCommentData::Inline(row)) if row.viewer_can_update && row.viewer_can_delete)
        }));
        assert_eq!(submitted.summary.as_ref().unwrap().body, "Ship it");

        let s = state.lock().unwrap();
        assert_eq!(s.bulk_publish_calls, 1);
        assert_eq!(s.direct_discussion_posts, 0);
        assert_eq!(s.approve_calls, 1);
        assert!(s.draft_notes.is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn preexisting_web_draft_notes_fall_back_to_direct_discussions_without_publishing_them() {
        let state = Arc::new(Mutex::new(BatchServerState::default()));
        state.lock().unwrap().draft_notes.push(DraftEntry {
            id: 999,
            author_id: 7,
            note: "Unfinished web UI draft".into(),
            position: json!({
                "base_sha": BASE, "start_sha": START, "head_sha": HEAD,
                "old_path": "src/other.rs", "new_path": "src/other.rs",
                "position_type": "text", "old_line": 1, "new_line": 1,
            }),
        });
        let (forge, server) = start_batch_mock(state.clone()).await;

        let submitted = forge
            .submit_review(
                &mr_key(),
                ReviewSubmission {
                    verdict: ReviewVerdict::Comment,
                    body: None,
                    commit_sha: HEAD.into(),
                    comments: vec![inline_draft("src/a.rs", Some(10), "Perch comment")],
                },
            )
            .await
            .unwrap();

        assert!(submitted.warning.is_none());
        assert_eq!(submitted.comments.len(), 1);
        assert_eq!(
            submitted.comments[0].as_ref().unwrap().body,
            "Perch comment"
        );
        let s = state.lock().unwrap();
        assert_eq!(
            s.bulk_publish_calls, 0,
            "must never bulk_publish web drafts"
        );
        assert_eq!(s.direct_discussion_posts, 1);
        assert!(s.deleted_drafts.is_empty(), "must not delete web drafts");
        assert_eq!(s.draft_notes.len(), 1);
        assert_eq!(s.draft_notes[0].id, 999);
        server.abort();
    }

    #[tokio::test]
    async fn missing_draft_notes_endpoint_404_falls_back_to_direct_discussions() {
        let state = Arc::new(Mutex::new(BatchServerState {
            drafts_404: true,
            ..BatchServerState::default()
        }));
        let (forge, server) = start_batch_mock(state.clone()).await;

        let submitted = forge
            .submit_review(
                &mr_key(),
                ReviewSubmission {
                    verdict: ReviewVerdict::Comment,
                    body: Some("Summary".into()),
                    commit_sha: HEAD.into(),
                    comments: vec![inline_draft("src/a.rs", Some(10), "Legacy GitLab comment")],
                },
            )
            .await
            .unwrap();

        assert!(submitted.warning.is_none());
        assert_eq!(submitted.comments.len(), 1);
        assert!(submitted.comments[0].is_some());
        assert!(submitted.summary.is_some());
        let s = state.lock().unwrap();
        assert_eq!(s.bulk_publish_calls, 0);
        assert_eq!(s.direct_discussion_posts, 1);
        server.abort();
    }

    #[tokio::test]
    async fn draft_note_creation_failure_cleans_up_earlier_drafts_without_publishing() {
        let state = Arc::new(Mutex::new(BatchServerState {
            fail_create_at: Some(1),
            ..BatchServerState::default()
        }));
        let (forge, server) = start_batch_mock(state.clone()).await;

        let err = forge
            .submit_review(
                &mr_key(),
                ReviewSubmission {
                    verdict: ReviewVerdict::Approve,
                    body: Some("Should not post".into()),
                    commit_sha: HEAD.into(),
                    comments: vec![
                        inline_draft("src/a.rs", Some(10), "First"),
                        inline_draft("src/a.rs", Some(11), "Second fails"),
                    ],
                },
            )
            .await
            .unwrap_err();

        assert!(
            matches!(
                err,
                ForgeError::InvalidRequest(_) | ForgeError::Status { .. }
            ),
            "{err:?}"
        );
        let s = state.lock().unwrap();
        assert_eq!(s.bulk_publish_calls, 0);
        assert_eq!(s.approve_calls, 0);
        assert_eq!(s.deleted_drafts, vec![101]);
        assert!(s.draft_notes.is_empty(), "must leave zero orphan drafts");
        assert!(s.discussions.is_empty(), "must publish nothing");
        server.abort();
    }

    #[tokio::test]
    async fn partial_bulk_publish_returns_sparse_receipts_and_deletes_unpublished_draft() {
        let state = Arc::new(Mutex::new(BatchServerState {
            skip_publish_draft_index: Some(1),
            ..BatchServerState::default()
        }));
        let (forge, server) = start_batch_mock(state.clone()).await;

        let submitted = forge
            .submit_review(
                &mr_key(),
                ReviewSubmission {
                    verdict: ReviewVerdict::Approve,
                    body: Some("Do not approve partial review".into()),
                    commit_sha: HEAD.into(),
                    comments: vec![
                        inline_draft("src/a.rs", Some(10), "First publishes"),
                        inline_draft("src/a.rs", Some(11), "Middle stays unpublished"),
                        inline_draft("src/a.rs", Some(12), "Third publishes"),
                    ],
                },
            )
            .await
            .unwrap();

        assert!(submitted.warning.is_some());
        assert!(
            submitted.summary.is_none(),
            "summary skipped on partial batch"
        );
        assert_eq!(submitted.comments.len(), 3);
        assert_eq!(
            submitted.comments[0].as_ref().unwrap().body,
            "First publishes"
        );
        assert!(submitted.comments[1].is_none());
        assert_eq!(
            submitted.comments[2].as_ref().unwrap().body,
            "Third publishes"
        );
        let s = state.lock().unwrap();
        assert_eq!(s.bulk_publish_calls, 1);
        assert_eq!(s.approve_calls, 0, "verdict must not fire on partial batch");
        assert_eq!(s.deleted_drafts, vec![102]);
        assert!(s.draft_notes.is_empty(), "unconfirmed draft cleaned up");
        server.abort();
    }

    #[tokio::test]
    async fn bulk_publish_failure_cleans_up_drafts_and_errors_when_nothing_published() {
        let state = Arc::new(Mutex::new(BatchServerState {
            fail_bulk_publish_status: Some(403),
            ..BatchServerState::default()
        }));
        let (forge, server) = start_batch_mock(state.clone()).await;

        let err = forge
            .submit_review(
                &mr_key(),
                ReviewSubmission {
                    verdict: ReviewVerdict::Approve,
                    body: Some("Summary".into()),
                    commit_sha: HEAD.into(),
                    comments: vec![
                        inline_draft("src/a.rs", Some(10), "First"),
                        inline_draft("src/a.rs", Some(11), "Second"),
                    ],
                },
            )
            .await
            .unwrap_err();

        assert!(matches!(err, ForgeError::Forbidden(_)), "{err:?}");
        let s = state.lock().unwrap();
        assert_eq!(s.bulk_publish_calls, 1);
        assert_eq!(s.approve_calls, 0);
        assert_eq!(s.deleted_drafts, vec![101, 102]);
        assert!(s.draft_notes.is_empty());
        assert!(s.discussions.is_empty());
        server.abort();
    }
}
