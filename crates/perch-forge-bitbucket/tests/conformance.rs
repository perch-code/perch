//! Conformance tests for both Bitbucket Cloud (REST 2.0) and Bitbucket Data
//! Center (REST 1.0), verifying degraded capabilities (`!NOTIFICATIONS`,
//! `!REACTIONS`, `!STARS`) and distinct ref/URL conventions.

use perch_core::{
    ForgeAuthConfig, ForgeConfig, ForgeConnectionConfig, ForgeId, ForgeKind, ForgeRouteConfig,
    GitProtocol, ItemKind, RepoKey, SubjectKey,
};
use perch_forge::{ChangeStateAction, Forge, ForgeCapabilities};
use perch_forge_bitbucket::BitbucketForge;
use perch_forge_conformance::{
    assert_capability_consistency, assert_core_read_contract, assert_url_and_identity_contract,
    assert_wrong_kinds_are_invalid_requests,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn start_mock_bitbucket(
    is_dc: bool,
) -> (
    String,
    tokio::task::JoinHandle<()>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let received = requests.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let staged = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let resolved = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let listed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            received.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let staged = staged.clone();
            let resolved = resolved.clone();
            let listed = listed.clone();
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
                let discovery;
                let body = if !is_dc {
                    if path == "/2.0/user/workspaces?pagelen=33" {
                        r#"{"values":[{"workspace":{"slug":"my-ws"}}]}"#
                    } else if path == "/2.0/user/workspaces/my-ws/permissions/repositories?pagelen=33" {
                        let values: Vec<_> = (0..33).map(|n| {
                            let slug = if n == 0 { "service".into() } else { format!("hidden-{n}") };
                            serde_json::json!({"repository":{"full_name":format!("my-ws/{slug}")}})
                        }).collect();
                        discovery = serde_json::json!({"values":values}).to_string();
                        &discovery
                    } else if path == "/2.0/workspaces/my-ws/members?pagelen=100" {
                        let values: Vec<_> = (0..100).map(|n| serde_json::json!({
                            "user": {"account_id":format!("id-{n}"),"nickname":format!("member-{n}")}
                        })).collect();
                        discovery = serde_json::json!({"values":values,"next":"?page=2"}).to_string();
                        &discovery
                    } else if path == "/2.0/workspaces/my-ws/members?page=2" {
                        r#"{"values":[{"user":{"account_id":"id-100","nickname":"member-100","display_name":"Later member"}}]}"#
                    } else if path.ends_with("/activity?pagelen=50") { r#"{"values":[]}"# } else if method=="PUT" && path=="/2.0/repositories/my-ws/service/pullrequests/5" {
                        if req.contains(r#""description":"Edited body""#) && req.contains(r#""title":"Bitbucket Cloud PR""#) && req.contains(r#""close_source_branch":true"#) {r#"{"id":5,"description":"Edited body"}"#}else{"{}"}
                    } else if path=="/2.0/repositories/my-ws/service/pullrequests?state=OPEN&sort=-updated_on&pagelen=1" {
                        r#"{"values":[{"id":5,"title":"one","state":"OPEN","updated_on":"2026-10-02T00:00:00Z"}],"next":"?page=2"}"#
                    } else if path == "/2.0/repositories/my-ws/service/pullrequests?state=MERGED&state=DECLINED&state=SUPERSEDED&sort=-updated_on&pagelen=30" {
                        r#"{"values":[{"id":12,"title":"merged","state":"MERGED"},{"id":13,"title":"declined","state":"DECLINED"}]}"#
                    } else if path=="/2.0/repositories/my-ws/service/pullrequests?page=2" {
                        r#"{"values":[{"id":3,"title":"two","state":"OPEN","updated_on":"2026-10-01T00:00:00Z"}]}"#
                    } else if path.starts_with("/2.0/repositories/my-ws/service/diffstat/..") {
                        r#"{"error":"Invalid empty comparison"}"#
                    } else if path.starts_with("/2.0/repositories/my-ws/service/diffstat/") {
                        r#"{"values":[{"lines_added":3,"lines_removed":1},{"lines_added":null,"lines_removed":null}]}"#
                    } else if path == "/2.0/user" {
                        r#"{"username":"alice","display_name":"Alice"}"#
                    } else if path=="/2.0/repositories/my-ws/service/commit/0123456789abcdef0123456789abcdef01234567/statuses?pagelen=100" {
                        r#"{"values":[]}"#
                    } else if path.ends_with("/pullrequests/5") {
                        r#"{"id":5,"title":"Bitbucket Cloud PR","description":"Cloud body","state":"OPEN","close_source_branch":true,"draft":false,"reviewers":[],"author":{"username":"alice"},"source":{"repository":{"full_name":"Other/Service"},"branch":{"name":"feat"},"commit":{"hash":"0123456789ab"}},"destination":{"branch":{"name":"main"},"commit":{"hash":"def456"}}}"#
                    } else if path == "/2.0/repositories/my-ws/service/pullrequests/5/commits?pagelen=100" {
                        r#"{"values":[{"hash":"0123456789abcdef0123456789abcdef01234567"}]}"#
                    } else if path.ends_with("/pullrequests/7") {
                        r#"{"id":7,"title":"Deleted fork","description":"Archived conversation","state":"DECLINED","source":{"repository":null,"branch":{"name":"gone"},"commit":null},"destination":{"branch":{"name":"main"},"commit":{"hash":"abcdef012345"}}}"#
                    } else if path.ends_with("/pullrequests/7/comments?pagelen=100") {
                        r#"{"values":[]}"#
                    } else if path.ends_with("/pullrequests/6") {
                        r#"{"id":6,"source":{"repository":{"full_name":"My-WS/Service"},"branch":{"name":"feature"},"commit":{"hash":"0123456789ab"}}}"#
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
                } else if path=="/rest/api/1.0/projects/PROJ/repos/service/pull-requests?state=OPEN&order=NEWEST&limit=1&start=0" {
                    r#"{"values":[{"id":9,"title":"one","state":"OPEN","updatedDate":2000000}],"isLastPage":false,"nextPageStart":33}"#
                } else if path=="/rest/api/1.0/projects/PROJ/repos/service/pull-requests?state=OPEN&order=NEWEST&limit=1&start=33" {
                    r#"{"values":[{"id":8,"title":"two","state":"OPEN","updatedDate":1000000}],"isLastPage":true}"#
                } else if path == "/rest/api/1.0/projects/PROJ/repos/service/pull-requests?state=MERGED&order=NEWEST&limit=30&start=0" {
                    r#"{"values":[{"id":12,"title":"merged","state":"MERGED"}],"isLastPage":true}"#
                } else if path == "/rest/api/1.0/projects/PROJ/repos/service/pull-requests?state=DECLINED&order=NEWEST&limit=30&start=0" {
                    r#"{"values":[{"id":13,"title":"declined","state":"DECLINED"}],"isLastPage":true}"#
                } else if path == "/rest/api/1.0/projects/PROJ/repos/service" {
                    r#"{"name":"Service Project","slug":"service","project":{"key":"PROJ"}}"#
                } else if path.starts_with("/rest/api/1.0/repos?projectkey=PROJ&permission=REPO_WRITE&name=Service+Project&") {
                    r#"{"isLastPage":true,"values":[{"slug":"service","project":{"key":"PROJ"}}]}"#
                } else if path.ends_with("/pull-requests/91") {
                    r#"{"id":91,"version":1,"fromRef":{"latestCommit":"111aaa111aaa111aaa111aaa111aaa111aaa111a"}}"#
                } else if path.ends_with("/pull-requests/91/review?limit=100&start=0") {
                    if staged.load(std::sync::atomic::Ordering::SeqCst) {
                        r#"{"values":[{"id":111,"state":"PENDING"}],"isLastPage":true}"#
                    } else {
                        r#"{"values":[],"isLastPage":true}"#
                    }
                } else if path == "/rest/api/1.0/repos?limit=32&start=0" {
                    if listed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        r#"{"values":[],"isLastPage":true}"#
                    } else {
                        let values: Vec<_> = (0..32).map(|n| {
                            let slug = if n == 0 { "service".into() } else { format!("hidden-{n}") };
                            serde_json::json!({"project":{"key":"PROJ"},"slug":slug})
                        }).collect();
                        discovery = serde_json::json!({"values": values, "isLastPage":false, "nextPageStart":32}).to_string();
                        &discovery
                    }
                } else if path.contains("/repos/service/commits?until=") {
                    r#"{"values":[{"id":"111aaa111aaa111aaa111aaa111aaa111aaa111a"}]}"#
                } else if path.starts_with("/rest/api/1.0/projects/PROJ/repos/service/browse/existing?") {
                    r#"{"type":"FILE"}"#
                } else if method == "PUT" && (path.ends_with("/browse/existing") || path.ends_with("/browse/new")) {
                    if req.contains("sourceCommitId") == path.ends_with("/existing") {
                        r#"{"id":"222aaa222aaa222aaa222aaa222aaa222aaa222a"}"#
                    } else { "{}" }
                } else if method == "POST" && path.ends_with("/pull-requests/9/merge") && req.contains(r#""version":1"#) {
                    r#"{"id":9,"state":"MERGED","properties":{"mergeCommit":{"id":"222aaa222aaa222aaa222aaa222aaa222aaa222a"}}}"#
                } else if path.contains("/raw/session.html?") || path.contains("/raw/template?") {
                    "<!doctype html><title>Demo</title>"
                } else if path.contains("/repos/service/pull-requests?state=OPEN&filterText=many&order=OLDEST") {
                    let params: std::collections::HashMap<_,_> = url::form_urlencoded::parse(path.split_once('?').unwrap().1.as_bytes()).collect();
                    let start: usize = params["start"].parse().unwrap();
                    let limit: usize = params["limit"].parse().unwrap();
                    let values: Vec<_> = (start..start+limit).map(|n| serde_json::json!({"id":n+1})).collect();
                    discovery = serde_json::json!({"isLastPage":false, "nextPageStart":start+limit, "values":values}).to_string();
                    &discovery
                } else if path.ends_with("/pull-requests/9/comments/121") {
                    let was = resolved.load(std::sync::atomic::Ordering::SeqCst);
                    if method == "GET" {
                        if was { r#"{"id":121,"version":7,"text":"current text","threadResolved":true}"# }
                        else { r#"{"id":121,"version":7,"text":"current text","threadResolved":false}"# }
                    } else if method == "PUT" && !req.contains(r#""text":"#)
                        && req.contains(r#""version":7"#)
                        && req.contains(if was {r#""threadResolved":false"#} else {r#""threadResolved":true"#}) {
                        resolved.store(!was,std::sync::atomic::Ordering::SeqCst);
                        if was {r#"{"id":121,"version":7,"threadResolved":false}"#} else {r#"{"id":121,"version":7,"threadResolved":true}"#}
                    } else { "{}" }
                } else if method == "POST" && path.ends_with("/pull-requests/91/comments") {
                    staged.store(true, std::sync::atomic::Ordering::SeqCst);
                    r#"{"id":111,"version":0,"text":"review summary","createdDate":1800000000000,"state":"PENDING"}"#
                } else if method == "GET" && path.ends_with("/pull-requests/91/comments/111") {
                    r#"{"id":111,"version":1,"text":"review summary","createdDate":1800000000000,"state":"OPEN"}"#
                } else if path == "/rest/api/1.0/application-properties" {
                    r#"{"version":"9.4.24"}"#
                } else if path.starts_with("/rest/api/1.0/users?") {
                    r#"{"values":[],"isLastPage":true}"#
                } else if path == "/plugins/servlet/applinks/whoami" {
                    ""
                } else if path=="/rest/build-status/1.0/commits/111aaa111aaa111aaa111aaa111aaa111aaa111a?limit=100&start=0" {
                    r#"{"values":[],"isLastPage":true}"#
                } else if method=="POST" && path=="/rest/api/1.0/projects/PROJ/repos/service/pull-requests/9/comments" {
                    r#"{"id":17,"version":3,"createdDate":1800000000000,"author":{"slug":"bob"},"text":"posted"}"#
                } else if method=="PUT" && path.ends_with("/comments/17") && req.contains(r#""version":3"#) {
                    r#"{"id":17,"version":4,"createdDate":1800000000000,"text":"contract edit"}"#
                } else if method=="DELETE" && path.ends_with("/comments/17?version=4") {
                    ""
                } else if method=="PUT" && path.ends_with("/pull-requests/9") && req.contains(r#""version":1"#) {
                    r#"{"id":9,"version":2,"description":"edited"}"#
                } else if path.ends_with("/pull-requests/9/merge") {
                    r#"{"canMerge":true,"outcome":"CLEAN","conflicted":false}"#
                } else if path.ends_with("/settings/pull-requests") {
                    r#"{"mergeConfig":{"strategies":[{"id":"no-ff","enabled":true}]}}"#
                } else if path.ends_with("/activities?limit=100&start=0") {
                    r#"{"values":[],"isLastPage":true}"#
                } else if path.ends_with("/pull-requests/9") {
                    r#"{"id":9,"version":1,"title":"Bitbucket DC PR","description":"DC body","state":"OPEN","draft":false,"author":{"user":{"slug":"bob"}},"fromRef":{"displayId":"feat","latestCommit":"111aaa111aaa111aaa111aaa111aaa111aaa111a","repository":{"slug":"Worker","project":{"key":"Fork"}}},"toRef":{"displayId":"main","latestCommit":"222bbb"}}"#
                } else if path == "/rest/api/1.0/projects/PROJ/repos/service/pull-requests?state=ALL&order=NEWEST&limit=10&start=0" {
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
                } else if method == "PUT" && path.ends_with("/pull-requests/91/review?version=1") {
                    "502 Bad Gateway"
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
                let content_type = if path.contains("/raw/session.html?") {
                    "text/html"
                } else if path.contains("/raw/template?") {
                    "text/html\r\nContent-Disposition: attachment; filename=template"
                } else {
                    "application/json"
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\n{header}Content-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{}",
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
    (base, task, requests)
}

#[tokio::test]
async fn bitbucket_cloud_passes_conformance() {
    let (api_url, server, requests) = start_mock_bitbucket(false).await;
    let cfg = ForgeConfig {
        id: ForgeId::new("bb-cloud").expect("valid forge ID"),
        connection: ForgeConnectionConfig {
            kind: ForgeKind::BitbucketCloud,
            host: "bitbucket.org".into(),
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
    assert_eq!((pr.changed_files, pr.additions, pr.deletions), (2, 3, 1));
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
    assert!(forge.repositories().is_some());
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
    let deleted = SubjectKey::new(subject.repo.clone(), ItemKind::PullRequest, 7);
    let (archived, discussion) = forge
        .history()
        .unwrap()
        .fetch_history_subject(
            &deleted.repo,
            &deleted.repo,
            perch_core::HistorySubject {
                kind: deleted.kind,
                number: deleted.number,
            },
        )
        .await
        .unwrap()
        .unwrap();
    let perch_core::ItemSubject::PullRequest(archived) = archived else {
        panic!("expected archived pull request")
    };
    assert!(archived.head_repo.is_none() && archived.head_sha.is_empty());
    assert!(forge.change_ref_for_pull(&deleted.repo, &archived).is_err());
    assert_eq!(discussion.body, "Archived conversation");
    let overview = forge.fetch_change_overview(&deleted).await.unwrap();
    assert!(!overview.may_merge());
    assert_eq!(overview.checks.state, perch_core::CheckState::Unknown);
    let opts = perch_forge::MergeOptions {
        head_sha: "a".repeat(40),
        method: perch_core::MergeMethod::Merge,
        commit_message: None,
        auto_merge: false,
        delete_source_branch: false,
        admin_bypass: false,
    };
    assert!(matches!(
        forge
            .merges()
            .unwrap()
            .merge_change_request(&deleted, opts)
            .await,
        Err(perch_forge::ForgeError::Conflict(_))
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
    assert!(forge.merges().is_some());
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
    assert!(forge.change_ref_spec(5, &"a".repeat(64)).is_ok());
    let query = perch_forge::BrowseQuery {
        repos: vec![subject.repo.clone()],
        state: Some(perch_forge::FilterState::Open),
        limit: Some(1),
        ..Default::default()
    };
    assert!(!forge.browse(&query, None).await.unwrap().discovery_limited);
    let all = perch_forge::BrowseQuery {
        repos: Vec::new(),
        ..query.clone()
    };
    let count = || requests.load(std::sync::atomic::Ordering::SeqCst);
    let before_members = count();
    assert_eq!(
        forge
            .mentionable_users(&subject.repo, "member")
            .await
            .unwrap()
            .len(),
        100
    );
    assert_eq!(count(), before_members + 1);
    assert_eq!(
        forge
            .mentionable_users(&subject.repo, "Later mem")
            .await
            .unwrap()[0]
            .reviewer_id(),
        "id-100"
    );
    assert_eq!(count(), before_members + 2);
    assert_eq!(
        forge
            .mentionable_users(&subject.repo, "Later member")
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        count(),
        before_members + 2,
        "typing should reuse membership pages"
    );
    let before = count();
    let first = forge.browse(&all, None).await.unwrap();
    let after = count();
    assert!(
        after - before >= 32,
        "the first poll must look beyond eight repositories"
    );
    assert_eq!(forge.browse_for_poll(&all, None).await.unwrap(), first);
    assert_eq!(count(), after, "a repeated poll must reuse the PR results");
    assert_eq!(forge.browse(&all, None).await.unwrap(), first);
    assert!(
        count() >= after + 32,
        "an explicit refresh must fetch fresh PR results"
    );
    assert!(first.discovery_limited);
    assert_eq!(first.hits[0].number, 5);
    let second = forge
        .browse(&all, first.next_cursor.as_deref())
        .await
        .unwrap();
    assert!(second.discovery_limited);
    assert_eq!(second.hits[0].number, 3);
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
    let (api_url, server, _) = start_mock_bitbucket(true).await;
    let cfg = ForgeConfig {
        id: ForgeId::new("bb-dc").expect("valid forge ID"),
        connection: ForgeConnectionConfig {
            kind: ForgeKind::BitbucketDataCenter,
            host: "bitbucket.internal.example".into(),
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

    let files = forge.remote_files().unwrap();
    assert!(matches!(
        files.read_file(&repo, "main", "session.html").await,
        Err(perch_forge::ForgeError::AccessExpired { .. })
    ));
    assert_eq!(
        files
            .read_file(&repo, "main", "template")
            .await
            .unwrap()
            .as_deref(),
        Some("<!doctype html><title>Demo</title>")
    );
    let large_search = perch_forge::BrowseQuery {
        repos: vec![repo.clone()],
        state: Some(perch_forge::FilterState::Open),
        text: Some("many".into()),
        sort: perch_forge::BrowseSort::CreatedAsc,
        ..Default::default()
    };
    assert!(
        matches!(forge.browse(&large_search, None).await, Err(perch_forge::ForgeError::InvalidRequest(message)) if message.contains("sort by last activity"))
    );
    assert_url_and_identity_contract(&forge, &repo, 9);
    let receipt = forge
        .submit_review(
            &SubjectKey::new(repo.clone(), ItemKind::PullRequest, 91),
            perch_forge::ReviewSubmission {
                verdict: perch_forge::ReviewVerdict::Comment,
                body: Some("review summary".into()),
                commit_sha: String::new(),
                comments: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert!(receipt.warning.is_some());
    assert_eq!(
        receipt.summary.unwrap().target.handle.as_str(),
        "bb:comment:111@1"
    );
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
    let files = forge.remote_files().unwrap();
    let head = "111aaa111aaa111aaa111aaa111aaa111aaa111a";
    for path in ["new", "existing"] {
        let sha = files
            .commit_file(
                &subject.repo,
                "feature",
                head,
                path,
                "content",
                "test commit",
            )
            .await
            .unwrap();
        assert_ne!(sha, head);
    }
    let thread = perch_core::ThreadRef {
        subject: subject.clone(),
        id: perch_core::RemoteId::new("bb:comment:121"),
        handle: perch_core::RemoteHandle::new("bb:comment:121@0"),
    };
    for resolved in [true, false] {
        assert_eq!(
            forge
                .thread_resolution()
                .unwrap()
                .set_discussion_resolved(&thread, resolved)
                .await
                .unwrap(),
            resolved
        );
    }
    let options = perch_forge::MergeOptions {
        head_sha: head.into(),
        method: perch_core::MergeMethod::Merge,
        commit_message: None,
        auto_merge: false,
        delete_source_branch: false,
        admin_bypass: false,
    };
    let merge = forge.merges().unwrap();
    assert!(matches!(
        merge
            .merge_change_request(
                &subject,
                perch_forge::MergeOptions {
                    head_sha: "0".repeat(40),
                    ..options.clone()
                }
            )
            .await,
        Err(perch_forge::ForgeError::Conflict(_))
    ));
    assert!(
        merge
            .merge_change_request(&subject, options)
            .await
            .unwrap()
            .merged
    );
    // The repository list changes after discovery. A missing sibling must not interrupt either page.
    let all = perch_forge::BrowseQuery {
        state: Some(perch_forge::FilterState::Open),
        limit: Some(1),
        ..Default::default()
    };
    let first = forge.browse(&all, None).await.unwrap();
    assert_eq!(first.hits[0].number, 9);
    assert!(first.discovery_limited);
    let cursor = first.next_cursor.expect("second page");
    let second = forge.browse(&all, Some(&cursor)).await.unwrap();
    assert!(second.discovery_limited);
    assert_eq!(second.hits[0].number, 8);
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
    assert!(row.viewer_can_update && row.viewer_can_delete);
    assert_eq!(row.handle.as_ref().unwrap().as_str(), "bb:comment:17@3");
    perch_forge_conformance::assert_comment_mutations(&forge, &comment.target).await;
    let features = forge.core_features();
    assert!(features.edit_description && features.edit_comments && features.delete_comments);
    assert_eq!(
        forge
            .update_change_request(&subject, "edited")
            .await
            .unwrap()
            .body,
        "edited"
    );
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
    assert!(forge.repositories().is_some());
    assert!(forge.thread_resolution().is_some());
    assert!(forge.change_state().is_some());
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
    assert!(perch_forge::capabilities(&forge)
        .contains(ForgeCapabilities::THREAD_RESOLUTION | ForgeCapabilities::DRAFT_TOGGLE));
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
async fn cloud_viewer_permissions_compare_by_account_id_and_submit_multiline_comments() {
    use perch_core::{Config, Side};
    use perch_forge::{DiffAnchor, InlineCommentDraft, ReviewSubmission, ReviewVerdict};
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
                let body = if path.ends_with("/activity?pagelen=50") {
                    r#"{"values":[]}"#
                } else if method == "POST" && path.contains("/comments") {
                    let i = comment_posts.fetch_add(1, Ordering::SeqCst);
                    if i == 1 {
                        assert!(req.contains(r#""start_to":1"#));
                    }
                    r#"{"id":15,"created_on":"2026-01-01T00:00:00Z"}"#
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

    let review = forge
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
                        body: "multi-line second".into(),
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
        .unwrap();
    assert!(review.warning.is_none());
    assert_eq!(comment_posts.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn cloud_viewer_retries_transient_failures_and_caches_missing_accounts() {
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
                let (status, body) = if path.ends_with("/activity?pagelen=50") {
                    ("200 OK", r#"{"values":[]}"#)
                } else if path == "/2.0/user" {
                    if user_gets.fetch_add(1, Ordering::SeqCst) == 0 {
                        ("401 Unauthorized", "{}")
                    } else {
                        ("404 Not Found", "{}")
                    }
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
    let third = forge.fetch_discussion(&key).await.unwrap();
    assert!(!first.viewer_can_update && !second.viewer_can_update && !third.viewer_can_update);
    assert_eq!(user_gets.load(Ordering::SeqCst), 2);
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
                let resp = if path.ends_with("/activity?pagelen=50") {
                    r#"{"values":[]}"#.to_string()
                } else if path == "/2.0/user" {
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
            whoami_header: "X-AUSERNAME: jane.doe%40corp.example\r\n",
            whoami_body: "",
            props_header: "",
            expected: Some("jane.doe_corp.example"),
            expect_props_hit: false,
        },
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
                    let (status_line, header, body) = if path == "/plugins/servlet/applinks/whoami"
                    {
                        ("200 OK", whoami_header, whoami_body)
                    } else if path == "/rest/api/1.0/application-properties" {
                        ("200 OK", props_header, r#"{"version":"9.4.24"}"#)
                    } else if path.starts_with("/rest/api/1.0/users?filter=jane.doe%40corp.example")
                    {
                        (
                            "200 OK",
                            "",
                            r#"{"values":[{"name":"jane.doe@corp.example","slug":"jane.doe_corp.example","avatarUrl":"/users/jane/avatar.png"}],"isLastPage":true}"#,
                        )
                    } else if path.starts_with("/rest/api/1.0/users?") {
                        ("200 OK", "", r#"{"values":[],"isLastPage":true}"#)
                    } else {
                        ("404 Not Found", "", "{}")
                    };
                    let resp = format!(
                        "HTTP/1.1 {status_line}\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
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

#[tokio::test]
async fn dc_overview_reads_repository_and_pull_request_auto_merge_state() {
    use perch_core::Config;
    for (repo_enabled, pr_queued, expected_allowed, expected_enabled) in [
        (false, false, Some(false), false),
        (true, false, Some(true), false),
        (true, true, Some(true), true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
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
                        .unwrap_or("/");
                    let (status, body) = match path {
                        "/rest/api/1.0/application-properties" => {
                            ("200 OK", r#"{"version":"9.4.24"}"#.to_string())
                        }
                        "/rest/api/1.0/projects/PROJ/repos/service/pull-requests/9" => (
                            "200 OK",
                            r#"{"id":9,"version":1,"title":"DC PR","state":"OPEN","draft":false,"author":{"user":{"slug":"bob"}},"fromRef":{"displayId":"feat","latestCommit":"111aaa111aaa111aaa111aaa111aaa111aaa111a"},"toRef":{"displayId":"main","latestCommit":"222bbb"}}"#.to_string(),
                        ),
                        "/rest/api/1.0/projects/PROJ/repos/service/pull-requests/9/merge" => (
                            "200 OK",
                            r#"{"canMerge":false,"outcome":"CLEAN","conflicted":false}"#.to_string(),
                        ),
                        "/rest/api/1.0/projects/PROJ/repos/service/settings/pull-requests" => (
                            "200 OK",
                            r#"{"mergeConfig":{"strategies":[{"id":"no-ff","enabled":true}]}}"#.to_string(),
                        ),
                        "/rest/api/1.0/projects/PROJ/repos/service/settings/auto-merge" => (
                            "200 OK",
                            format!(r#"{{"enabled":{repo_enabled}}}"#),
                        ),
                        "/rest/api/1.0/projects/PROJ/repos/service/pull-requests/9/auto-merge"
                            if pr_queued =>
                        {
                            ("200 OK", r#"{"id":1}"#.to_string())
                        }
                        "/rest/build-status/1.0/commits/111aaa111aaa111aaa111aaa111aaa111aaa111a?limit=100&start=0" => {
                            ("200 OK", r#"{"values":[],"isLastPage":true}"#.to_string())
                        }
                        "/rest/api/1.0/projects/PROJ/repos/service" => (
                            "200 OK",
                            r#"{"slug":"service","name":"service","project":{"key":"PROJ"}}"#
                                .to_string(),
                        ),
                        p if p.starts_with("/rest/api/1.0/repos?") => (
                            "200 OK",
                            r#"{"values":[{"slug":"service","project":{"key":"PROJ"}}],"isLastPage":true}"#
                                .to_string(),
                        ),
                        _ => ("404 Not Found", "{}".to_string()),
                    };
                    let header = if path == "/rest/api/1.0/application-properties" {
                        "X-AUSERNAME: bob\r\n"
                    } else {
                        ""
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
        let _ = forge.viewer().await;
        let subject = SubjectKey::new(
            RepoKey::new("bb.internal.example", "PROJ/service").unwrap(),
            ItemKind::PullRequest,
            9,
        );
        let overview = forge.fetch_change_overview(&subject).await.unwrap();
        task.abort();

        assert_eq!(overview.merge_state, perch_core::MergeState::Blocked);
        assert_eq!(overview.auto_merge_allowed, expected_allowed);
        assert_eq!(overview.auto_merge_enabled, expected_enabled);
    }
}
