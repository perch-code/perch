use crate::support::rest::{spawn, Response};
use perch_forge_github::{Error, GitHub, RepoKey};
use serde_json::json;

#[tokio::test]
async fn the_picker_reads_all_pages_for_triagers_and_skips_read_only_repositories() {
    let page =
        |permission: &str, archived: bool, label: &str, desc: Option<&str>, next: Option<&str>| {
            Response::new(
                "200 OK",
                json!({"data": {"repository": {
                    "viewerPermission": permission,
                    "isArchived": archived,
                    "labels": {
                        "nodes": [null, {"name": label, "color": "aa2233", "description": desc}],
                        "pageInfo": {"hasNextPage": next.is_some(), "endCursor": next}
                    }
                }}})
                .to_string(),
            )
        };
    let (base, requests) = spawn(vec![
        page(
            "TRIAGE",
            false,
            "help wanted",
            Some("  Extra attention is needed  "),
            Some("next"),
        ),
        page("TRIAGE", false, "bug", Some("   "), None),
        page("READ", false, "bug", None, Some("ignored")),
        page("ADMIN", true, "bug", None, None),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = RepoKey::github("a/b").unwrap();
    let labels = github.available_labels(&repo).await.unwrap().unwrap();
    assert_eq!(labels.len(), 2);
    assert_eq!(labels[0].name, "bug");
    assert_eq!(labels[0].description, None);
    assert_eq!(labels[1].name, "help wanted");
    assert_eq!(labels[1].color, "aa2233");
    assert_eq!(
        labels[1].description.as_deref(),
        Some("Extra attention is needed")
    );
    assert_eq!(github.available_labels(&repo).await.unwrap(), None);
    assert_eq!(github.available_labels(&repo).await.unwrap(), None);

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0].path, "/graphql");
    let body: serde_json::Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(
        body["variables"],
        json!({"owner": "a", "name": "b", "cursor": "next"})
    );
}

#[tokio::test]
async fn changes_one_label_at_a_time_and_escapes_the_entire_name_on_delete() {
    let (base, requests) = spawn(vec![
        Response::new(
            "200 OK",
            r#"[{"name":"kept","color":null},{"name":"a/b #1?%","color":"ffff00"}]"#,
        ),
        Response::new("200 OK", r#"[{"name":"kept","color":null}]"#),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = RepoKey::github("a/b").unwrap();
    let name = "a/b #1?%";
    let added = github.change_label(&repo, 7, name, true).await.unwrap();
    assert_eq!(added[1].name, name);
    assert_eq!(added[1].color, "ffff00");
    let kept = github.change_label(&repo, 7, name, false).await.unwrap();
    assert_eq!(kept, added[..1]);
    assert_eq!(kept[0].color, "");
    for invalid in ["", "   ", ".", ".."] {
        for add in [true, false] {
            assert!(matches!(
                github.change_label(&repo, 7, invalid, add).await,
                Err(Error::InvalidRequest(_))
            ));
        }
    }
    let requests = requests.lock().unwrap();
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/repos/a/b/issues/7/labels");
    assert_eq!(requests[0].body, json!({"labels":[name]}).to_string());
    assert_eq!(requests[1].method, "DELETE");
    assert_eq!(
        requests[1].path,
        "/repos/a/b/issues/7/labels/a%2Fb%20%231%3F%25"
    );
    assert!(requests[1].body.is_empty());
}

#[tokio::test]
async fn deleting_a_label_already_removed_on_github_syncs_live_labels_and_still_fails_when_missing()
{
    let (base, requests) = spawn(vec![
        Response::new("404 Not Found", r#"{"message":"Label does not exist"}"#),
        Response::new("200 OK", r#"[{"name":"kept","color":"0075ca"}]"#),
        Response::new("404 Not Found", r#"{"message":"Not Found"}"#),
        Response::new("404 Not Found", r#"{"message":"Not Found"}"#),
    ]);
    let github = GitHub::with_base_uri("token", &base).unwrap();
    let repo = RepoKey::github("a/b").unwrap();
    let synced = github.change_label(&repo, 7, "bug", false).await.unwrap();
    assert_eq!(synced.len(), 1);
    assert_eq!(synced[0].name, "kept");
    assert_eq!(synced[0].color, "0075ca");

    assert!(matches!(
        github.change_label(&repo, 999, "bug", false).await,
        Err(Error::Status { status: 404, .. })
    ));

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0].method, "DELETE");
    assert_eq!(requests[1].method, "GET");
    assert_eq!(requests[1].path, "/repos/a/b/issues/7/labels?per_page=100");
    assert_eq!(requests[3].method, "GET");
    assert_eq!(
        requests[3].path,
        "/repos/a/b/issues/999/labels?per_page=100"
    );
}
