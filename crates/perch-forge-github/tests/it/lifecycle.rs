use crate::support::rest::{self, Response};
use perch_core::{ForgeId, ItemKind, MergeMethod, RepoKey, SubjectKey};
use perch_forge::{Forge, ForgeError, MergeForge, MergeOptions};
use perch_forge_github::{GitHub, GitHubForge};
use serde_json::{json, Value};
use std::{cell::RefCell, sync::Arc};

const HEAD: &str = "1111111111111111111111111111111111111111";
const MERGE: &str = "2222222222222222222222222222222222222222";

fn fixture(base: &str) -> (GitHubForge, SubjectKey) {
    let forge = GitHubForge::new(
        ForgeId::new("work").unwrap(),
        "ghe.example",
        Arc::new(GitHub::with_base_uri("fixture", base).unwrap()),
    );
    let key = SubjectKey::new(
        RepoKey::new("ghe.example", "octo/perch").unwrap(),
        ItemKind::PullRequest,
        9,
    );
    (forge, key)
}
fn options() -> MergeOptions {
    MergeOptions {
        head_sha: HEAD.into(),
        method: MergeMethod::Squash,
        commit_message: None,
        auto_merge: false,
        admin_bypass: false,
        delete_source_branch: false,
    }
}

#[tokio::test]
async fn description_reviewer_state_and_merge_follow_the_enterprise_subject() {
    let pull = RefCell::new(
        json!({"number":9,"body":"old","state":"open","requested_reviewers":[{"login":"previous"}],"requested_teams":[{"slug":"reviewers"}],
        "base":{"sha":HEAD,"ref":"main","repo":{"full_name":"octo/perch"}},"head":{"sha":HEAD,"ref":"feature","repo":{"full_name":"octo/perch"}}}),
    );
    let base = rest::route(move |req| {
        let body: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
        let mut pull = pull.borrow_mut();
        let (status, value) = match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/octo/perch/pulls/9") => ("200 OK", pull.clone()),
            ("PATCH", "/repos/octo/perch/pulls/9") => {
                if let Some(state) = body.get("state") {
                    pull["state"] = state.clone();
                } else {
                    assert_eq!(body, json!({"body":"amended description"}));
                    pull["body"] = body["body"].clone();
                }
                ("200 OK", pull.clone())
            }
            ("DELETE", "/repos/octo/perch/pulls/9/requested_reviewers") => {
                let current = pull["requested_reviewers"][0]["login"].clone();
                assert_eq!(body, json!({"reviewers":[current]}));
                pull["requested_reviewers"] = json!([]);
                ("200 OK", pull.clone())
            }
            ("POST", "/repos/octo/perch/pulls/9/requested_reviewers") => {
                assert_eq!(body, json!({"reviewers":["octocat"]}));
                pull["requested_reviewers"] = json!([{"login":"octocat"}]);
                ("201 Created", pull.clone())
            }
            ("PATCH", "/repos/octo/perch/issues/9") => {
                assert_eq!(body, json!({"body":""}));
                ("200 OK", json!({"number":9,"body":null}))
            }
            ("POST", "/graphql") => {
                let data = super::pull_merge::OVERVIEW
                    .replace("abc123", HEAD)
                    .replace(r#""BLOCKED""#, r#""CLEAN""#);
                ("200 OK", serde_json::from_str(&data).unwrap())
            }
            ("PUT", "/repos/octo/perch/pulls/9/merge") => {
                assert_eq!(body, json!({"merge_method":"squash","sha":HEAD}));
                (
                    "200 OK",
                    json!({"merged":true,"sha":MERGE,"message":"Merged"}),
                )
            }
            other => panic!("unexpected lifecycle request: {other:?}"),
        };
        Response::new(status, value.to_string())
    });
    let (forge, key) = fixture(&base);
    perch_forge_conformance::assert_change_lifecycle(
        &forge,
        &key,
        "amended description",
        "octocat",
    )
    .await;
    let issue = SubjectKey::new(key.repo.clone(), ItemKind::Issue, key.number);
    assert_eq!(
        forge
            .issues()
            .unwrap()
            .update_issue(&issue, "")
            .await
            .unwrap()
            .body,
        ""
    );
    assert!(forge
        .update_change_request(&issue, "wrong subject")
        .await
        .is_err());
    let merged = perch_forge_conformance::assert_merge_contract(&forge, &key, options()).await;
    assert_eq!(merged.sha.as_deref(), Some(MERGE));
}

#[tokio::test]
async fn auto_merge_uses_the_reviewed_oid_and_distinguishes_queued_from_merged() {
    let (base, seen) = rest::spawn(vec![
        Response::new(
            "200 OK",
            r#"{"data":{"repository":{"pullRequest":{"id":"PR_9"}}}}"#,
        ),
        Response::new(
            "200 OK",
            r#"{"data":{"enablePullRequestAutoMerge":{"pullRequest":{"id":"PR_9","merged":false,"autoMergeRequest":{"enabledAt":"2026-09-01T10:00:00Z"}}}}}"#,
        ),
    ]);
    let (forge, key) = fixture(&base);
    let mut opts = options();
    opts.auto_merge = true;
    opts.commit_message = Some(perch_core::CommitMessage {
        title: "Summary".into(),
        body: "Details".into(),
    });
    let queued = forge
        .merge_change_request(&key, opts.clone())
        .await
        .unwrap();
    assert!(!queued.merged && queued.sha.is_none());
    assert!(queued.message.contains("Auto-merge"));
    // Perch offers neither, so each is a caller bug rather than a missing
    // feature.
    opts.admin_bypass = true;
    assert!(matches!(
        forge.merge_change_request(&key, opts.clone()).await,
        Err(ForgeError::InvalidRequest(_))
    ));
    opts.admin_bypass = false;
    opts.delete_source_branch = true;
    assert!(matches!(
        forge.merge_change_request(&key, opts).await,
        Err(ForgeError::InvalidRequest(_))
    ));
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests
        .iter()
        .all(|r| r.path == "/graphql" && r.method == "POST"));
    let data: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(
        data["variables"]["input"],
        json!({"pullRequestId":"PR_9","expectedHeadOid":HEAD,"mergeMethod":"SQUASH","commitHeadline":"Summary","commitBody":"Details"})
    );
}

#[tokio::test]
async fn admin_merge_requires_a_current_grant_on_the_confirmed_head() {
    let overview = super::pull_merge::OVERVIEW.replace("abc123", HEAD);
    let denied = overview.replace(
        r#""viewer_can_merge_as_admin": true"#,
        r#""viewer_can_merge_as_admin": false"#,
    );
    let (base, seen) = rest::spawn(vec![
        Response::new("200 OK", overview.clone()),
        Response::new("200 OK", denied),
        Response::new("200 OK", overview.replace(HEAD, MERGE)),
        Response::new("200 OK", overview),
        Response::new(
            "200 OK",
            json!({"merged":true,"sha":MERGE,"message":"Merged"}).to_string(),
        ),
    ]);
    let (forge, key) = fixture(&base);
    let mut opts = options();
    assert!(matches!(
        forge.merge_change_request(&key, opts.clone()).await,
        Err(ForgeError::Forbidden(_))
    ));
    opts.admin_bypass = true;
    assert!(matches!(
        forge.merge_change_request(&key, opts.clone()).await,
        Err(ForgeError::Forbidden(_))
    ));
    assert!(matches!(
        forge.merge_change_request(&key, opts.clone()).await,
        Err(ForgeError::Conflict(_))
    ));
    let merged = forge.merge_change_request(&key, opts).await.unwrap();
    assert_eq!(merged.sha.as_deref(), Some(MERGE));
    let requests = seen.lock().unwrap();
    assert_eq!(
        requests.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        [
            "/graphql",
            "/graphql",
            "/graphql",
            "/graphql",
            "/repos/octo/perch/pulls/9/merge"
        ]
    );
}

#[test]
fn enterprise_clone_urls_round_trip_the_mount_and_independent_ssh_port() {
    use perch_core::{Config, GitProtocol};
    let config = Config::parse(
        r#"
        [forge.providers.work]
        kind = "github"
        host = "ghe.example:8443"
        web_base_path = "/engineering"
        ssh_port = 2222
        ssh_user = "vcs"
        [forge.providers.work.auth]
        token = "fixture"
    "#,
    )
    .unwrap();
    let forge = GitHubForge::from_config(&config.forge_by_id("work").unwrap()).unwrap();
    assert!(forge.authenticates_media("https://ghe.example:8443/engineering/media/1"));
    assert!(!forge.authenticates_media("https://ghe.example:8443/another-app/media/1"));
    let repo = RepoKey::new("ghe.example:8443", "Octo/Example").unwrap();
    for (protocol, expected) in [
        (
            GitProtocol::Ssh,
            "ssh://vcs@ghe.example:2222/Octo/Example.git",
        ),
        (
            GitProtocol::Https,
            "https://ghe.example:8443/engineering/Octo/Example.git",
        ),
    ] {
        assert_eq!(forge.clone_url(&repo, protocol), expected);
        assert_eq!(forge.parse_remote_url(expected), Some(repo.clone()));
    }
    assert!(forge
        .parse_remote_url("ssh://vcs@ghe.example:8443/Octo/Example.git")
        .is_none());
    assert!(forge
        .parse_remote_url("https://ghe.example:8443/Octo/Example.git")
        .is_none());
    let key = SubjectKey::new(repo, ItemKind::PullRequest, 9);
    assert_eq!(
        forge
            .parse_web_url(&forge.web_url(&perch_forge::WebUrlTarget::Subject(key.clone())))
            .unwrap()
            .subject,
        key
    );
    // A link's fragment names a comment as the adapter's reads name it.
    let comment = |fragment: &str| {
        forge
            .parse_web_url(&format!(
                "https://ghe.example:8443/engineering/Octo/Example/pull/9#{fragment}"
            ))
            .unwrap()
            .comment_id
    };
    assert_eq!(
        comment("issuecomment-99"),
        Some(perch_core::RemoteId::new("gh:ic:99"))
    );
    assert_eq!(
        comment("discussion_r77"),
        Some(perch_core::RemoteId::new("gh:rc:77"))
    );
    assert_eq!(comment("discussion_r0"), None);
    assert_eq!(comment("L12"), None);
}
