//! Run live_ce/seed.py once using a dedicated private fixture account. Export the
//! printed GITLAB_TEST_PROJECT and run cargo test -p perch-forge-gitlab --test
//! live_ce -- --ignored. Run live_ce/seed_review.py for the separate write subjects.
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
    let existing_thread = discussion
        .comments
        .iter()
        .find(|c| c.body == "perch MR note 1")
        .unwrap();
    assert!(discussion.comment_refs[&existing_thread.node_id]
        .discussion
        .is_some());
    assert!(discussion
        .review_threads
        .iter()
        .any(|thread| thread.root_comment_id == existing_thread.id));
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

fn writes_fixture() -> (GitLabForge, GitLabForge, SubjectKey, SubjectKey) {
    let (owner, mr, _) = fixture();
    let base = env::var("GITLAB_TEST_URL").unwrap();
    let url = Url::parse(base.trim_end_matches('/')).unwrap();
    let token = fs::read_to_string(env::var("GITLAB_TEST_REVIEWER_TOKEN_FILE").unwrap()).unwrap();
    let config: ForgeConfig = serde_json::from_value(json!({
        "id":"reviewer", "kind":"gitlab", "host":mr.repo.host(),
        "web_base_path":url.path().trim_end_matches('/'),
        "api_url":format!("{}/api/v4",base.trim_end_matches('/')), "auth":{"token":token.trim()}
    }))
    .unwrap();
    let iid = |name: &str, default: u64| {
        env::var(name)
            .ok()
            .map(|s| s.parse().unwrap())
            .unwrap_or(default)
    };
    (
        owner,
        GitLabForge::from_config(&config).unwrap(),
        SubjectKey::new(
            mr.repo.clone(),
            ItemKind::PullRequest,
            iid("GITLAB_TEST_REVIEW_MR", 3),
        ),
        SubjectKey::new(mr.repo, ItemKind::Issue, iid("GITLAB_TEST_REVIEW_ISSUE", 2)),
    )
}

#[tokio::test]
#[ignore = "requires dedicated seed_review.py write subjects and reviewer credentials"]
async fn edits_replies_resolves_and_requests_changes_on_renamed_multiline_diff() {
    use perch_core::{CommentKind, Side};
    use perch_forge::{DiffAnchor, InlineCommentDraft, ReviewSubmission, ReviewVerdict};
    let (owner, reviewer, mr, _) = writes_fixture();
    let pull = owner.fetch_change_request(&mr).await.unwrap();
    assert_eq!(pull.head_ref, "perch-review-feature");
    let anchor = DiffAnchor {
        path: "review/renamed.txt".into(),
        old_path: None,
        side: Side::Right,
        line: Some(7),
        start_line: Some(6),
        start_side: Some(Side::Right),
        opposite_line: None,
        start_opposite_line: None,
        commit_sha: pull.head_sha.clone(),
        diff_refs: pull.diff_refs.clone(),
    };
    perch_forge_conformance::assert_discussion_write_contract(&reviewer, &mr, anchor.clone()).await;
    let unique = format!("Perch context {}", jiff::Timestamp::now());
    let mut context = anchor.clone();
    context.start_line = Some(8);
    context.line = Some(9);
    context.start_opposite_line = Some(7);
    context.opposite_line = Some(8);
    let mut removed = anchor;
    removed.side = Side::Left;
    removed.line = Some(6);
    removed.start_line = None;
    removed.start_side = None;
    let submitted = reviewer
        .submit_review(
            &mr,
            ReviewSubmission {
                verdict: ReviewVerdict::RequestChanges,
                body: Some(format!("{unique} verdict")),
                commit_sha: String::new(),
                comments: vec![
                    InlineCommentDraft {
                        anchor: context,
                        body: unique.clone(),
                    },
                    InlineCommentDraft {
                        anchor: removed,
                        body: format!("{unique} removal"),
                    },
                ],
            },
        )
        .await
        .unwrap();
    assert_eq!(submitted.warning, None);
    assert_eq!(submitted.comments.len(), 2);
    let summary = submitted.summary.as_ref().unwrap();
    let plain = reviewer
        .create_conversation_comment(&mr, &format!("{unique} plain comment"))
        .await
        .unwrap();
    assert!(plain.target.discussion.is_none());
    let view = owner.fetch_discussion(&mr).await.unwrap();
    for created in submitted.comments.iter().chain([summary, &plain]) {
        assert_eq!(
            view.comment_refs.get(created.target.comment_id.as_str()),
            Some(&created.target)
        );
    }
    let row = view
        .review_comments
        .iter()
        .find(|n| n.body == unique)
        .unwrap();
    assert_eq!((row.start_line, row.line), (Some(8), Some(9)));
    assert_eq!(row.path, "review/renamed.txt");
    assert!(view
        .review_comments
        .iter()
        .any(|n| n.side == Side::Left && n.line == Some(6)));
    assert_eq!(summary.target.kind, CommentKind::Conversation);
    assert!(summary.target.discussion.is_none());
    assert!(
        matches!(&summary.data,Some(perch_forge::PostedCommentData::Conversation(row)) if row.viewer_can_update && row.viewer_can_delete)
    );
    assert!(submitted.comments.iter().all(|receipt|matches!(&receipt.data,Some(perch_forge::PostedCommentData::Inline(row)) if row.viewer_can_update && row.viewer_can_delete)));
    assert!(!view
        .review_threads
        .iter()
        .any(|t| Some(t.root_comment_id) == summary.target.native_id));
    assert_eq!(
        owner
            .fetch_change_overview(&mr)
            .await
            .unwrap()
            .review_decision,
        Some(ReviewDecision::ChangesRequested)
    );
    for confirmed in submitted.comments.iter().chain([summary, &plain]) {
        reviewer.delete_comment(&confirmed.target).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires dedicated seed_review.py write subjects and reviewer credentials"]
async fn issue_note_rights_reactions_and_description_are_scoped_to_the_viewer() {
    use perch_core::{CommentKind, ReactionKind};
    let (owner, reviewer, _, issue) = writes_fixture();
    assert_eq!(
        owner
            .issues()
            .unwrap()
            .fetch_issue(&issue)
            .await
            .unwrap()
            .title,
        "Perch issue comment writes"
    );
    let new = reviewer
        .create_conversation_comment(&issue, &format!("Perch issue {}", jiff::Timestamp::now()))
        .await
        .unwrap();
    assert!(
        matches!(&new.data, Some(perch_forge::PostedCommentData::Conversation(row)) if row.viewer_can_update && row.viewer_can_delete)
    );
    let writer = reviewer.viewer().await.unwrap();
    let note_id = new.target.native_id.unwrap();
    let reactions = reviewer.reactions().unwrap();
    for adapter in [&owner, &reviewer] {
        let groups = adapter
            .reactions()
            .unwrap()
            .set_reaction(&new.target, ReactionKind::ThumbsUp, true)
            .await
            .unwrap();
        assert!(groups
            .groups
            .iter()
            .any(|g| g.kind == ReactionKind::ThumbsUp && g.viewer_reacted));
    }
    let members = reviewer.fetch_discussion(&issue).await.unwrap();
    let row = members.comments.iter().find(|n| n.id == note_id).unwrap();
    assert!(row.viewer_can_delete && row.viewer_can_update);
    assert_eq!(row.user, writer.login);
    assert!(row
        .reactions
        .groups
        .iter()
        .any(|g| g.kind == ReactionKind::ThumbsUp && g.count == 2 && g.viewer_reacted));
    let remaining = reactions
        .set_reaction(&new.target, ReactionKind::ThumbsUp, false)
        .await
        .unwrap();
    assert!(remaining
        .groups
        .iter()
        .any(|g| g.kind == ReactionKind::ThumbsUp && g.count == 1 && !g.viewer_reacted));
    let reply = owner
        .reply_to_discussion(new.target.discussion.as_ref().unwrap(), "issue reply")
        .await
        .unwrap();
    assert_eq!(reply.target.kind, CommentKind::Conversation);
    assert!(
        matches!(&reply.data, Some(perch_forge::PostedCommentData::Conversation(row)) if row.viewer_can_update && row.viewer_can_delete)
    );
    let foreign = reviewer.fetch_discussion(&issue).await.unwrap();
    let other_note = foreign
        .comments
        .iter()
        .find(|n| Some(n.id) == reply.target.native_id)
        .unwrap();
    assert!(!other_note.viewer_can_update && !other_note.viewer_can_delete);
    let view = owner
        .issues()
        .unwrap()
        .fetch_issue_view(&issue)
        .await
        .unwrap();
    assert!(view.body_rights_authoritative && view.issue.viewer_can_update);
    let discussion = view.discussion.unwrap();
    let target = &discussion.comment_refs[&discussion.node_id];
    assert!(matches!(
        owner.delete_comment(target).await,
        Err(perch_forge::ForgeError::Unsupported(_))
    ));
    let edited = reviewer
        .update_comment(&new.target, "edited CE issue note")
        .await
        .unwrap();
    assert_eq!(edited.target, new.target);
    assert!(
        matches!(&edited.data, Some(perch_forge::PostedCommentData::Conversation(row)) if row.viewer_can_update && row.viewer_can_delete)
    );
    owner.delete_comment(&reply.target).await.unwrap();
    reviewer.delete_comment(&new.target).await.unwrap();
}
