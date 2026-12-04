//! Notification polling and actions against a scripted local HTTP server.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use perch_forge_github::{Error, GitHub};

const OLD_ETAG: &str = "W/\"old\"";
const NEW_ETAG: &str = "W/\"new\"";
const API_VERSION: &str = "2022-11-28";

fn thread_json(id: u32) -> String {
    format!(
        r#"{{
            "id": "{id}",
            "unread": true,
            "reason": "subscribed",
            "updated_at": "2026-09-17T18:00:00Z",
            "last_read_at": null,
            "subject": {{
                "title": "thread {id}",
                "type": "PullRequest",
                "url": "https://api.github.com/repos/a/b/pulls/{id}",
                "latest_comment_url": null
            }},
            "repository": {{
                "full_name": "a/b",
                "owner": {{ "avatar_url": "https://avatars/1" }}
            }}
        }}"#
    )
}

fn list_json(ids: impl IntoIterator<Item = u32>) -> String {
    let items: Vec<String> = ids.into_iter().map(thread_json).collect();
    format!("[{}]", items.join(","))
}

fn threads(ids: impl IntoIterator<Item = u32>) -> Vec<perch_forge_github::Thread> {
    let payloads: Vec<perch_forge_github::wire::model::NotificationPayload> =
        serde_json::from_str(&list_json(ids)).unwrap();
    payloads
        .into_iter()
        .map(|p| p.into_thread(perch_core::GITHUB_COM).unwrap())
        .collect()
}

#[derive(Debug)]
struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, value)| value.as_str())
    }

    fn header_values(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(candidate, _)| candidate == name)
            .map(|(_, value)| value.as_str())
            .collect()
    }
}

struct Response {
    status: &'static str,
    headers: Vec<(String, String)>,
    body: String,
}

impl Response {
    fn new(status: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut start = String::new();
    reader.read_line(&mut start).ok()?;
    let mut start = start.split_whitespace();
    let method = start.next()?.to_string();
    let path = start.next()?.to_string();

    let mut headers = Vec::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "content-length" {
                content_length = value.parse().unwrap_or(0);
            }
            headers.push((name, value));
        }
    }

    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn write_response(stream: &mut TcpStream, response: Response) {
    let extra_headers = response
        .headers
        .into_iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect::<String>();
    let wire = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {length}\r\n\
         {extra_headers}\
         Connection: close\r\n\
         \r\n{body}",
        status = response.status,
        length = response.body.len(),
        body = response.body,
    );
    stream.write_all(wire.as_bytes()).expect("write response");
    stream.flush().expect("flush response");
}

/// Serve exactly the scripted responses. An unexpected extra request sees a
/// closed listener and fails the test through the client call.
fn spawn(responses: Vec<Response>) -> (String, Arc<Mutex<Vec<Request>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();

    std::thread::spawn(move || {
        for response in responses {
            let (mut stream, _) = listener.accept().expect("accept request");
            let request = read_request(&mut stream).expect("read request");
            seen.lock().unwrap().push(request);
            write_response(&mut stream, response);
        }
    });

    (format!("http://{addr}"), requests)
}

#[tokio::test]
async fn an_unconditional_poll_fetches_every_page_and_pins_the_api_version() {
    let responses = vec![
        Response::new("200 OK", list_json(1..=50))
            .header("ETag", NEW_ETAG)
            .header("X-Poll-Interval", "75"),
        Response::new("200 OK", list_json(51..=52)).header("X-Poll-Interval", "120"),
    ];
    let (base, requests) = spawn(responses);
    let gh = GitHub::with_base_uri("token", &base).expect("client");

    let result = gh.list_threads().await.expect("list threads");

    assert!(!result.unchanged);
    assert_eq!(result.threads.len(), 52);
    assert_eq!(result.threads[0].id, "1");
    assert_eq!(result.threads[51].id, "52");
    assert_eq!(result.etag.as_deref(), Some(NEW_ETAG));
    assert_eq!(result.poll_interval, std::time::Duration::from_secs(120));

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].path,
        "/notifications?all=true&participating=false&per_page=50&page=1"
    );
    assert_eq!(
        requests[1].path,
        "/notifications?all=true&participating=false&per_page=50&page=2"
    );
    for request in requests.iter() {
        assert_eq!(request.method, "GET");
        assert_eq!(
            request.header_values("x-github-api-version"),
            vec![API_VERSION]
        );
        assert_eq!(request.header("if-none-match"), None);
        assert_eq!(request.header("if-modified-since"), None);
    }
}

/// GitHub sends a weak tag back strong on a 304. The next poll asks with
/// the one this poll asked with, which is known to match.
#[tokio::test]
async fn a_304_probe_keeps_the_cached_list_and_the_tag_it_asked_with() {
    let responses = vec![Response::new("304 Not Modified", "")
        .header("ETag", "\"old\"")
        .header("X-Poll-Interval", "81")];
    let (base, requests) = spawn(responses);
    let gh = GitHub::with_base_uri("token", &base).expect("client");

    let result = gh
        .list_threads_if_changed(Some(OLD_ETAG))
        .await
        .expect("list threads");

    assert!(result.unchanged);
    assert!(result.threads.is_empty());
    assert_eq!(result.etag.as_deref(), Some(OLD_ETAG));
    assert_eq!(result.poll_interval, std::time::Duration::from_secs(81));

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].header("if-none-match"), Some(OLD_ETAG));
    assert_eq!(requests[0].header("if-modified-since"), None);
}

/// A 200 to the probe is the first page as it stands, not the threads
/// that changed. Short of a page, it is the whole list.
#[tokio::test]
async fn a_changed_probe_short_of_a_page_is_the_whole_list() {
    let responses = vec![Response::new("200 OK", list_json([3]))
        .header("ETag", NEW_ETAG)
        .header("X-Poll-Interval", "90")];
    let (base, requests) = spawn(responses);
    let gh = GitHub::with_base_uri("token", &base).expect("client");

    let result = gh
        .list_threads_if_changed(Some(OLD_ETAG))
        .await
        .expect("list threads");

    assert!(!result.unchanged);
    assert_eq!(
        result
            .threads
            .iter()
            .map(|thread| thread.id.as_str())
            .collect::<Vec<_>>(),
        vec!["3"]
    );
    assert_eq!(result.etag.as_deref(), Some(NEW_ETAG));
    assert_eq!(result.poll_interval, std::time::Duration::from_secs(90));

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "the probe's answer is the list");
    assert_eq!(requests[0].header("if-none-match"), Some(OLD_ETAG));
}

/// The script holds two responses and the listener closes after them, so
/// asking for the first page a second time fails the call.
#[tokio::test]
async fn a_changed_probe_is_the_first_page_and_only_the_rest_is_fetched() {
    let responses = vec![
        Response::new("200 OK", list_json(1..=50))
            .header("ETag", NEW_ETAG)
            .header("X-Poll-Interval", "90"),
        Response::new("200 OK", list_json(51..=53))
            .header("ETag", "W/\"page-two\"")
            .header("X-Poll-Interval", "60"),
    ];
    let (base, requests) = spawn(responses);
    let gh = GitHub::with_base_uri("token", &base).expect("client");

    let result = gh
        .list_threads_if_changed(Some(OLD_ETAG))
        .await
        .expect("list threads");

    assert!(!result.unchanged);
    assert_eq!(
        result
            .threads
            .iter()
            .map(|thread| thread.id.clone())
            .collect::<Vec<_>>(),
        (1..=53).map(|id| id.to_string()).collect::<Vec<_>>(),
        "the whole inbox, in GitHub's order"
    );
    assert_eq!(
        result.etag.as_deref(),
        Some(NEW_ETAG),
        "the first page's tag, which is the one the next probe asks with"
    );
    assert_eq!(
        result.poll_interval,
        std::time::Duration::from_secs(90),
        "the slowest response controls the next allowed poll"
    );

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].path,
        "/notifications?all=true&participating=false&per_page=50&page=1"
    );
    assert_eq!(requests[0].header("if-none-match"), Some(OLD_ETAG));
    assert_eq!(
        requests[1].path,
        "/notifications?all=true&participating=false&per_page=50&page=2"
    );
    assert_eq!(requests[1].header("if-none-match"), None);
}

/// New activity between the two page reads pushes the last thread of page
/// one onto page two. Listed twice it would draw twice, and the cache,
/// which keys its rows by thread, would refuse the whole list.
#[tokio::test]
async fn a_thread_listed_on_two_pages_is_kept_once() {
    let responses = vec![
        Response::new("200 OK", list_json(1..=50)).header("ETag", NEW_ETAG),
        Response::new("200 OK", list_json([50, 51])),
    ];
    let (base, _requests) = spawn(responses);
    let gh = GitHub::with_base_uri("token", &base).expect("client");

    let result = gh.list_threads().await.expect("list threads");

    assert_eq!(
        result
            .threads
            .iter()
            .map(|thread| thread.id.clone())
            .collect::<Vec<_>>(),
        (1..=51).map(|id| id.to_string()).collect::<Vec<_>>(),
        "each thread once, in GitHub's order"
    );
}

#[tokio::test]
async fn notification_actions_use_githubs_exact_methods_paths_and_body() {
    let responses = vec![
        Response::new("205 Reset Content", ""),
        Response::new("204 No Content", ""),
        Response::new("200 OK", r#"{"subscribed":false,"ignored":true}"#),
    ];
    let (base, requests) = spawn(responses);
    let gh = GitHub::with_base_uri("token", &base).expect("client");

    gh.mark_thread_read("41").await.expect("mark read");
    gh.mark_thread_done("42").await.expect("mark done");
    gh.ignore_thread("43").await.expect("ignore thread");

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("PATCH", "/notifications/threads/41")
    );
    assert_eq!(
        (requests[1].method.as_str(), requests[1].path.as_str()),
        ("DELETE", "/notifications/threads/42")
    );
    assert_eq!(
        (requests[2].method.as_str(), requests[2].path.as_str()),
        ("PUT", "/notifications/threads/43/subscription")
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&requests[2].body).unwrap(),
        serde_json::json!({ "ignored": true })
    );
    for request in requests.iter() {
        assert_eq!(
            request.header_values("x-github-api-version"),
            vec![API_VERSION]
        );
    }
}

/// Done reads the thread to learn what it is about to put away, so the
/// answer has to be GitHub's of that moment: a second read is a second
/// request, with nothing for GitHub to answer 304 to.
#[tokio::test]
async fn a_thread_is_read_with_a_plain_get_and_no_validator() {
    let responses = vec![
        Response::new("200 OK", thread_json(42)).header("ETag", OLD_ETAG),
        Response::new("200 OK", thread_json(42)).header("ETag", OLD_ETAG),
    ];
    let (base, requests) = spawn(responses);
    let gh = GitHub::with_base_uri("token", &base).expect("client");

    for _ in 0..2 {
        let thread = gh.fetch_thread("42").await.expect("read thread");
        assert_eq!(thread.id, "42");
        assert!(thread.unread);
        assert_eq!(
            thread.updated_at,
            "2026-09-17T18:00:00Z".parse::<jiff::Timestamp>().unwrap()
        );
        assert_eq!(thread.last_read_at, None);
    }

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert_eq!(
            (request.method.as_str(), request.path.as_str()),
            ("GET", "/notifications/threads/42")
        );
        assert_eq!(request.header("if-none-match"), None);
        assert_eq!(request.header("if-modified-since"), None);
    }
}

#[tokio::test]
async fn idempotent_304_action_responses_are_successful() {
    let responses = vec![
        Response::new("304 Not Modified", ""),
        Response::new("304 Not Modified", ""),
    ];
    let (base, _) = spawn(responses);
    let gh = GitHub::with_base_uri("token", &base).expect("client");

    gh.mark_thread_read("41").await.expect("already read");
    gh.ignore_thread("41").await.expect("already ignored");
}

#[tokio::test]
async fn action_failures_keep_rate_limit_classification() {
    let response = Response::new("403 Forbidden", r#"{"message":"API rate limit exceeded"}"#)
        .header("X-RateLimit-Remaining", "0")
        .header("X-RateLimit-Reset", "1790000000")
        .header("Retry-After", "3600");
    let (base, _) = spawn(vec![response]);
    let gh = GitHub::with_base_uri("token", &base).expect("client");

    assert!(matches!(
        gh.mark_thread_read("41").await,
        Err(Error::RateLimited {
            reset_epoch: Some(1790000000),
            retry_after_secs: Some(3600)
        })
    ));
}

#[tokio::test]
async fn a_successful_last_request_gates_the_next_call_without_sending_it() {
    let reset = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3_600;
    let response = Response::new("205 Reset Content", "")
        .header("X-RateLimit-Remaining", "0")
        .header("X-RateLimit-Reset", &reset.to_string());
    let (base, requests) = spawn(vec![response]);
    let gh = GitHub::with_base_uri("token", &base).expect("client");

    gh.mark_thread_read("41")
        .await
        .expect("the final allowed request succeeds");
    assert!(matches!(
        gh.mark_thread_done("42").await,
        Err(Error::RateLimited {
            reset_epoch: Some(deadline),
            retry_after_secs: None
        }) if deadline == reset as i64
    ));
    assert_eq!(
        requests.lock().unwrap().len(),
        1,
        "the gated call never reached the server"
    );
}

#[tokio::test]
async fn a_non_numeric_thread_id_is_rejected_before_a_request() {
    let gh = GitHub::new("token").expect("client");
    assert!(matches!(
        gh.mark_thread_done("41/../../notifications").await,
        Err(Error::Decode(message)) if message.contains("not numeric")
    ));
    assert!(matches!(
        gh.fetch_thread("41/../../notifications").await,
        Err(Error::Decode(message)) if message.contains("not numeric")
    ));
}

#[tokio::test]
async fn a_look_at_the_subjects_is_one_graphql_query_read_past_what_github_could_not_resolve() {
    // Thread 2 is a subject GitHub no longer has: it answers null with an
    // error beside the rest, which is still read.
    let answer = r#"{
      "data": {
        "r0": {
          "n1": {
            "__typename": "PullRequest",
            "author": { "login": "someone", "avatar_url": "https://avatars/2" },
            "pull_state": "OPEN",
            "is_draft": false,
            "additions": 2799,
            "deletions": 494,
            "review_requests": { "total_count": 1 }
          },
          "n2": null
        }
      },
      "errors": [{ "type": "NOT_FOUND", "message": "Could not resolve to an issue or pull request with the number of 2." }]
    }"#;
    let (base, requests) = spawn(vec![Response::new("200 OK", answer)]);
    let gh = GitHub::with_base_uri("token", &base).expect("client");
    let threads = threads(1..=2);

    let found = gh
        .look_at_subjects(&threads)
        .await
        .expect("look at subjects");

    assert_eq!(found.len(), 1);
    let (id, snapshot) = &found[0];
    assert_eq!(id, "1");
    assert_eq!(snapshot.author_login, "someone");
    assert_eq!(snapshot.author_avatar_url, "https://avatars/2");
    assert_eq!(snapshot.state, perch_forge_github::SubjectState::PrOpen);
    assert_eq!(snapshot.churn, Some((2799, 494)));
    assert!(snapshot.review_requested);
    assert_eq!(snapshot.at, threads[0].updated_at);

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/graphql");
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    let query = body["query"].as_str().unwrap();
    assert!(
        query.contains(r#"r0: repository(owner: "a", name: "b")"#),
        "{query}"
    );
    assert!(
        query.contains("n1: issueOrPullRequest(number: 1)"),
        "{query}"
    );
    assert!(
        query.contains("n2: issueOrPullRequest(number: 2)"),
        "{query}"
    );
}

#[tokio::test]
async fn a_look_with_nothing_to_ask_after_sends_nothing() {
    let (base, requests) = spawn(vec![]);
    let gh = GitHub::with_base_uri("token", &base).expect("client");
    let mut threads = threads(1..=1);
    threads[0].subject.kind = perch_forge_github::SubjectKind::CheckSuite;
    threads[0].subject.url = None;

    let found = gh
        .look_at_subjects(&threads)
        .await
        .expect("look at subjects");

    assert!(found.is_empty());
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_look_github_answers_with_errors_and_no_data_is_an_error() {
    let answer = r#"{ "data": null, "errors": [{ "message": "Something went wrong" }] }"#;
    let (base, _requests) = spawn(vec![Response::new("200 OK", answer)]);
    let gh = GitHub::with_base_uri("token", &base).expect("client");
    let threads = threads(1..=1);

    assert!(matches!(
        gh.look_at_subjects(&threads).await,
        Err(Error::Graphql(message)) if message == "Something went wrong"
    ));
}

#[tokio::test]
async fn enterprise_reads_use_configured_origins_and_qualify_repository_names() {
    use perch_core::{Config, ItemKind, RepoKey, SubjectKey};
    use perch_forge::Forge;
    use perch_forge_github::GitHubForge;

    let pull = r#"{
        "number":7,"title":"Fix CI","state":"open",
        "head":{"ref":"fix","sha":"abc","repo":{"full_name":"reader/fork"}},
        "base":{"ref":"main","sha":"def","repo":{"full_name":"team/service"}}
    }"#;
    let (rest, requests) = spawn(vec![Response::new("200 OK", pull)]);
    let (graph, queries) = spawn(vec![Response::new(
        "200 OK",
        r#"{"data":{"repository":{"id":"repo-node","viewerHasStarred":true}}}"#,
    )]);
    let (cdn, media) = spawn(vec![Response::new("200 OK", "picture")]);
    let config = Config::parse(&format!(
        r#"
        [forge.providers.work]
        kind = "github"
        host = "ghe.example"
        api_url = "{rest}/api/v3"
        graphql_url = "{graph}/proxy/graphql"
        [forge.providers.work.auth]
        token = "work-token"
        [forge.providers.work.access]
        header_name = "x-work-access"
        header_command = ["printf", "workspace"]
    "#
    ))
    .unwrap();
    let forge = GitHubForge::from_config(&config.forge_by_id("work").unwrap()).unwrap();
    let repo = RepoKey::new("ghe.example", "team/service").unwrap();
    let key = SubjectKey::new(repo.clone(), ItemKind::PullRequest, 7);
    let fetched = forge.fetch_change_request(&key).await.unwrap();
    assert_eq!(fetched.repo.as_str(), "ghe.example/team/service");
    assert_eq!(
        fetched.head_repo.as_ref().map(RepoKey::as_str),
        Some("ghe.example/reader/fork")
    );
    assert!(forge.stars().unwrap().is_starred(&repo).await.unwrap());
    assert_eq!(
        forge.fetch_media(&format!("{cdn}/picture")).await.unwrap(),
        b"picture"
    );
    for (requests, path) in [
        (requests, "/api/v3/repos/team/service/pulls/7"),
        (queries, "/proxy/graphql"),
    ] {
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, path);
        assert_eq!(
            requests[0].header("authorization"),
            Some("Bearer work-token")
        );
        assert_eq!(requests[0].header("x-work-access"), Some("workspace"));
    }
    let requests = media.lock().unwrap();
    assert_eq!(requests[0].header("authorization"), None);
    assert_eq!(requests[0].header("x-work-access"), None);
}

#[tokio::test]
async fn a_hosted_github_owner_named_local_is_distinct_from_a_local_only_repository() {
    use perch_core::{Config, ItemKind, RepoKey, SubjectKey};
    use perch_forge::Forge;
    use perch_forge_github::GitHubForge;

    for host in ["github.com", "ghe.example"] {
        let body = r#"{"number":7,"title":"Fix","state":"open","head":{"ref":"fix","sha":"abc","repo":{"full_name":"Local/Fork"}},"base":{"ref":"main","sha":"def","repo":{"full_name":"Local/Notes"}}}"#;
        let (rest, requests) = spawn(vec![Response::new("200 OK", body)]);
        let config = Config::parse(&format!(
            r#"
            [forge.providers.work]
            kind = "github"
            host = "{host}"
            api_url = "{rest}"
            [forge.providers.work.auth]
            token = "test"
        "#
        ))
        .unwrap();
        let forge = GitHubForge::from_config(&config.forge_by_id("work").unwrap()).unwrap();
        let repo = RepoKey::new(host, "Local/Notes").unwrap();
        let pull = forge
            .fetch_change_request(&SubjectKey::new(repo.clone(), ItemKind::PullRequest, 7))
            .await
            .unwrap();
        assert_eq!(pull.repo, repo);
        assert_eq!(
            pull.head_repo,
            Some(RepoKey::new(host, "Local/Fork").unwrap())
        );
        assert_eq!(
            requests.lock().unwrap()[0].path,
            "/repos/Local/Notes/pulls/7"
        );
    }
    let body = r#"{"number":7,"title":"Issue","state":"open","updated_at":"2026-08-01T00:00:00Z"}"#;
    let (rest, requests) = spawn(vec![Response::new("200 OK", body)]);
    let github = GitHub::with_base_uri("test", &rest).unwrap();
    assert!(github
        .fetch_issue(&RepoKey::local("Notes").unwrap(), 7)
        .await
        .is_err());
    let issue = github
        .fetch_issue(&RepoKey::github("local/Notes").unwrap(), 7)
        .await
        .unwrap();
    assert_eq!(issue.repo.as_str(), "github.com/local/Notes");
    assert_eq!(
        requests.lock().unwrap()[0].path,
        "/repos/local/Notes/issues/7"
    );
}

#[tokio::test]
async fn enterprise_notifications_search_timeline_and_history_keep_the_configured_host() {
    use perch_core::{Config, HistorySubject, ItemKind, PullEventKind, RepoKey};
    use perch_forge_github::GitHubForge;

    let (rest, requests) = spawn(vec![
        Response::new("200 OK", list_json([7]).replace("a/b", "Local/Widget")),
        Response::new(
            "200 OK",
            r#"{"total_count":1,"items":[{"number":7,"title":"Fix","updated_at":"2026-09-17T18:00:00Z","repository_url":"https://internal-proxy/api/v3/repos/Local/Widget"}]}"#,
        ),
        Response::new(
            "200 OK",
            r#"[{"event":"cross-referenced","created_at":"2026-09-17T18:00:00Z","source":{"issue":{"number":5,"title":"Upstream","repository":{"full_name":"Team/Widget"}}}}]"#,
        ),
        Response::new(
            "200 OK",
            r#"{"number":7,"title":"Fix","state":"open","updated_at":"2026-09-17T18:00:00Z","repository_url":"https://internal-proxy/api/v3/repos/Renamed/Widget"}"#,
        ),
        Response::new("200 OK", "[]"),
    ]);
    let cfg = Config::parse(&format!(
        r#"
        [forge.providers.work]
        kind = "github"
        host = "ghe.example"
        api_url = "{rest}/api/v3"
        [forge.providers.work.auth]
        token = "work-token"
    "#
    ))
    .unwrap();
    let forge = GitHubForge::from_config(&cfg.forge_by_id("work").unwrap()).unwrap();
    let api = forge.client();
    let thread = api.list_threads().await.unwrap().threads.remove(0);
    assert_eq!(thread.repository.key.as_str(), "ghe.example/Local/Widget");
    let search = api.search_issues("test", 1, 5).await.unwrap();
    assert_eq!(search.hits[0].repo, thread.repository.key);
    let timeline = api
        .fetch_timeline(&thread.repository.key, 7, &[])
        .await
        .unwrap();
    let PullEventKind::CrossReferenced { reference } = &timeline[0].kind else {
        panic!("expected reference")
    };
    assert_eq!(reference.repo.as_str(), "ghe.example/Team/Widget");
    let renamed = RepoKey::new("ghe.example", "Renamed/Widget").unwrap();
    let (archived, _) = api
        .fetch_history_subject(
            &thread.repository.key,
            &renamed,
            HistorySubject {
                kind: ItemKind::Issue,
                number: 7,
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(archived.repo(), &thread.repository.key);
    assert!(requests
        .lock()
        .unwrap()
        .iter()
        .all(|r| r.path.starts_with("/api/v3/")));
}
