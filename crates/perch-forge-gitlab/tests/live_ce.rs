//! Run live_ce/seed.py once using a dedicated private fixture account. Export the
//! printed GITLAB_TEST_PROJECT and run cargo test -p perch-forge-gitlab --test
//! live_ce -- --ignored. The conformance tests below only read the project.
use std::{env, fs};

use perch_core::{
    CheckRunState, CheckState, ForgeConfig, ItemKind, RepoKey, ReviewDecision, SubjectKey,
};
use perch_forge::{Conditional, Forge};
use perch_forge_gitlab::GitLabForge;
use serde_json::json;
use url::{Position, Url};

fn fixture() -> (GitLabForge, SubjectKey, SubjectKey) {
    let base = env::var("GITLAB_TEST_URL").expect("set GITLAB_TEST_URL, including any subpath");
    let url = Url::parse(base.trim_end_matches('/')).unwrap();
    let host = &url[Position::BeforeHost..Position::AfterPort];
    let token_path = env::var("GITLAB_TEST_TOKEN_FILE").expect("set a private token file path");
    let token = fs::read_to_string(token_path).expect("read fixture token");
    let config: ForgeConfig = serde_json::from_value(json!({
        "id": "live-gitlab", "kind": "gitlab", "host": host,
        "web_base_path": url.path().trim_end_matches('/'),
        "api_url": format!("{}/api/v4", base.trim_end_matches('/')),
        "auth": {"token": token.trim()}
    }))
    .unwrap();
    let forge = GitLabForge::from_config(&config).expect("initialize GitLab adapter");
    let project = env::var("GITLAB_TEST_PROJECT").expect("set GITLAB_TEST_PROJECT from seed.py");
    let repo = RepoKey::new(host, &project).unwrap();
    (
        forge,
        SubjectKey::new(repo.clone(), ItemKind::PullRequest, 1),
        SubjectKey::new(repo, ItemKind::Issue, 1),
    )
}

#[tokio::test]
#[ignore = "requires a seeded GitLab CE instance"]
async fn reads_private_nested_project_and_both_conversations() {
    let (forge, mr, issue) = fixture();
    perch_forge_conformance::assert_url_and_identity_contract(&forge, &mr.repo, mr.number);
    perch_forge_conformance::assert_core_read_contract(&forge, &mr).await;

    let pull = forge.fetch_change_request(&mr).await.unwrap();
    assert_eq!(pull.head_ref, "perch-feature");
    assert_eq!(pull.base_ref, "main");
    let base = env::var("GITLAB_TEST_URL").unwrap();
    let mut media_url = Url::parse(base.trim_end_matches('/')).unwrap();
    media_url
        .path_segments_mut()
        .unwrap()
        .pop_if_empty()
        .extend([
            "api",
            "v4",
            "projects",
            mr.repo.path(),
            "repository",
            "files",
            "perch.txt",
            "raw",
        ]);
    media_url
        .query_pairs_mut()
        .append_pair("ref", &pull.head_sha);
    assert!(forge.authenticates_media(media_url.as_str()));
    assert_eq!(
        forge.fetch_media(media_url.as_str()).await.unwrap(),
        b"read contract\n"
    );
    let overview = forge.fetch_change_overview(&mr).await.unwrap();
    assert_eq!(overview.head_sha, pull.head_sha);
    if let Ok(reviewer) = env::var("GITLAB_TEST_REVIEWER") {
        assert!(pull.requested_reviewers.iter().any(|r| r.login == reviewer));
    }
    let expected =
        (!pull.requested_reviewers.is_empty()).then_some(ReviewDecision::ReviewRequested);
    assert_eq!(overview.review_decision, expected);

    let row = forge.issues().unwrap().fetch_issue(&issue).await.unwrap();
    assert_eq!(row.repo, issue.repo);
    assert_eq!(row.title, "Perch fixture issue");
    let discussion = forge.fetch_discussion(&mr).await.unwrap();
    assert_eq!(discussion.body, "Merge request conversation");
    assert!(discussion
        .comments
        .iter()
        .any(|c| c.body == "perch MR note 1"));
    let (comments, validator) = match forge
        .fetch_discussion_conditional(&issue, None)
        .await
        .unwrap()
    {
        Conditional::Changed {
            value,
            validator: Some(tag),
        } => (value, tag),
        _ => panic!("expected an initial issue conversation and validator"),
    };
    assert_eq!(comments.body, "Issue conversation");
    for number in 1..=102 {
        let expected = format!("perch issue note {number}");
        assert!(
            comments.comments.iter().any(|c| c.body == expected),
            "missing {expected}"
        );
    }
    assert!(!comments
        .comments
        .iter()
        .any(|c| c.body == "perch MR note 1"));
    assert!(matches!(
        forge
            .fetch_discussion_conditional(&issue, Some(&validator))
            .await
            .unwrap(),
        Conditional::Unchanged
    ));
    let validator = match forge
        .fetch_change_request_conditional(&mr, None)
        .await
        .unwrap()
    {
        Conditional::Changed {
            value,
            validator: Some(tag),
        } => {
            assert_eq!(value.head_sha, pull.head_sha);
            tag
        }
        _ => panic!("expected an initial merge request and validator"),
    };
    assert!(matches!(
        forge
            .fetch_change_request_conditional(&mr, Some(&validator))
            .await
            .unwrap(),
        Conditional::Unchanged
    ));
}

#[tokio::test]
#[ignore = "requires a seeded GitLab CE instance with a completed fixture pipeline"]
async fn filters_pipelines_by_head_and_includes_bridges() {
    let (forge, mr, _) = fixture();
    let pull = forge.fetch_change_request(&mr).await.unwrap();
    let ci = forge.ci().unwrap();
    let checks = ci.fetch_checks(&mr, &pull.head_sha).await.unwrap();
    let bridge = checks
        .runs
        .iter()
        .find(|c| c.name == "perch-bridge")
        .unwrap();
    assert_eq!(bridge.state, CheckRunState::Success);
    assert!(bridge
        .url
        .as_deref()
        .is_some_and(|url| url.contains("/-/pipelines/")));
    let allowed = checks
        .runs
        .iter()
        .find(|c| c.name == "perch-allowed-failure")
        .unwrap();
    assert_eq!(allowed.state, CheckRunState::Neutral);
    assert_eq!(checks.state, CheckState::Passing);
    let tag = match ci.probe_checks(&mr, &pull.head_sha, None).await.unwrap() {
        Conditional::Changed {
            validator: Some(tag),
            ..
        } => tag,
        _ => panic!("expected an initial check probe and validator"),
    };
    assert!(matches!(
        ci.probe_checks(&mr, &pull.head_sha, Some(&tag))
            .await
            .unwrap(),
        Conditional::Unchanged
    ));
    let stale = ci
        .fetch_checks(&mr, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        .await
        .unwrap();
    assert!(stale.runs.is_empty());
    assert_eq!(stale.state, CheckState::Unknown);
}

#[tokio::test]
#[ignore = "requires a seeded GitLab CE instance"]
async fn reads_jobs_beyond_the_first_page() {
    let (forge, first, _) = fixture();
    let paged = SubjectKey::new(first.repo, ItemKind::PullRequest, 2);
    if env::var_os("GITLAB_TEST_REVIEWER_TOKEN_FILE").is_some() {
        let overview = forge.fetch_change_overview(&paged).await.unwrap();
        assert_eq!(
            overview.review_decision,
            Some(ReviewDecision::ChangesRequested)
        );
    }
    let sha = forge.fetch_change_request(&paged).await.unwrap().head_sha;
    let runs = forge
        .ci()
        .unwrap()
        .fetch_checks(&paged, &sha)
        .await
        .unwrap()
        .runs;
    let names: std::collections::HashSet<_> = runs
        .iter()
        .filter(|r| r.name.starts_with("perch-paged "))
        .map(|r| &r.name)
        .collect();
    assert_eq!(names.len(), 101);
}
