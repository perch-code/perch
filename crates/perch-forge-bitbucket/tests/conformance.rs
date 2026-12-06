//! Conformance tests for both Bitbucket Cloud (REST 2.0) and Bitbucket Data
//! Center (REST 1.0), verifying degraded capabilities (`!NOTIFICATIONS`,
//! `!REACTIONS`, `!STARS`) and distinct ref/URL conventions.

use perch_core::{
    ForgeAuthConfig, ForgeConfig, ForgeConnectionConfig, ForgeId, ForgeKind, ForgeRouteConfig,
    GitProtocol, ItemKind, RepoKey, SubjectKey,
};
use perch_forge::{
    ChangeStateAction, ChangeStateForge, Forge, ForgeCapabilities, ThreadResolutionForge,
};
use perch_forge_bitbucket::BitbucketForge;
use perch_forge_conformance::{
    assert_capability_consistency, assert_core_read_contract, assert_url_and_identity_contract,
    assert_wrong_kinds_are_invalid_requests,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn start_mock_bitbucket(is_dc: bool) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");

                let method = req.split_whitespace().next().unwrap_or("");
                let body = if !is_dc {
                    if method=="PUT" && path=="/2.0/repositories/my-ws/service/pullrequests/5" {
                        if req.ends_with(r#"{"description":"Edited body"}"#) {r#"{"id":5,"description":"Edited body"}"#}else{"{}"}
                    } else if path=="/2.0/repositories/my-ws/service/pullrequests?state=OPEN&sort=-updated_on&pagelen=1" {
                        r#"{"values":[{"id":5,"title":"one","state":"OPEN","updated_on":"2026-10-02T00:00:00Z"}],"next":"?page=2"}"#
                    } else if path == "/2.0/repositories/my-ws/service/pullrequests?state=MERGED&state=DECLINED&state=SUPERSEDED&sort=-updated_on&pagelen=30" {
                        r#"{"values":[{"id":12,"title":"merged","state":"MERGED"},{"id":13,"title":"declined","state":"DECLINED"}]}"#
                    } else if path=="/2.0/repositories/my-ws/service/pullrequests?page=2" {
                        r#"{"values":[{"id":3,"title":"two","state":"OPEN","updated_on":"2026-10-01T00:00:00Z"}]}"#
                    } else if path == "/2.0/user" {
                        r#"{"username":"alice","display_name":"Alice"}"#
                    } else if path=="/2.0/repositories/my-ws/service/commit/0123456789abcdef0123456789abcdef01234567/statuses?pagelen=100" {
                        r#"{"values":[]}"#
                    } else if path.ends_with("/pullrequests/5") {
                        r#"{"id":5,"title":"Bitbucket Cloud PR","description":"Cloud body","state":"OPEN","draft":false,"author":{"username":"alice"},"source":{"repository":{"full_name":"Other/Service"},"branch":{"name":"feat"},"commit":{"hash":"0123456789ab"}},"destination":{"branch":{"name":"main"},"commit":{"hash":"def456"}}}"#
                    } else if path == "/2.0/repositories/my-ws/service/pullrequests/5/commits?pagelen=100" {
                        r#"{"values":[{"hash":"0123456789abcdef0123456789abcdef01234567"}]}"#
                    } else if path.ends_with("/pullrequests/6") {
                        r#"{"id":6,"source":{"branch":{"name":"feature"},"commit":{"hash":"0123456789ab"}}}"#
                    } else if path == "/2.0/repositories/my-ws/service/commit/0123456789ab" {
                        r#"{"hash":"123456789abcdef0123456789abcdef012345678"}"#
                    } else if path == "/2.0/repositories/my-ws/service/pullrequests/5/comments?pagelen=100" {
                        r#"{"values":[{"id":14,"parent":{"id":13},"content":{"raw":"reply"}}],"next":"?page=2"}"#
                    } else if path == "/2.0/repositories/my-ws/service/pullrequests/5/comments?page=2" {
                        r#"{"values":[{"id":13,"inline":{"to":2,"path":"main.rs"},"content":{"raw":"root"}}]}"#
                    } else if path == "/2.0/repositories/my-ws/service/pullrequests?state=OPEN&state=MERGED&state=DECLINED&state=SUPERSEDED&sort=-updated_on&pagelen=10" {
                        r#"{"values":[{"id":5,"title":"Bitbucket Cloud PR","state":"OPEN","draft":false,"author":{"username":"alice"}}]}"#
                    } else {
                        "{}"
                    }
                } else if path=="/rest/api/1.0/projects/PROJ/repos/service/pull-requests?state=OPEN&limit=100&start=0" {
                    r#"{"values":[{"id":8,"title":"two","state":"OPEN","updatedDate":1000000}],"isLastPage":false,"nextPageStart":33}"#
                } else if path=="/rest/api/1.0/projects/PROJ/repos/service/pull-requests?state=OPEN&limit=100&start=33" {
                    r#"{"values":[{"id":9,"title":"one","state":"OPEN","updatedDate":2000000}],"isLastPage":true}"#
                } else if path == "/rest/api/1.0/projects/PROJ/repos/service/pull-requests?state=MERGED&limit=100&start=0" {
                    r#"{"values":[{"id":12,"title":"merged","state":"MERGED"}],"isLastPage":true}"#
                } else if path == "/rest/api/1.0/projects/PROJ/repos/service/pull-requests?state=DECLINED&limit=100&start=0" {
                    r#"{"values":[{"id":13,"title":"declined","state":"DECLINED"}],"isLastPage":true}"#
                } else if path == "/rest/api/1.0/application-properties" {
                    r#"{"version":"9.4.24"}"#
                } else if path == "/plugins/servlet/applinks/whoami" {
                    ""
                } else if path=="/rest/build-status/1.0/commits/111aaa111aaa111aaa111aaa111aaa111aaa111a?limit=100&start=0" {
                    r#"{"values":[],"isLastPage":true}"#
                } else if method=="POST" && path=="/rest/api/1.0/projects/PROJ/repos/service/pull-requests/9/comments" {
                    r#"{"id":17,"createdDate":1800000000000,"author":{"slug":"bob"},"text":"posted"}"#
                } else if path.ends_with("/pull-requests/9") {
                    r#"{"id":9,"title":"Bitbucket DC PR","description":"DC body","state":"OPEN","draft":false,"author":{"user":{"slug":"bob"}},"fromRef":{"displayId":"feat","latestCommit":"111aaa111aaa111aaa111aaa111aaa111aaa111a","repository":{"slug":"Worker","project":{"key":"Fork"}}},"toRef":{"displayId":"main","latestCommit":"222bbb"}}"#
                } else if path == "/rest/api/1.0/projects/PROJ/repos/service/pull-requests?state=ALL&limit=100&start=0" {
                    r#"{"isLastPage":true,"values":[{"id":9,"title":"Bitbucket DC PR","state":"OPEN","draft":false,"author":{"user":{"slug":"bob"}}}]}"#
                } else {
                    "{}"
                };

                let auth = if is_dc {
                    "Bearer bb-dc-token"
                } else {
                    "Basic YWxpY2VAZXhhbXBsZS5jb206YmItdG9rZW4="
                };
                let authorized = req
                    .lines()
                    .filter_map(|l| l.split_once(':'))
                    .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v.trim() == auth);
                let status = if !authorized {
                    "401 Unauthorized"
                } else if !is_dc && path.ends_with("/pullrequests/8") {
                    "403 Forbidden"
                } else if body == "{}" {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let header = if path == "/rest/api/1.0/application-properties" {
                    "X-AUSERNAME: bob\r\n"
                } else {
                    ""
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\n{header}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    let base = if is_dc {
        format!("http://{addr}/rest/api/1.0")
    } else {
        format!("http://{addr}/2.0")
    };
    (base, task)
}

#[tokio::test]
async fn bitbucket_cloud_passes_conformance_with_degraded_capabilities() {
    let (api_url, server) = start_mock_bitbucket(false).await;
    let cfg = ForgeConfig {
        id: ForgeId::new("bb-cloud").expect("valid forge ID"),
        connection: ForgeConnectionConfig {
            kind: ForgeKind::BitbucketCloud,
            host: "bitbucket.org".into(),
            api_url: Some(api_url),
            graphql_url: None,
            connect_timeout_secs: None,
            request_timeout_secs: None,
            git_protocol: GitProtocol::Ssh,
            ssh_port: None,
            ssh_user: None,
            web_base_path: None,
            auth: ForgeAuthConfig {
                basic_username: Some("alice@example.com".into()),
                token: Some("bb-token".into()),
                ..Default::default()
            },
            access: None,
            tls: None,
            ambient_discovery: false,
            login_shell_fallback: false,
        },
        routing: ForgeRouteConfig::default(),
    };
    let forge = BitbucketForge::from_config(&cfg).unwrap();
    let repo = RepoKey::new("bitbucket.org", "my-ws/service").unwrap();

    assert_url_and_identity_contract(&forge, &repo, 5);
    let target = perch_forge::preview::Target::ChangeRequest {
        repo: repo.clone(),
        number: 5,
    };
    assert!(
        matches!(forge.link_preview(&target).await.unwrap(),Some(perch_forge::preview::Preview::PullRequest{number:5, body_excerpt,..}) if body_excerpt=="Cloud body")
    );

    assert_capability_consistency(&forge, &repo).await;
    assert_wrong_kinds_are_invalid_requests(&forge, &repo).await;
    let caps = perch_forge::capabilities(&forge);
    assert!(!caps.contains(ForgeCapabilities::NOTIFICATIONS));
    assert!(!caps.contains(ForgeCapabilities::REACTIONS));
    assert_eq!(
        forge
            .change_ref_spec(5, &"a".repeat(40))
            .unwrap()
            .primary_ref(),
        None
    );

    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 5);
    let pr = forge.fetch_change_request(&subject).await.unwrap();
    let spec = forge.change_ref_for_pull(&subject.repo, &pr).unwrap();
    assert_eq!(spec.source_repo().unwrap().path(), "Other/Service");
    assert_eq!(spec.source_branch(), Some("feat"));
    assert_eq!(pr.head_sha, "0123456789abcdef0123456789abcdef01234567");
    let desc = perch_core::CommentRef {
        subject: subject.clone(),
        kind: perch_core::CommentKind::PullRequestBody,
        id: perch_core::RemoteId::new("bb:pr:5"),
        handle: perch_core::RemoteHandle::new("bb:pr:5"),
        thread: None,
    };
    assert_eq!(
        forge
            .update_change_request(&subject, "Edited body")
            .await
            .unwrap()
            .body,
        "Edited body"
    );
    // A description is edited through its subject, so naming one as a
    // comment is a caller bug.
    assert!(matches!(
        forge.update_comment(&desc, "Edited body").await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
    ));
    // Its reviews are verdicts without a summary comment to edit.
    let mut review = desc.clone();
    review.kind = perch_core::CommentKind::Review;
    assert!(matches!(
        forge.update_comment(&review, "Edited body").await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
    ));
    // Bitbucket has no repository metadata reads to hand out.
    assert!(forge.repositories().is_none());
    let mut malformed = desc.clone();
    malformed.kind = perch_core::CommentKind::Conversation;
    malformed.id = perch_core::RemoteId::new("bb:comment:1/../2");
    malformed.handle = perch_core::RemoteHandle::new("bb:comment:1/../2");
    assert!(matches!(
        forge.delete_comment(&malformed).await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
    ));
    let mismatch = SubjectKey::new(subject.repo.clone(), ItemKind::PullRequest, 6);
    assert!(matches!(
        forge.fetch_change_request(&mismatch).await,
        Err(perch_forge::ForgeError::Decode(_))
    ));
    let state = forge.change_state().expect("Cloud closes pull requests");
    assert_eq!(
        state.features(),
        perch_forge::ChangeStateFeatures {
            close: true,
            reopen: false,
            draft: true,
        }
    );
    assert!(matches!(
        state
            .set_change_state(&subject, ChangeStateAction::Reopen)
            .await,
        Err(perch_forge::ForgeError::Unsupported(_))
    ));
    assert!(forge.thread_resolution().is_some());
    assert!(forge.merges().is_none());
    let forbidden = SubjectKey::new(subject.repo.clone(), ItemKind::PullRequest, 8);
    let states = forge
        .fetch_subject_states(&[mismatch, forbidden, subject.clone(), subject.clone()])
        .await
        .unwrap();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].0, subject);
    let discussion = forge.fetch_discussion(&subject).await.unwrap();
    assert_eq!(discussion.review_comments.len(), 2);
    let reply = discussion
        .review_comments
        .iter()
        .find(|r| r.id == 14)
        .unwrap();
    assert_eq!(
        (reply.in_reply_to_id, reply.path.as_str(), reply.line),
        (Some(13), "main.rs", Some(2))
    );
    assert_eq!(
        forge.git_credential_username().as_deref(),
        Some("x-bitbucket-api-token-auth")
    );
    assert!(forge.change_ref_spec(5, &"a".repeat(64)).is_err());
    let query = perch_forge::BrowseQuery {
        repos: vec![subject.repo.clone()],
        state: Some(perch_forge::FilterState::Open),
        limit: Some(1),
        ..Default::default()
    };
    let next = SubjectKey::new(subject.repo.clone(), ItemKind::PullRequest, 3);
    perch_forge_conformance::assert_browse_pagination(&forge, &query, &[subject.clone(), next])
        .await;
    let finished = forge
        .browse(
            &perch_forge::BrowseQuery {
                repos: query.repos.clone(),
                state: Some(perch_forge::FilterState::ClosedOrMerged),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(finished.hits.len(), 2);
    assert!(finished.hits.iter().any(|hit| hit.merged));
    assert!(finished
        .hits
        .iter()
        .any(|hit| !hit.merged && !hit.is_open()));

    assert!(
        forge
            .fetch_change_overview(&subject)
            .await
            .unwrap()
            .cross_repository
    );
    assert_core_read_contract(&forge, &subject).await;
    server.abort();
}

#[tokio::test]
async fn bitbucket_datacenter_passes_conformance_with_pull_request_refs() {
    let (api_url, server) = start_mock_bitbucket(true).await;
    let cfg = ForgeConfig {
        id: ForgeId::new("bb-dc").expect("valid forge ID"),
        connection: ForgeConnectionConfig {
            kind: ForgeKind::BitbucketDataCenter,
            host: "bitbucket.internal.example".into(),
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
                token: Some("bb-dc-token".into()),
                ..Default::default()
            },
            access: None,
            tls: None,
            ambient_discovery: false,
            login_shell_fallback: false,
        },
        routing: ForgeRouteConfig::default(),
    };
    let forge = BitbucketForge::from_config(&cfg).unwrap();
    let repo = RepoKey::new("bitbucket.internal.example", "PROJ/service").unwrap();

    assert_url_and_identity_contract(&forge, &repo, 9);
    let target = perch_forge::preview::Target::ChangeRequest {
        repo: repo.clone(),
        number: 9,
    };
    assert!(
        matches!(forge.link_preview(&target).await.unwrap(),Some(perch_forge::preview::Preview::PullRequest{number:9, body_excerpt,..}) if body_excerpt=="DC body")
    );

    assert_capability_consistency(&forge, &repo).await;
    assert_wrong_kinds_are_invalid_requests(&forge, &repo).await;
    assert_eq!(
        forge
            .change_ref_spec(9, &"1".repeat(40))
            .unwrap()
            .primary_ref(),
        Some("refs/pull-requests/9/from")
    );

    let subject = SubjectKey::new(repo, ItemKind::PullRequest, 9);
    let query = perch_forge::BrowseQuery {
        repos: vec![subject.repo.clone()],
        state: Some(perch_forge::FilterState::Open),
        limit: Some(1),
        ..Default::default()
    };
    let next = SubjectKey::new(subject.repo.clone(), ItemKind::PullRequest, 8);
    perch_forge_conformance::assert_browse_pagination(&forge, &query, &[subject.clone(), next])
        .await;
    let finished = forge
        .browse(
            &perch_forge::BrowseQuery {
                repos: query.repos.clone(),
                state: Some(perch_forge::FilterState::ClosedOrMerged),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(finished.hits.len(), 2);
    assert!(finished.hits.iter().any(|hit| hit.merged));
    assert!(finished
        .hits
        .iter()
        .any(|hit| !hit.merged && !hit.is_open()));

    assert!(
        forge
            .fetch_change_overview(&subject)
            .await
            .unwrap()
            .cross_repository
    );
    assert_core_read_contract(&forge, &subject).await;
    assert_eq!(
        forge
            .fetch_change_request(&subject)
            .await
            .unwrap()
            .head_repo
            .unwrap()
            .as_str(),
        "bitbucket.internal.example/Fork/Worker"
    );
    let comment = forge
        .create_conversation_comment(&subject, "posted")
        .await
        .unwrap();
    let Some(perch_forge::PostedCommentData::Conversation(row)) = comment.data else {
        panic!("expected comment receipt")
    };
    assert!(!row.viewer_can_update && !row.viewer_can_delete);
    // Data Center lists no comments to build a ref from, so the receipt
    // stands in: Perch neither edits, deletes nor resolves there, and the
    // adapter says so.
    perch_forge_conformance::assert_comment_mutations(&forge, &comment.target).await;
    let features = forge.core_features();
    assert!(!features.edit_description && !features.edit_comments && !features.delete_comments);
    // Editing the description is a feature Data Center lacks, but naming the
    // description as a comment, an issue description, or a comment on an
    // issue, none of which Bitbucket has, is a caller bug, refused as one
    // before the missing feature is, as Cloud refuses it.
    assert!(matches!(
        forge.update_change_request(&subject, "edited").await,
        Err(perch_forge::ForgeError::Unsupported(_))
    ));
    let description = perch_core::CommentRef {
        subject: subject.clone(),
        kind: perch_core::CommentKind::PullRequestBody,
        id: perch_core::RemoteId::new("bb:pr:9"),
        handle: perch_core::RemoteHandle::new("bb:pr:9"),
        thread: None,
    };
    assert!(matches!(
        forge.update_comment(&description, "edited").await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
    ));
    assert!(matches!(
        forge.delete_comment(&description).await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
    ));
    let mut issue_body = description.clone();
    issue_body.kind = perch_core::CommentKind::IssueBody;
    assert!(matches!(
        forge.update_comment(&issue_body, "edited").await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
    ));
    let mut on_issue = comment.target.clone();
    on_issue.subject = SubjectKey::new(subject.repo.clone(), ItemKind::Issue, 9);
    on_issue.thread = None;
    assert!(matches!(
        forge.update_comment(&on_issue, "edited").await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
    ));
    assert!(matches!(
        forge.delete_comment(&on_issue).await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
    ));
    assert!(forge.repositories().is_none());
    // Data Center has no thread resolution or state changes to hand out. The
    // implementation Cloud shares still refuses it on the concrete type
    // before any request: state changes as the all-false features report,
    // and resolution, which has no features to report, as a caller bug.
    assert!(forge.thread_resolution().is_none());
    assert!(forge.change_state().is_none());
    let thread = comment.target.thread.as_ref().unwrap();
    for resolved in [true, false] {
        assert!(matches!(
            ThreadResolutionForge::set_discussion_resolved(&forge, thread, resolved).await,
            Err(perch_forge::ForgeError::InvalidRequest(_))
        ));
    }
    for action in [ChangeStateAction::Close, ChangeStateAction::Reopen] {
        assert!(matches!(
            ChangeStateForge::set_change_state(&forge, &subject, action).await,
            Err(perch_forge::ForgeError::Unsupported(_))
        ));
    }
    assert!(matches!(
        ChangeStateForge::set_change_draft(&forge, &subject, true).await,
        Err(perch_forge::ForgeError::Unsupported(_))
    ));
    let mut corporate = cfg;
    corporate.connection.host = "bb.example:8443".into();
    corporate.connection.ssh_user = Some("vcs".into());
    corporate.connection.web_base_path = Some("/stash".into());
    let forge = BitbucketForge::from_config(&corporate).unwrap();
    let repo = RepoKey::new(&corporate.connection.host, "PROJ/Repo").unwrap();
    assert_url_and_identity_contract(&forge, &repo, 9);
    assert_eq!(
        forge.web_url(&perch_forge::WebUrlTarget::User("bob".into())),
        "https://bb.example:8443/stash/users/bob"
    );
    assert!(!perch_forge::capabilities(&forge)
        .intersects(ForgeCapabilities::THREAD_RESOLUTION | ForgeCapabilities::DRAFT_TOGGLE));
    for (protocol, expected) in [
        (
            GitProtocol::Https,
            "https://bb.example:8443/stash/scm/PROJ/Repo.git",
        ),
        (GitProtocol::Ssh, "ssh://vcs@bb.example:7999/PROJ/Repo.git"),
    ] {
        assert_eq!(forge.clone_url(&repo, protocol), expected);
        assert_eq!(forge.parse_remote_url(expected).as_ref(), Some(&repo));
    }
    server.abort();
}

#[tokio::test]
async fn a_failed_verdict_keeps_confirmed_inline_and_summary_receipts() {
    use perch_core::{CommentKind, Config, Side};
    use perch_forge::{
        DiffAnchor, InlineCommentDraft, PostedCommentData, ReviewSubmission, ReviewVerdict,
    };
    use tokio::io::{AsyncBufReadExt, BufReader};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let base = "/2.0/repositories/our/project/pullrequests/12";
        let steps = [
            (
                "POST",
                "comments",
                "201 Created",
                r#"{"id":18,"created_on":"2026-10-01T10:00:00Z","user":{"nickname":"alice"},"content":{"raw":"draft"},"inline":{"path":"a.rs","to":4}}"#,
            ),
            ("POST", "comments", "201 Created", r#"{"id":19}"#),
            ("GET", "comments/19", "404 Not Found", "{}"),
            ("POST", "approve", "403 Forbidden", "{}"),
        ];
        for (method, path, status, response) in steps {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim(), format!("{method} {base}/{path} HTTP/1.1"));
            let mut len = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).await.unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = n.trim().parse::<usize>().unwrap();
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).await.unwrap();
            if !body.is_empty() {
                let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                if value["content"]["raw"] == "draft" {
                    assert_eq!(
                        value["inline"],
                        serde_json::json!({"path":"a.rs","to":4,"from":3})
                    );
                } else {
                    assert_eq!(value["content"]["raw"], "summary");
                }
            }
            socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).as_bytes()).await.unwrap();
        }
    });
    let config = Config::parse(&format!("[forge.providers.bb]\nkind='bitbucket_cloud'\nhost='bitbucket.org'\napi_url='http://{addr}/2.0'\n[forge.providers.bb.auth]\ntoken='fixture'")).unwrap();
    let forge = BitbucketForge::from_config(&config.forge_by_id("bb").unwrap()).unwrap();
    let key = SubjectKey::new(
        RepoKey::new("bitbucket.org", "our/project").unwrap(),
        ItemKind::PullRequest,
        12,
    );
    let submitted = forge
        .submit_review(
            &key,
            ReviewSubmission {
                commit_sha: "head".into(),
                verdict: ReviewVerdict::Approve,
                body: Some("summary".into()),
                comments: vec![InlineCommentDraft {
                    body: "draft".into(),
                    anchor: DiffAnchor {
                        path: "a.rs".into(),
                        old_path: None,
                        side: Side::Right,
                        start_line: None,
                        line: Some(4),
                        start_side: None,
                        opposite_line: Some(3),
                        start_opposite_line: None,
                        commit_sha: "head".into(),
                        diff_refs: None,
                    },
                }],
            },
        )
        .await
        .unwrap();
    server.await.unwrap();
    assert!(submitted.warning.is_some());
    assert_eq!(submitted.comments.len(), 1);
    let inline = submitted.comments[0].as_ref().unwrap();
    assert_eq!(inline.target.id.as_str(), "bb:comment:18");
    assert_eq!(
        inline.target.thread.as_ref().unwrap().id.as_str(),
        "bb:comment:18"
    );
    assert!(
        matches!(&inline.data,Some(PostedCommentData::Inline(c)) if c.user == "alice" && c.viewer_can_update && c.id==18 && c.line==Some(4))
    );
    let summary = submitted.summary.unwrap();
    assert_eq!(summary.target.id.as_str(), "bb:comment:19");
    assert_eq!(summary.target.kind, CommentKind::Conversation);
    assert_eq!(summary.body, "summary");
    // Neither answer dated the summary, and it is still kept as the row it
    // created, under its own number.
    assert!(
        matches!(&summary.data, Some(PostedCommentData::Conversation(c))
            if c.id == 19
                && c.remote_id.as_ref() == Some(&summary.target.id)
                && c.body == "summary")
    );
}

#[tokio::test]
async fn cloud_viewer_permissions_compare_by_account_id_and_reject_multiline_batches() {
    use perch_core::{Config, Side};
    use perch_forge::{
        DiffAnchor, ForgeError, InlineCommentDraft, ReviewSubmission, ReviewVerdict,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let comment_posts = Arc::new(AtomicUsize::new(0));
    let comment_posts_copy = comment_posts.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let comment_posts = comment_posts_copy.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let method = first_line.split_whitespace().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                let body = if method == "POST" && path.contains("/comments") {
                    comment_posts.fetch_add(1, Ordering::SeqCst);
                    "{}"
                } else if path == "/2.0/user" {
                    r#"{"account_id":"557058:alice-id","uuid":"{11111111-1111-1111-1111-111111111111}","username":"alice","nickname":"alice","display_name":"Alice"}"#
                } else if path == "/2.0/repositories/our/project/pullrequests/7" {
                    r#"{"id":7,"title":"PR","description":"Desc","state":"OPEN","author":{"account_id":"557058:alice-id","nickname":"alice"},"source":{"branch":{"name":"topic"},"commit":{"hash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}}"#
                } else if path == "/2.0/repositories/our/project/pullrequests/8" {
                    r#"{"id":8,"title":"Merged PR","description":"Desc","state":"MERGED","author":{"account_id":"557058:alice-id","nickname":"alice"}}"#
                } else if path
                    == "/2.0/repositories/our/project/pullrequests/7/comments?pagelen=100"
                {
                    r#"{"values":[
                        {"id":1,"user":{"account_id":"557058:alice-id","nickname":"alice"},"content":{"raw":"mine by account_id"}},
                        {"id":2,"user":{"account_id":"557058:other-id","nickname":"alice"},"content":{"raw":"not mine despite nickname"}},
                        {"id":3,"user":{"uuid":"{11111111-1111-1111-1111-111111111111}","nickname":"alice2"},"inline":{"to":5,"path":"a.rs"},"content":{"raw":"mine by uuid"}},
                        {"id":4,"deleted":true,"user":{"account_id":"557058:alice-id","nickname":"alice"},"content":{"raw":"deleted by viewer"}}
                    ]}"#
                } else if path
                    == "/2.0/repositories/our/project/pullrequests/8/comments?pagelen=100"
                {
                    r#"{"values":[]}"#
                } else {
                    "{}"
                };
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });

    let config = Config::parse(&format!(
        "[forge.providers.bb]\nkind='bitbucket_cloud'\nhost='bitbucket.org'\napi_url='http://{addr}/2.0'\n[forge.providers.bb.auth]\ntoken='fixture'"
    ))
    .unwrap();
    let forge = BitbucketForge::from_config(&config.forge_by_id("bb").unwrap()).unwrap();
    let key = SubjectKey::new(
        RepoKey::new("bitbucket.org", "our/project").unwrap(),
        ItemKind::PullRequest,
        7,
    );

    let viewer = forge.viewer().await.unwrap();
    let account = viewer.bitbucket_account.unwrap();
    let pull = forge.fetch_change_request(&key).await.unwrap();
    assert!(account.matches(pull.author_account.as_deref().unwrap()));
    let discussion = forge.fetch_discussion(&key).await.unwrap();
    assert!(
        discussion.viewer_can_update,
        "PR author matching viewer account_id must be editable"
    );
    let own_conv = discussion.comments.iter().find(|c| c.id == 1).unwrap();
    assert!(own_conv.viewer_can_update && own_conv.viewer_can_delete);
    let spoofed_nickname = discussion.comments.iter().find(|c| c.id == 2).unwrap();
    assert!(
        !spoofed_nickname.viewer_can_update && !spoofed_nickname.viewer_can_delete,
        "matching only nickname must never grant edit/delete rights"
    );
    let own_inline = discussion
        .review_comments
        .iter()
        .find(|c| c.id == 3)
        .unwrap();
    assert!(own_inline.viewer_can_update && own_inline.viewer_can_delete);
    let deleted_own = discussion.comments.iter().find(|c| c.id == 4).unwrap();
    assert!(
        !deleted_own.viewer_can_update && !deleted_own.viewer_can_delete,
        "deleted comment must not be marked editable or deletable"
    );

    let merged_key = SubjectKey::new(
        RepoKey::new("bitbucket.org", "our/project").unwrap(),
        ItemKind::PullRequest,
        8,
    );
    let merged_discussion = forge.fetch_discussion(&merged_key).await.unwrap();
    assert!(
        !merged_discussion.viewer_can_update,
        "merged PR description must not be marked editable"
    );

    // Pre-batch validation must reject a multi-line comment before posting any earlier comment.
    let err = forge
        .submit_review(
            &key,
            ReviewSubmission {
                commit_sha: "head".into(),
                verdict: ReviewVerdict::Comment,
                body: None,
                comments: vec![
                    InlineCommentDraft {
                        body: "valid first".into(),
                        anchor: DiffAnchor {
                            path: "a.rs".into(),
                            old_path: None,
                            side: Side::Right,
                            start_line: None,
                            line: Some(4),
                            start_side: None,
                            opposite_line: None,
                            start_opposite_line: None,
                            commit_sha: "head".into(),
                            diff_refs: None,
                        },
                    },
                    InlineCommentDraft {
                        body: "invalid multi-line second".into(),
                        anchor: DiffAnchor {
                            path: "a.rs".into(),
                            old_path: None,
                            side: Side::Right,
                            start_line: Some(1),
                            line: Some(3),
                            start_side: None,
                            opposite_line: None,
                            start_opposite_line: None,
                            commit_sha: "head".into(),
                            diff_refs: None,
                        },
                    },
                ],
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ForgeError::Unsupported(_)), "{err:?}");
    assert_eq!(comment_posts.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn cloud_viewer_failure_is_cached_per_credential_version() {
    use perch_core::Config;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let user_gets = Arc::new(AtomicUsize::new(0));
    let user_gets_copy = user_gets.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let user_gets = user_gets_copy.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                let (status, body) = if path == "/2.0/user" {
                    user_gets.fetch_add(1, Ordering::SeqCst);
                    ("404 Not Found", "{}")
                } else if path == "/2.0/repositories/our/project/pullrequests/7" {
                    (
                        "200 OK",
                        r#"{"id":7,"title":"PR","description":"Desc","state":"OPEN","author":{"account_id":"557058:alice-id"}}"#,
                    )
                } else if path
                    == "/2.0/repositories/our/project/pullrequests/7/comments?pagelen=100"
                {
                    ("200 OK", r#"{"values":[]}"#)
                } else {
                    ("404 Not Found", "{}")
                };
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });

    let config = Config::parse(&format!(
        "[forge.providers.bb]\nkind='bitbucket_cloud'\nhost='bitbucket.org'\napi_url='http://{addr}/2.0'\n[forge.providers.bb.auth]\ntoken='fixture'"
    ))
    .unwrap();
    let forge = BitbucketForge::from_config(&config.forge_by_id("bb").unwrap()).unwrap();
    let key = SubjectKey::new(
        RepoKey::new("bitbucket.org", "our/project").unwrap(),
        ItemKind::PullRequest,
        7,
    );

    let first = forge.fetch_discussion(&key).await.unwrap();
    let second = forge.fetch_discussion(&key).await.unwrap();
    assert!(!first.viewer_can_update && !second.viewer_can_update);
    assert_eq!(
        user_gets.load(Ordering::SeqCst),
        1,
        "failed /user lookup should be cached per credential version"
    );
    server.abort();
}

#[tokio::test]
async fn bitbucket_cloud_and_datacenter_populate_checks_url() {
    use perch_core::{CheckState, Config};

    for is_dc in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sha = "abcdef0123456789abcdef0123456789abcdef01";
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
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
                    let (status, body) = if !is_dc
                        && path
                            == format!(
                                "/2.0/repositories/my-ws/service/commit/{sha}/statuses?pagelen=100"
                            ) {
                        (
                            "200 OK",
                            r#"{"values":[
                                {"key":"stopped","name":"stopped","state":"STOPPED","url":"https://ci.example/cloud/stopped"},
                                {"key":"blank","name":"blank","state":"FAILED","url":"   "},
                                {"key":"lint","name":"lint","state":"SUCCESSFUL","url":"https://ci.example/cloud/lint"},
                                {"key":"test","name":"test","state":"FAILED","url":"https://ci.example/cloud/test"}
                            ]}"#,
                        )
                    } else if is_dc
                        && path == format!("/rest/build-status/1.0/commits/{sha}?limit=100&start=0")
                    {
                        (
                            "200 OK",
                            r#"{"values":[
                                {"key":"build","name":"build","state":"INPROGRESS","url":"https://ci.example/dc/build"}
                            ],"isLastPage":true}"#,
                        )
                    } else if !is_dc
                        && path == "/2.0/repositories/my-ws/service/commit/0000000000000000000000000000000000000000/statuses?pagelen=100"
                    {
                        (
                            "200 OK",
                            r#"{"values":[
                                {"key":"lint","name":"lint","state":"SUCCESSFUL","url":"https://ci.example/cloud/lint"}
                            ]}"#,
                        )
                    } else {
                        ("404 Not Found", "{}")
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });

        let config = if is_dc {
            Config::parse(&format!(
                "[forge.providers.bb]\nkind='bitbucket_data_center'\nhost='bb.internal.example'\napi_url='http://{addr}/rest/api/1.0'\n[forge.providers.bb.auth]\ntoken='fixture'"
            ))
            .unwrap()
        } else {
            Config::parse(&format!(
                "[forge.providers.bb]\nkind='bitbucket_cloud'\nhost='bitbucket.org'\napi_url='http://{addr}/2.0'\n[forge.providers.bb.auth]\ntoken='fixture'"
            ))
            .unwrap()
        };
        let forge = BitbucketForge::from_config(&config.forge_by_id("bb").unwrap()).unwrap();
        assert!(!forge.is_app_avatar_url("https://avatars.githubusercontent.com/in/15368"));
        let key = if is_dc {
            SubjectKey::new(
                RepoKey::new("bb.internal.example", "PROJ/service").unwrap(),
                ItemKind::PullRequest,
                9,
            )
        } else {
            SubjectKey::new(
                RepoKey::new("bitbucket.org", "my-ws/service").unwrap(),
                ItemKind::PullRequest,
                5,
            )
        };
        let checks = forge.ci().unwrap().fetch_checks(&key, sha).await.unwrap();
        if is_dc {
            assert_eq!(checks.state, CheckState::Running);
            assert_eq!(checks.url.as_deref(), Some("https://ci.example/dc/build"));
        } else {
            assert_eq!(
                checks.state,
                CheckState::Failing {
                    workflow: "test".into()
                }
            );
            assert_eq!(checks.url.as_deref(), Some("https://ci.example/cloud/test"));
            let passing = forge
                .ci()
                .unwrap()
                .fetch_checks(&key, "0000000000000000000000000000000000000000")
                .await
                .unwrap();
            assert!(passing.url.is_none());
        }
        server.abort();
    }
}

#[tokio::test]
async fn cloud_satisfies_discussion_write_contract() {
    use perch_core::{Config, Side};
    use perch_forge::DiffAnchor;
    use std::sync::{Arc, Mutex};

    let state = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let next_id = Arc::new(std::sync::atomic::AtomicU64::new(100));
    let state_srv = state.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let state = state_srv.clone();
            let next_id = next_id.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 32768];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let mut lines = req.lines();
                let first = lines.next().unwrap_or("");
                let method = first.split_whitespace().next().unwrap_or("");
                let path = first.split_whitespace().nth(1).unwrap_or("/");
                let body_raw = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let json_body: serde_json::Value =
                    serde_json::from_str(body_raw).unwrap_or(serde_json::Value::Null);
                let resp = if path == "/2.0/user" {
                    r#"{"username":"alice","display_name":"Alice"}"#.to_string()
                } else if path == "/2.0/repositories/our/project/pullrequests/5" {
                    r#"{"id":5,"title":"PR","description":"desc","state":"OPEN","author":{"username":"alice"}}"#.to_string()
                } else if path
                    == "/2.0/repositories/our/project/pullrequests/5/comments?pagelen=100"
                    && method == "GET"
                {
                    let rows = state.lock().unwrap().clone();
                    serde_json::json!({ "values": rows }).to_string()
                } else if method == "GET"
                    && path.starts_with("/2.0/repositories/our/project/pullrequests/5/comments/")
                {
                    let id: u64 = path.rsplit('/').next().unwrap().parse().unwrap();
                    let rows = state.lock().unwrap();
                    rows.iter()
                        .find(|r| r["id"] == id)
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({}))
                        .to_string()
                } else if path == "/2.0/repositories/our/project/pullrequests/5/comments"
                    && method == "POST"
                {
                    let id = next_id.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let mut row = serde_json::json!({
                        "id": id,
                        "created_on": "2026-10-01T10:00:00Z",
                        "user": { "username": "alice" },
                        "content": { "raw": json_body["content"]["raw"] }
                    });
                    if let Some(inline) = json_body.get("inline").filter(|v| !v.is_null()) {
                        row["inline"] = inline.clone();
                    }
                    if let Some(parent) = json_body.get("parent").filter(|v| !v.is_null()) {
                        row["parent"] = parent.clone();
                    }
                    state.lock().unwrap().push(row.clone());
                    row.to_string()
                } else if method == "PUT"
                    && path.starts_with("/2.0/repositories/our/project/pullrequests/5/comments/")
                {
                    let id: u64 = path.rsplit('/').next().unwrap().parse().unwrap();
                    let mut rows = state.lock().unwrap();
                    let row = rows.iter_mut().find(|r| r["id"] == id).unwrap();
                    row["content"]["raw"] = json_body["content"]["raw"].clone();
                    row.clone().to_string()
                } else if method == "DELETE" && path.ends_with("/resolve") {
                    let id: u64 = path.rsplit('/').nth(1).unwrap().parse().unwrap();
                    let mut rows = state.lock().unwrap();
                    let row = rows.iter_mut().find(|r| r["id"] == id).unwrap();
                    assert!(row["resolution"].is_object(), "reopened before resolved");
                    row.as_object_mut().unwrap().remove("resolution");
                    "{}".to_string()
                } else if method == "DELETE"
                    && path.starts_with("/2.0/repositories/our/project/pullrequests/5/comments/")
                {
                    let id: u64 = path.rsplit('/').next().unwrap().parse().unwrap();
                    state.lock().unwrap().retain(|r| r["id"] != id);
                    "{}".to_string()
                } else if method == "POST" && path.ends_with("/resolve") {
                    let id: u64 = path.rsplit('/').nth(1).unwrap().parse().unwrap();
                    let mut rows = state.lock().unwrap();
                    if let Some(row) = rows.iter_mut().find(|r| r["id"] == id) {
                        row["resolution"] = serde_json::json!({"type": "comment_resolution"});
                    }
                    "{}".to_string()
                } else {
                    "{}".to_string()
                };
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                            resp.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    let config = Config::parse(&format!(
        "[forge.providers.bb]\nkind='bitbucket_cloud'\nhost='bitbucket.org'\napi_url='http://{addr}/2.0'\n[forge.providers.bb.auth]\ntoken='fixture'"
    ))
    .unwrap();
    let forge = BitbucketForge::from_config(&config.forge_by_id("bb").unwrap()).unwrap();
    let key = SubjectKey::new(
        RepoKey::new("bitbucket.org", "our/project").unwrap(),
        ItemKind::PullRequest,
        5,
    );
    let anchor = DiffAnchor {
        path: "src/lib.rs".into(),
        old_path: None,
        side: Side::Right,
        start_line: None,
        line: Some(12),
        start_side: None,
        opposite_line: None,
        start_opposite_line: None,
        commit_sha: "head".into(),
        diff_refs: None,
    };
    perch_forge_conformance::assert_discussion_write_contract(&forge, &key, anchor).await;
    task.abort();
}

#[tokio::test]
async fn dc_viewer_resolves_whoami_header_body_and_application_properties_fallback() {
    use perch_core::Config;
    use perch_forge::ForgeError;
    use std::sync::{Arc, Mutex};

    struct Case {
        whoami_header: &'static str,
        whoami_body: &'static str,
        props_header: &'static str,
        expected: Option<&'static str>,
        expect_props_hit: bool,
    }

    let cases = [
        Case {
            whoami_header: "X-AUSERNAME: alice\r\n",
            whoami_body: "",
            props_header: "",
            expected: Some("alice"),
            expect_props_hit: false,
        },
        Case {
            whoami_header: "X-AUSERNAME:   \r\n",
            whoami_body: "carol\n",
            props_header: "",
            expected: Some("carol"),
            expect_props_hit: false,
        },
        Case {
            whoami_header: "",
            whoami_body: "",
            props_header: "X-AUSERNAME: bob\r\n",
            expected: Some("bob"),
            expect_props_hit: true,
        },
        Case {
            whoami_header: "",
            whoami_body: "",
            props_header: "X-AUSERNAME: anonymous\r\n",
            expected: None,
            expect_props_hit: true,
        },
        Case {
            whoami_header: "",
            whoami_body: "",
            props_header: "",
            expected: None,
            expect_props_hit: true,
        },
    ];

    for case in cases {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(Mutex::new(Vec::<String>::new()));
        let hits_srv = hits.clone();
        let whoami_header = case.whoami_header;
        let whoami_body = case.whoami_body;
        let props_header = case.props_header;
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let hits = hits_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_owned();
                    hits.lock().unwrap().push(path.clone());
                    let (header, body) = if path == "/plugins/servlet/applinks/whoami" {
                        (whoami_header, whoami_body)
                    } else if path == "/rest/api/1.0/application-properties" {
                        (props_header, r#"{"version":"9.4.24"}"#)
                    } else {
                        ("", "{}")
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });

        let config = Config::parse(&format!(
            "[forge.providers.dc]\nkind='bitbucket_data_center'\nhost='bb.internal.example'\napi_url='http://{addr}/rest/api/1.0'\n[forge.providers.dc.auth]\ntoken='pat'"
        ))
        .unwrap();
        let forge = BitbucketForge::from_config(&config.forge_by_id("dc").unwrap()).unwrap();
        let result = forge.viewer().await;
        task.abort();

        match case.expected {
            Some(expected) => assert_eq!(result.unwrap().login, expected),
            None => assert!(matches!(result, Err(ForgeError::Decode(_)))),
        }
        let seen = hits.lock().unwrap().clone();
        assert_eq!(
            seen.iter()
                .any(|p| p == "/rest/api/1.0/application-properties"),
            case.expect_props_hit,
            "unexpected requests: {seen:?}"
        );
    }
}
