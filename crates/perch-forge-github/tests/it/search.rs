//! Issue search against a local server: the query as sent, the page as
//! read, and the search API's own rate-limit window.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use perch_forge_github::{Error, GitHub, ItemKind};

use crate::support::read_path;

fn respond(stream: &mut TcpStream, status: &str, headers: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

const PAGE: &str = r#"{"total_count": 1, "items": [
    {"number": 7, "title": "Fence", "state": "open",
     "user": {"login": "rohan", "avatar_url": ""},
     "updated_at": "2026-09-20T10:00:00Z", "html_url": "https://github.com/a/b/pull/7",
     "repository_url": "https://api.github.com/repos/a/b", "pull_request": {"merged_at": null}}
]}"#;

const ISSUE: &str =
    r#"{"number": 42, "title": "t", "state": "open", "updated_at": "2026-09-16T11:40:00Z"}"#;

/// Searches answer with `PAGE` until `limited`, then with the search
/// limit's 403; the issues endpoint always answers.
fn spawn(limited: usize) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let paths = Arc::new(Mutex::new(Vec::new()));
    let seen = paths.clone();
    std::thread::spawn(move || {
        let mut searches = 0;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Some(path) = read_path(&mut stream) else {
                continue;
            };
            seen.lock().unwrap().push(path.clone());
            if path.starts_with("/search/issues") {
                searches += 1;
                if searches > limited {
                    respond(
                        &mut stream,
                        "403 Forbidden",
                        "X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: 4102444800\r\nX-RateLimit-Resource: search\r\n",
                        r#"{"message":"API rate limit exceeded"}"#,
                    );
                } else {
                    respond(&mut stream, "200 OK", "X-RateLimit-Remaining: 29\r\n", PAGE);
                }
            } else {
                respond(&mut stream, "200 OK", "", ISSUE);
            }
        }
    });
    (format!("http://{addr}"), paths)
}

#[tokio::test]
async fn a_search_sends_its_query_and_reads_the_page() {
    let (base, paths) = spawn(usize::MAX);
    let gh = GitHub::with_base_uri("token", &base).unwrap();

    let page = gh
        .search_issues("is:pr review-requested:@me is:open", 2, 50)
        .await
        .unwrap();

    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].kind, ItemKind::PullRequest);
    assert_eq!(page.hits[0].repo.path(), "a/b");
    assert!(!page.more);
    let path = paths.lock().unwrap()[0].clone();
    assert_eq!(
        path,
        "/search/issues?q=is%3Apr%20review%2Drequested%3A%40me%20is%3Aopen&sort=updated&order=desc&per_page=50&page=2"
    );
}

#[tokio::test]
async fn a_spent_search_window_waits_and_holds_up_nothing_else() {
    let (base, paths) = spawn(0);
    let gh = GitHub::with_base_uri("token", &base).unwrap();

    assert!(matches!(
        gh.search_issues("author:@me", 1, 50).await.unwrap_err(),
        Error::RateLimited { .. }
    ));
    assert!(matches!(
        gh.search_issues("author:@me", 1, 50).await.unwrap_err(),
        Error::RateLimited { .. }
    ));
    assert_eq!(
        paths.lock().unwrap().len(),
        1,
        "the second search waited for the reset"
    );

    gh.fetch_issue(&perch_forge_github::RepoKey::github("a/b").unwrap(), 42)
        .await
        .unwrap();
    assert_eq!(
        paths.lock().unwrap().len(),
        2,
        "the rest of the API goes on"
    );
}

#[tokio::test]
async fn structured_browse_escapes_literals_checks_hosts_and_follows_the_next_link() {
    use perch_core::{ForgeId, RepoKey};
    use perch_forge::{BrowseQuery, BrowseSort, FilterState, Forge};
    use perch_forge_github::GitHubForge;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for expected in [1, 4, 1] {
            let (mut stream, _) = listener.accept().unwrap();
            let path = read_path(&mut stream).unwrap();
            let url = url::Url::parse(&format!("http://{addr}{path}")).unwrap();
            let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
            assert_eq!(params["page"], expected.to_string());
            if params["q"].contains("is:closed") {
                assert!(params["q"].contains("is:unmerged"));
                assert!(
                    params["q"].contains(r#""literal sort:updated-asc repo:evil/other \"quote\"""#)
                );
                assert_eq!(params["sort"], "created");
                assert_eq!(params["order"], "desc");
            } else {
                assert_eq!(params["q"], "archived:false");
            }
            let link = if expected == 1 && params["q"] != "archived:false" {
                "Link: <https://api.github.com/search/issues?page=4>; rel=\"next\"\r\n"
            } else {
                ""
            };
            let payload = if params["q"] == "archived:false" {
                r#"{"total_count":1000,"items":[]}"#
            } else {
                PAGE
            };
            respond(&mut stream, "200 OK", link, payload);
        }
    });
    let gh = GitHubForge::new(
        ForgeId::new("hub").unwrap(),
        "github.com",
        Arc::new(GitHub::with_base_uri("token", &format!("http://{addr}")).unwrap()),
    );
    let mut q = BrowseQuery {
        kind: Some(ItemKind::PullRequest),
        state: Some(FilterState::Closed),
        text: Some(r#"literal sort:updated-asc repo:evil/other "quote""#.into()),
        sort: BrowseSort::CreatedDesc,
        limit: Some(1),
        ..Default::default()
    };
    q.repos.push(RepoKey::new("other.example", "a/b").unwrap());
    assert!(gh.browse(&q, None).await.is_err());
    q.repos.clear();
    for invalid in ["0", "next", "01", "1001"] {
        assert!(gh.browse(&q, Some(invalid)).await.is_err());
    }
    let first = gh.browse(&q, None).await.unwrap();
    assert!(first
        .next_cursor
        .as_ref()
        .is_some_and(|cursor| cursor != "4"));
    assert!(gh
        .browse(&BrowseQuery::default(), first.next_cursor.as_deref())
        .await
        .is_err());
    assert!(gh
        .browse(&q, first.next_cursor.as_deref())
        .await
        .unwrap()
        .next_cursor
        .is_none());
    assert!(gh
        .browse(&BrowseQuery::default(), None)
        .await
        .unwrap()
        .next_cursor
        .is_none());
    server.join().unwrap();
}
