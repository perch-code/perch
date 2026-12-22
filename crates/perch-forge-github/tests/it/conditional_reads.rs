//! REST reads ask with the ETag they last saw, and a 304 gives back the
//! body that tag came with.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use perch_forge_github::GitHub;

#[derive(Debug)]
struct Request {
    path: String,
    if_none_match: Option<String>,
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut start = String::new();
    reader.read_line(&mut start).ok()?;
    let path = start.split_whitespace().nth(1)?.to_string();
    let mut if_none_match = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 || line.trim_end().is_empty() {
            break;
        }
        if let Some((name, value)) = line.trim_end().split_once(':') {
            if name.trim().eq_ignore_ascii_case("if-none-match") {
                if_none_match = Some(value.trim().to_string());
            }
        }
    }
    Some(Request {
        path,
        if_none_match,
    })
}

/// A status line, an ETag to send or none, and a body.
type Response = (&'static str, Option<&'static str>, &'static str);

/// Serve exactly the scripted responses, in order.
fn spawn(responses: Vec<Response>) -> (String, Arc<Mutex<Vec<Request>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    std::thread::spawn(move || {
        for (status, etag, body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream).unwrap();
            seen.lock().unwrap().push(request);
            let etag = etag.map(|e| format!("ETag: {e}\r\n")).unwrap_or_default();
            let wire = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{etag}Connection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(wire.as_bytes()).unwrap();
            stream.flush().unwrap();
        }
    });
    (format!("http://{addr}"), requests)
}

const RUNS: &str = r#"{"total_count":1,"workflow_runs":[
  {"id":1,"name":"CI","run_number":7,"status":"in_progress","conclusion":null,
   "head_branch":"main","html_url":"https://github.com/a/b/actions/runs/1",
   "created_at":"2026-09-15T23:25:07Z","updated_at":"2026-09-15T23:45:08Z",
   "actor":{"login":"octo","avatar_url":"https://avatars/1"}}
]}"#;

const RUNS_DONE: &str = r#"{"total_count":1,"workflow_runs":[
  {"id":1,"name":"CI","run_number":7,"status":"completed","conclusion":"success",
   "head_branch":"main","html_url":"https://github.com/a/b/actions/runs/1",
   "created_at":"2026-09-15T23:25:07Z","updated_at":"2026-09-15T23:50:00Z",
   "actor":{"login":"octo","avatar_url":"https://avatars/1"}}
]}"#;

#[tokio::test]
async fn an_unchanged_read_is_answered_from_the_body_its_tag_came_with() {
    let (base, requests) = spawn(vec![
        ("200 OK", Some(r#"W/"one""#), RUNS),
        ("304 Not Modified", None, ""),
        ("200 OK", Some(r#"W/"two""#), RUNS_DONE),
        ("304 Not Modified", None, ""),
    ]);
    let gh = GitHub::with_base_uri("t", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let first = gh.list_recent_workflow_runs(&repo).await.unwrap();
    let second = gh.list_recent_workflow_runs(&repo).await.unwrap();
    assert_eq!(first[0].status, "in_progress");
    assert_eq!(second[0].status, "in_progress");

    let third = gh.list_recent_workflow_runs(&repo).await.unwrap();
    assert_eq!(third[0].status, "completed");
    let fourth = gh.list_recent_workflow_runs(&repo).await.unwrap();
    assert_eq!(fourth[0].conclusion.as_deref(), Some("success"));

    let requests = requests.lock().unwrap();
    let tags: Vec<_> = requests
        .iter()
        .map(|r| r.if_none_match.as_deref())
        .collect();
    assert_eq!(
        tags,
        [
            None,
            Some(r#"W/"one""#),
            Some(r#"W/"one""#),
            Some(r#"W/"two""#)
        ]
    );
}

#[tokio::test]
async fn a_label_change_forgets_both_reads_of_a_pull_request() {
    let issue = r#"{"number":7,"updated_at":"2026-10-01T10:00:00Z","pull_request":{}}"#;
    let pull =
        r#"{"number":7,"created_at":"2026-10-01T10:00:00Z","head":{"sha":"h"},"base":{"sha":"b"}}"#;
    let (base, requests) = spawn(vec![
        ("200 OK", Some(r#""issue""#), issue),
        ("200 OK", Some(r#""pull""#), pull),
        ("200 OK", None, "[]"),
        ("200 OK", None, issue),
        ("200 OK", None, pull),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();
    let mixed = perch_forge_github::RepoKey::github("A/B").unwrap();
    github.subject_kind(&repo, 7).await.unwrap();
    github.fetch_pull_request(&repo, 7).await.unwrap();
    github.change_label(&mixed, 7, "bug", false).await.unwrap();
    github.subject_kind(&repo, 7).await.unwrap();
    github.fetch_pull_request(&repo, 7).await.unwrap();
    let requests = requests.lock().unwrap();
    assert_eq!(requests[3].if_none_match, None);
    assert_eq!(requests[4].if_none_match, None);
}

#[tokio::test]
async fn each_page_of_a_list_asks_with_its_own_tag() {
    let comment = r#"[{"id":5,"body":"hi","created_at":"2026-09-15T23:25:07Z"}]"#;
    let (base, requests) = spawn(vec![
        ("200 OK", Some(r#""c1""#), comment),
        ("304 Not Modified", None, ""),
    ]);
    let gh = GitHub::with_base_uri("t", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    let first = gh.fetch_issue_comments(&repo, 9).await.unwrap();
    let second = gh.fetch_issue_comments(&repo, 9).await.unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(second[0].body, "hi");

    let requests = requests.lock().unwrap();
    assert_eq!(
        requests[1].path,
        "/repos/a/b/issues/9/comments?per_page=100&page=1"
    );
    assert_eq!(requests[1].if_none_match.as_deref(), Some(r#""c1""#));
}

#[tokio::test]
async fn a_read_that_came_without_a_tag_is_asked_for_whole_next_time() {
    let (base, requests) = spawn(vec![("200 OK", None, RUNS), ("200 OK", None, RUNS)]);
    let gh = GitHub::with_base_uri("t", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();

    gh.list_recent_workflow_runs(&repo).await.unwrap();
    gh.list_recent_workflow_runs(&repo).await.unwrap();

    let requests = requests.lock().unwrap();
    assert!(requests.iter().all(|r| r.if_none_match.is_none()));
}

#[tokio::test]
async fn a_truncated_read_is_retried_without_its_etag() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for attempt in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream).unwrap();
            if request.if_none_match.is_some() {
                write!(
                    stream,
                    "HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            } else {
                let body = if attempt == 0 { "{" } else { RUNS };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nETag: \"runs\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    RUNS.len()
                )
                .unwrap();
            }
        }
    });
    let gh = GitHub::with_base_uri("t", &base).unwrap();
    let repo = perch_forge_github::RepoKey::github("a/b").unwrap();
    let first = gh.list_recent_workflow_runs(&repo).await;
    let second = gh.list_recent_workflow_runs(&repo).await;
    server.join().unwrap();
    assert_eq!(second.unwrap()[0].status, "in_progress");
    assert!(matches!(first, Err(perch_forge_github::Error::Network(_))));
}

use perch_core::{ForgeId, ItemKind, RepoKey, SubjectKey, SubjectState};
use perch_forge::{CheckProbe, CiForge, Conditional, Forge};
use perch_forge_github::GitHubForge;

const HEAD: &str = "6b1cb08fc196a267a642d0195f97fc2d2dd31506";

fn enterprise(base: &str) -> GitHubForge {
    GitHubForge::new(
        ForgeId::new("work").unwrap(),
        "ghe.example",
        Arc::new(GitHub::with_base_uri("t", base).unwrap()),
    )
}

fn subject(kind: ItemKind, number: u64) -> SubjectKey {
    SubjectKey::new(
        RepoKey::new("ghe.example", "acme/widget").unwrap(),
        kind,
        number,
    )
}

#[tokio::test]
async fn a_cold_adapter_can_validate_a_persisted_pull_tag() {
    let (base, requests) = spawn(vec![
        (
            "200 OK",
            Some(r#""version""#),
            r#"{"number":7,"head":{"repo":{"full_name":"dev/fork"}},"base":{}}"#,
        ),
        ("304 Not Modified", None, ""),
    ]);
    let key = subject(ItemKind::PullRequest, 7);
    let Conditional::Changed { value, validator } = enterprise(&base)
        .fetch_change_request_conditional(&key, None)
        .await
        .unwrap()
    else {
        panic!("first read must return the pull")
    };
    assert_eq!(value.repo, key.repo);
    assert_eq!(
        value.head_repo,
        Some(RepoKey::new("ghe.example", "dev/fork").unwrap())
    );
    assert_eq!(validator.as_deref(), Some(r#""version""#));
    assert!(matches!(
        enterprise(&base)
            .fetch_change_request_conditional(&key, validator.as_deref())
            .await
            .unwrap(),
        Conditional::Unchanged
    ));
    let requests = requests.lock().unwrap();
    assert_eq!(requests[1].path, "/repos/acme/widget/pulls/7");
    assert_eq!(requests[1].if_none_match, validator);
}

fn checks_page(
    sha: &str,
    context: &str,
    cursor: Option<&str>,
) -> crate::support::graphql::Response {
    crate::support::graphql::Response::ok(serde_json::json!({
        "data": {"repository": {"object": {"__typename":"Commit", "oid":sha, "status_check_rollup":{
            "state":"SUCCESS", "contexts": {"nodes":[{"__typename":"StatusContext","context":context,"state":"SUCCESS"}],
            "page_info": {"has_next_page": cursor.is_some(), "end_cursor": cursor}}
        }}}}
    }).to_string())
}

#[tokio::test]
async fn commit_checks_validate_the_oid_on_every_page() {
    let other = "0000000000000000000000000000000000000000";
    let (base, requests) = crate::support::graphql::spawn(vec![
        checks_page(HEAD, "build", Some("next")),
        checks_page(HEAD, "test", None),
        checks_page(HEAD, "build", Some("next")),
        checks_page(other, "wrong", None),
        crate::support::graphql::Response::ok(
            r#"{"data":{"repository":{"object":{"__typename":"Blob"}}}}"#,
        ),
    ]);
    let forge = enterprise(&base);
    let key = subject(ItemKind::PullRequest, 19);
    let checks = forge.fetch_checks(&key, HEAD).await.unwrap();
    assert_eq!(
        checks
            .runs
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        ["build", "test"]
    );
    assert!(forge.fetch_checks(&key, HEAD).await.is_err());
    assert!(matches!(
        forge.fetch_checks(&key, HEAD).await,
        Err(perch_forge::ForgeError::NotFound(_))
    ));
    assert!(forge.fetch_checks(&key, "refs/heads/main").await.is_err());
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 5);
    for r in requests.iter() {
        assert!(r.body["query"]
            .as_str()
            .unwrap()
            .contains("object(oid: $oid)"));
        assert_eq!(r.body["variables"]["oid"], HEAD);
    }
    assert_eq!(requests[1].body["variables"]["contextsCursor"], "next");
}

#[tokio::test]
async fn a_probe_reuses_both_tags_after_a_mixed_304_and_a_hash_for_truncated_listings() {
    let runs = r#"{"total_count":0,"check_runs":[]}"#;
    let statuses = r#"{"total_count":0,"statuses":[]}"#;
    let full = r#"{"data":{"repository":{"object":{"__typename":"Commit","oid":"6b1cb08fc196a267a642d0195f97fc2d2dd31506","status_check_rollup":{"state":"PENDING","contexts":{"nodes":[]}}}}}}"#;
    let (base, requests) = spawn(vec![
        ("200 OK", Some(r#""r1""#), runs),
        ("200 OK", Some(r#""s1""#), statuses),
        ("304 Not Modified", None, ""),
        ("304 Not Modified", None, ""),
        ("304 Not Modified", None, ""),
        ("200 OK", Some(r#""s2""#), statuses),
        ("304 Not Modified", None, ""),
        ("304 Not Modified", None, ""),
        (
            "200 OK",
            Some(r#""r1""#),
            r#"{"total_count":101,"check_runs":[]}"#,
        ),
        ("200 OK", Some(r#""s2""#), statuses),
        ("200 OK", None, full),
        ("200 OK", None, full),
    ]);
    let forge = enterprise(&base);
    let key = subject(ItemKind::PullRequest, 7);
    let Conditional::Changed {
        value: CheckProbe::States(states),
        validator: Some(tag),
    } = forge.probe_checks(&key, HEAD, None).await.unwrap()
    else {
        panic!("need a complete initial probe")
    };
    assert!(states.is_empty());
    assert!(matches!(
        forge.probe_checks(&key, HEAD, Some(&tag)).await.unwrap(),
        Conditional::Unchanged
    ));
    let Conditional::Changed {
        value: CheckProbe::Incomplete,
        validator: Some(mixed),
    } = forge.probe_checks(&key, HEAD, Some(&tag)).await.unwrap()
    else {
        panic!("both valid listing tags should advance")
    };
    assert!(matches!(
        forge.probe_checks(&key, HEAD, Some(&mixed)).await.unwrap(),
        Conditional::Unchanged
    ));
    let Conditional::Changed {
        value: CheckProbe::Complete(_),
        validator: Some(full_tag),
    } = forge.probe_checks(&key, HEAD, None).await.unwrap()
    else {
        panic!("a truncated page needs the full rollup")
    };
    assert!(matches!(
        forge
            .probe_checks(&key, HEAD, Some(&full_tag))
            .await
            .unwrap(),
        Conditional::Unchanged
    ));
    let requests = requests.lock().unwrap();
    assert_eq!(requests[2].if_none_match.as_deref(), Some(r#""r1""#));
    assert_eq!(requests[3].if_none_match.as_deref(), Some(r#""s1""#));
    assert_eq!(requests[6].if_none_match.as_deref(), Some(r#""r1""#));
    assert_eq!(requests[7].if_none_match.as_deref(), Some(r#""s2""#));
    assert!(requests[..10].iter().all(|r| r.path.contains(HEAD)));
    assert!(requests[10..].iter().all(|r| r.path == "/graphql"));
}

#[tokio::test]
async fn mixed_subject_state_reads_deduplicate_and_match_kind_on_enterprise() {
    let (base, requests) =
        crate::support::graphql::spawn(vec![crate::support::graphql::Response::ok(
            r#"{"data":{"r0":{
        "n7":{"__typename":"PullRequest","pull_state":"MERGED"},
        "n8":{"__typename":"Issue","issue_state":"OPEN"},
        "n9":null}}}"#,
        )]);
    let pr = subject(ItemKind::PullRequest, 7);
    let issue = subject(ItemKind::Issue, 8);
    let keys = [
        pr.clone(),
        issue.clone(),
        subject(ItemKind::Issue, 7),
        pr.clone(),
        subject(ItemKind::Issue, 9),
    ];
    let states = enterprise(&base).fetch_subject_states(&keys).await.unwrap();
    assert_eq!(states.len(), 2);
    assert!(states
        .iter()
        .any(|(key, read)| key == &pr && read.state == SubjectState::PrMerged));
    assert!(states
        .iter()
        .any(|(key, read)| key == &issue && read.state == SubjectState::IssueOpen));
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].body["query"]
            .as_str()
            .unwrap()
            .matches("issueOrPullRequest(number: 7)")
            .count(),
        1
    );
}

fn enterprise_with_token_file(base: &str, token: &std::path::Path) -> GitHubForge {
    let config = perch_core::Config::parse(&format!(
        r#"
        [forge.providers.work]
        host = "ghe.example"
        kind = "github"
        api_url = "{base}"
        [forge.providers.work.auth]
        token_command = ["cat", "{}"]
    "#,
        token.display()
    ))
    .unwrap();
    GitHubForge::from_config(&config.forge_by_id("work").unwrap()).unwrap()
}

#[tokio::test]
async fn rotating_credentials_discards_both_the_callers_and_the_rest_caches_old_tags() {
    let old = r#"{"number":7,"title":"previous account","head":{},"base":{}}"#;
    let new = r#"{"number":7,"title":"current account","head":{},"base":{}}"#;
    let (base, requests) = spawn(vec![
        ("200 OK", Some(r#""old""#), old),
        ("401 Unauthorized", None, "{}"),
        ("200 OK", Some(r#""new""#), new),
        ("200 OK", Some(r#""new""#), new),
        ("304 Not Modified", None, ""),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "first").unwrap();
    let forge = enterprise_with_token_file(&base, &token);
    let key = subject(ItemKind::PullRequest, 7);
    let Conditional::Changed {
        validator: Some(previous),
        ..
    } = forge
        .fetch_change_request_conditional(&key, None)
        .await
        .unwrap()
    else {
        panic!("missing first validator")
    };
    std::fs::write(&token, "second").unwrap();
    let Conditional::Changed {
        value,
        validator: Some(current),
    } = forge
        .fetch_change_request_conditional(&key, Some(&previous))
        .await
        .unwrap()
    else {
        panic!("expected fresh account representation")
    };
    assert_eq!(value.title, "current account");
    assert_eq!(current, r#""new""#);
    assert_eq!(
        forge.fetch_change_request(&key).await.unwrap().title,
        "current account"
    );
    let requests = requests.lock().unwrap();
    let tags: Vec<_> = requests
        .iter()
        .map(|r| r.if_none_match.as_deref())
        .collect();
    assert_eq!(tags, [None, Some(r#""old""#), None, None, Some(r#""new""#)]);
}

#[tokio::test]
async fn an_unending_check_connection_fails_without_a_partial_result() {
    let responses = (1..=100)
        .map(|n| checks_page(HEAD, "build", Some(&n.to_string())))
        .collect();
    let (base, requests) = crate::support::graphql::spawn(responses);
    let result = enterprise(&base)
        .fetch_checks(&subject(ItemKind::PullRequest, 7), HEAD)
        .await;
    assert!(
        matches!(result, Err(perch_forge::ForgeError::Decode(message)) if message.contains("pagination limit"))
    );
    assert_eq!(requests.lock().unwrap().len(), 100);
}

#[tokio::test]
async fn a_probe_cannot_combine_listings_after_a_credential_rotation() {
    let runs = r#"{"total_count":0,"check_runs":[]}"#;
    let statuses = r#"{"total_count":0,"statuses":[]}"#;
    let (base, requests) = spawn(vec![
        ("200 OK", None, r#"{"login":"initial","avatar_url":""}"#),
        ("200 OK", Some(r#""r""#), runs),
        ("401 Unauthorized", None, "{}"),
        ("200 OK", Some(r#""s""#), statuses),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "first").unwrap();
    let forge = enterprise_with_token_file(&base, &token);
    forge.viewer().await.unwrap();
    std::fs::write(&token, "second").unwrap();
    let result = forge
        .probe_checks(&subject(ItemKind::PullRequest, 7), HEAD, None)
        .await;
    assert!(matches!(result, Err(perch_forge::ForgeError::Conflict(_))));
    assert_eq!(requests.lock().unwrap().len(), 4);
}
