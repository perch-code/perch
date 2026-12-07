//! Run live_ce/seed.py once using a dedicated private fixture account. Export the
//! printed GITLAB_TEST_PROJECT and run cargo test -p perch-forge-gitlab --test
//! live_ce -- --ignored. Run live_ce/seed_review.py for the separate write subjects.
use std::{env, fs};

use perch_core::{
    CheckRunState, CheckState, ForgeConfig, ItemKind, RepoKey, ReviewDecision, SubjectKey,
};
use perch_forge::{ChangeStateForge, Conditional, Forge, MergeForge, ReviewerForge};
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
    assert!(pull.changed_files > 0 && pull.additions > 0);
    let people = forge
        .participants()
        .unwrap()
        .fetch_participants(&[
            (mr.repo.clone(), mr.kind, mr.number),
            (issue.repo.clone(), issue.kind, issue.number),
        ])
        .await
        .unwrap();
    assert_eq!(people.len(), 2);
    assert_ne!(people[0].0, people[1].0);
    assert!(people.iter().all(|(_, users)| !users.is_empty()));
    use perch_forge::preview::{Preview, Target};
    let blob = Target::Blob {
        repo: mr.repo.clone(),
        rev: pull.head_sha.clone(),
        path: "perch.txt".into(),
        line: Some(1),
        end_line: None,
    };
    assert!(
        matches!(forge.link_preview(&blob).await.unwrap(), Some(Preview::Blob { lines, .. }) if lines == ["read contract"])
    );
    let commit = Target::Commit {
        repo: mr.repo.clone(),
        sha: pull.head_sha.clone(),
    };
    assert!(
        matches!(forge.link_preview(&commit).await.unwrap(), Some(Preview::Commit { sha, .. }) if sha == pull.head_sha)
    );
    let repository = Target::Repository {
        repo: mr.repo.clone(),
    };
    assert!(matches!(
        forge.link_preview(&repository).await.unwrap(),
        Some(Preview::Repository {
            is_private: true,
            ..
        })
    ));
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
    assert!(discussion
        .comment_ref(
            &mr,
            existing_thread.target_key().unwrap(),
            perch_core::CommentKind::Conversation
        )
        .and_then(|r| r.thread)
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
    let inline_receipts: Vec<_> = submitted
        .comments
        .iter()
        .map(|slot| slot.as_ref().expect("confirmed inline receipt"))
        .collect();
    let summary = submitted.summary.as_ref().unwrap();
    let plain = reviewer
        .create_conversation_comment(&mr, &format!("{unique} plain comment"))
        .await
        .unwrap();
    assert!(plain.target.thread.is_none());
    let view = owner.fetch_discussion(&mr).await.unwrap();
    for created in inline_receipts.iter().copied().chain([summary, &plain]) {
        assert_eq!(
            view.comment_ref(&mr, created.target.id.as_str(), created.target.kind),
            Some(created.target.clone())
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
    assert!(summary.target.thread.is_none());
    assert!(
        matches!(&summary.data,Some(perch_forge::PostedCommentData::Conversation(row)) if row.viewer_can_update && row.viewer_can_delete)
    );
    assert!(inline_receipts.iter().all(|receipt|matches!(&receipt.data,Some(perch_forge::PostedCommentData::Inline(row)) if row.viewer_can_update && row.viewer_can_delete)));
    assert!(!view
        .review_threads
        .iter()
        .any(|t| t.remote_id.as_ref() == Some(&summary.target.id)));
    assert_eq!(
        owner
            .fetch_change_overview(&mr)
            .await
            .unwrap()
            .review_decision,
        Some(ReviewDecision::ChangesRequested)
    );
    for confirmed in inline_receipts.iter().copied().chain([summary, &plain]) {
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
    let row = members
        .comments
        .iter()
        .find(|n| n.remote_id.as_ref() == Some(&new.target.id))
        .unwrap();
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
        .reply_to_discussion(new.target.thread.as_ref().unwrap(), "issue reply")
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
        .find(|n| n.remote_id.as_ref() == Some(&reply.target.id))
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
    let target = discussion
        .comment_ref(
            &issue,
            discussion.target_key().unwrap(),
            perch_core::CommentKind::IssueBody,
        )
        .unwrap();
    assert!(matches!(
        owner.delete_comment(&target).await,
        Err(perch_forge::ForgeError::InvalidRequest(_))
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

fn lifecycle_setup(args: &[&str]) -> Vec<u8> {
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/live_ce/lifecycle.py");
    let output = std::process::Command::new("python3")
        .arg(script)
        .args(args)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "GitLab lifecycle fixture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[tokio::test]
#[ignore = "requires a dedicated writable GitLab CE instance with fork creation enabled"]
async fn lifecycle_creates_files_and_merges_a_disposable_fork_mr() {
    use perch_core::{CommitMessage, MergeMethod};
    use perch_forge::{ChangeStateAction, CreateChangeRequest, ForgeError, MergeOptions};
    let (forge, fixture, _) = fixture();
    let prepared: serde_json::Value =
        serde_json::from_slice(&lifecycle_setup(&["prepare"])).unwrap();
    let repo = fixture.repo;
    let branch = prepared["head"].as_str().unwrap();
    let base = prepared["base"].as_str().unwrap();
    let fork = RepoKey::new(repo.host(), prepared["fork"].as_str().unwrap()).unwrap();
    let sha = prepared["sha"].as_str().unwrap();
    let meta = forge
        .repositories()
        .expect("GitLab reads repository metadata");
    assert_eq!(meta.fork_root(&fork).await.unwrap(), repo);
    meta.repository_size_kb(&repo).await.unwrap();
    let files = forge.remote_files().unwrap();
    let path = "src/space here.txt";
    assert_eq!(files.read_file(&fork, sha, path).await.unwrap(), None);
    let content = "long enough to wrap when base64 encoded: αβγ ".repeat(20);
    let first = files
        .commit_file(&fork, branch, sha, path, &content, "Add sample")
        .await
        .unwrap();
    assert_eq!(
        files
            .read_file(&fork, &first, path)
            .await
            .unwrap()
            .as_deref(),
        Some(content.as_str())
    );
    let unrelated = files
        .commit_file(
            &fork,
            branch,
            &first,
            "other.txt",
            "other",
            "Add other file",
        )
        .await
        .unwrap();
    assert!(matches!(
        files
            .commit_file(&fork, branch, &first, path, "stale", "Lost update")
            .await,
        Err(ForgeError::Conflict(_))
    ));
    let head = files
        .commit_file(&fork, branch, &unrelated, path, "updated", "Update sample")
        .await
        .unwrap();
    assert_ne!(head, unrelated);
    assert_eq!(
        files
            .read_file(&fork, &head, path)
            .await
            .unwrap()
            .as_deref(),
        Some("updated")
    );
    assert!(matches!(
        forge
            .find_change_for_branch(&repo, &fork, branch, None)
            .await
            .unwrap(),
        Conditional::Changed { value: None, .. }
    ));
    let pr = forge
        .create_change_request(CreateChangeRequest {
            repo: repo.clone(),
            head_repo: Some(fork.clone()),
            head_branch: branch.into(),
            base_branch: base.into(),
            title: "Perch fork lifecycle".into(),
            body: "Initial description".into(),
            draft: true,
        })
        .await
        .unwrap();
    let key = SubjectKey::new(repo.clone(), ItemKind::PullRequest, pr.number);
    assert!(pr.draft);
    assert_eq!(pr.head_repo.as_ref(), Some(&fork));
    let selected = forge
        .find_change_for_branch(&repo, &fork, branch, None)
        .await
        .unwrap();
    let Conditional::Changed {
        value: Some(found),
        validator,
    } = selected
    else {
        panic!("fork MR not found")
    };
    assert_eq!(found.number, key.number);
    assert!(matches!(
        forge
            .find_change_for_branch(&repo, &fork, branch, validator.as_deref())
            .await
            .unwrap(),
        Conditional::Unchanged
    ));
    let shadow = prepared["shadow"].as_u64().unwrap();
    assert!(
        matches!(forge.find_change_for_branch(&repo,&repo,branch,None).await.unwrap(),Conditional::Changed{value:Some(ref closed),..} if closed.number==shadow)
    );
    let issues = forge.issues().unwrap();
    let issue = issues
        .create_issue(perch_forge::CreateIssueRequest {
            repo: repo.clone(),
            title: format!("Perch lifecycle {branch}"),
            body: "Initial issue body".into(),
            labels: Vec::new(),
        })
        .await
        .unwrap();
    let issue_key = SubjectKey::new(repo.clone(), ItemKind::Issue, issue.number);
    assert!(issues.viewer_issue_rights(&issue_key).await.unwrap().close);
    let updated = issues
        .update_issue(&issue_key, "New issue description")
        .await
        .unwrap();
    assert_eq!(updated.body, "New issue description");
    assert!(updated.updated_at.is_some());
    assert_eq!(
        issues.close_issue(&issue_key, None).await.unwrap().state,
        "closed"
    );
    assert!(issues.viewer_issue_rights(&issue_key).await.unwrap().reopen);
    assert_eq!(issues.reopen_issue(&issue_key).await.unwrap().state, "open");
    issues.close_issue(&issue_key, None).await.unwrap();
    let reviewer = env::var("GITLAB_TEST_REVIEWER").unwrap();
    let candidates = forge
        .requestable_reviewers(&key, 100)
        .await
        .unwrap()
        .unwrap();
    assert!(candidates.iter().any(|user| user.login == reviewer));
    assert!(forge
        .set_requested_reviewers(
            &key,
            &[reviewer.clone(), "perch-nonexistent-user-918227".into()]
        )
        .await
        .is_err());
    perch_forge_conformance::assert_change_lifecycle(
        &forge,
        &key,
        "Updated fork description",
        &reviewer,
    )
    .await;
    for draft in [false, true, false] {
        forge.set_change_draft(&key, draft).await.unwrap();
        let row = forge.fetch_change_request(&key).await.unwrap();
        assert_eq!(row.draft, draft);
        assert_eq!(
            row.title.trim_start_matches("Draft: "),
            "Perch fork lifecycle"
        );
    }
    let opts = MergeOptions {
        head_sha: head,
        method: MergeMethod::Squash,
        commit_message: Some(CommitMessage {
            title: "Squashed fork change".into(),
            body: "Custom body.".into(),
        }),
        auto_merge: false,
        delete_source_branch: true,
        admin_bypass: false,
    };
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
    assert_eq!(
        forge
            .fetch_change_overview(&key)
            .await
            .unwrap()
            .viewer_can_update_change,
        Some(true)
    );
    let number = key.number.to_string();
    lifecycle_setup(&["wait", &number]);
    let result = perch_forge_conformance::assert_merge_contract(&forge, &key, opts).await;
    lifecycle_setup(&[
        "verify",
        &number,
        result.sha.as_deref().unwrap(),
        "Squashed fork change\n\nCustom body.",
    ]);
    assert!(matches!(
        forge
            .find_change_for_branch(&repo, &fork, branch, None)
            .await
            .unwrap(),
        Conditional::Changed { value: Some(pr), .. } if pr.number == key.number && pr.merged
    ));
    forge
        .set_change_state(
            &SubjectKey::new(repo, ItemKind::PullRequest, shadow),
            ChangeStateAction::Close,
        )
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires the private CE lifecycle fixture and sibling project creation"]
async fn fast_forward_and_squash_receipts_name_the_tip_reached_on_ce() {
    let (forge, fixture, _) = fixture();
    let prepared: serde_json::Value =
        serde_json::from_slice(&lifecycle_setup(&["prepare-ff"])).unwrap();
    let repo = RepoKey::new(fixture.repo.host(), prepared["repo"].as_str().unwrap()).unwrap();
    let methods = [
        perch_core::MergeMethod::Merge,
        perch_core::MergeMethod::Squash,
    ];
    for (row, method) in prepared["requests"].as_array().unwrap().iter().zip(methods) {
        let key = SubjectKey::new(
            repo.clone(),
            ItemKind::PullRequest,
            row["iid"].as_u64().unwrap(),
        );
        let opts = perch_forge::MergeOptions {
            method,
            head_sha: row["head"].as_str().unwrap().into(),
            commit_message: None,
            delete_source_branch: false,
            auto_merge: false,
            admin_bypass: false,
        };
        let answer = perch_forge_conformance::assert_merge_contract(&forge, &key, opts).await;
        lifecycle_setup(&[
            "check-ff",
            &key.number.to_string(),
            answer.sha.as_deref().unwrap(),
        ]);
        assert!(matches!(
            forge
                .set_change_state(&key, perch_forge::ChangeStateAction::Close)
                .await,
            Err(perch_forge::ForgeError::Conflict(_)) | Err(perch_forge::ForgeError::Status { .. })
        ));
    }
}

#[tokio::test]
#[ignore = "requires the private CE lifecycle fixture and sibling project creation"]
async fn auto_merge_confirms_the_request_while_a_pipeline_remains_pending() {
    let (forge, fixture, _) = fixture();
    let row: serde_json::Value =
        serde_json::from_slice(&lifecycle_setup(&["prepare-queued"])).unwrap();
    let repo = RepoKey::new(fixture.repo.host(), row["repo"].as_str().unwrap()).unwrap();
    let key = SubjectKey::new(repo, ItemKind::PullRequest, row["iid"].as_u64().unwrap());
    let opts = perch_forge::MergeOptions {
        method: perch_core::MergeMethod::Merge,
        head_sha: row["sha"].as_str().unwrap().into(),
        commit_message: None,
        delete_source_branch: false,
        auto_merge: true,
        admin_bypass: false,
    };
    let receipt = forge.merge_change_request(&key, opts).await;
    lifecycle_setup(&["finish-queued", &key.number.to_string()]);
    let receipt = receipt.unwrap();
    assert!(!receipt.merged && receipt.sha.is_none());
}

#[path = "live_ce/history.rs"]
mod history;

#[tokio::test]
#[ignore = "requires the dedicated private CE owner and reviewer"]
async fn browse_and_todos_honor_repositories_mentions_cursors_and_stable_targets() {
    use perch_core::RemoteId;
    use perch_forge::{BrowseQuery, BrowseSort, Involvement};
    let (owner, reviewer, existing, _) = writes_fixture();
    let output = std::process::Command::new("python3")
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/live_ce/browse.py"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let seed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let repo = existing.repo;
    let sibling = RepoKey::new(repo.host(), seed["sibling"].as_str().unwrap()).unwrap();
    let issue = SubjectKey::new(
        repo.clone(),
        ItemKind::Issue,
        seed["issue"].as_u64().unwrap(),
    );
    let mr = SubjectKey::new(
        repo.clone(),
        ItemKind::PullRequest,
        seed["mr"].as_u64().unwrap(),
    );
    let other = SubjectKey::new(
        sibling.clone(),
        ItemKind::Issue,
        seed["second"].as_u64().unwrap(),
    );
    let mut query = BrowseQuery {
        repos: vec![repo.clone(), sibling],
        text: Some(seed["tag"].as_str().unwrap().into()),
        sort: BrowseSort::CreatedAsc,
        limit: Some(1),
        ..Default::default()
    };
    perch_forge_conformance::assert_browse_pagination(
        &owner,
        &query,
        &[issue.clone(), mr.clone(), other],
    )
    .await;
    query.repos = vec![repo.clone()];
    query.involvement = Involvement::ReviewRequestedFromMe;
    let reviewed = reviewer.browse(&query, None).await.unwrap();
    assert_eq!(reviewed.hits.len(), 1);
    assert_eq!(
        (reviewed.hits[0].kind, reviewed.hits[0].number),
        (ItemKind::PullRequest, mr.number)
    );
    query.involvement = Involvement::MentioningMe;
    let id = format!(
        "gl:todo:{}:issue:{}",
        seed["project"].as_u64().unwrap(),
        issue.number
    );
    let group = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let poll = reviewer
                .notifications()
                .unwrap()
                .poll_notifications(None)
                .await
                .unwrap();
            let Conditional::Changed { value, .. } = poll.threads else {
                panic!("initial poll")
            };
            // GitLab enqueues the description and note mentions independently.
            // Wait for both To-Dos before dismissing their shared inbox row.
            if poll
                .legacy_ids
                .values()
                .filter(|group| *group == &id)
                .count()
                >= 2
            {
                if let Some(row) = value.into_iter().find(|row| row.id == id) {
                    break row;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("both fixture mentions have produced To-Dos for the issue");
    assert_eq!(group.number_hint(), Some(issue.number));
    assert!(!group.subject_snapshot.unwrap().author_login.is_empty());
    let mentions = reviewer.browse(&query, None).await.unwrap();
    assert_eq!(
        mentions
            .hits
            .iter()
            .map(|h| (h.kind, h.number))
            .collect::<Vec<_>>(),
        [(ItemKind::Issue, issue.number)]
    );
    let (_, restarted, _, _) = writes_fixture();
    restarted
        .notifications()
        .unwrap()
        .mark_done(&RemoteId::new(&id))
        .await
        .unwrap();
    let poll = restarted
        .notifications()
        .unwrap()
        .poll_notifications(None)
        .await
        .unwrap();
    let Conditional::Changed { value, .. } = poll.threads else {
        panic!("initial poll after restart")
    };
    assert!(value.iter().all(|row| row.id != id));
    assert!(
        value
            .iter()
            .any(|row| row.is_about(&repo, ItemKind::PullRequest, mr.number)),
        "unrelated review request stays pending"
    );
    assert_eq!(
        restarted.browse(&query, None).await.unwrap().hits[0].number,
        issue.number,
        "completed mention remains in Browse"
    );
}

#[tokio::test]
#[ignore = "requires the dedicated writable GitLab CE fixture"]
async fn finished_browse_returns_closed_issues_and_both_kinds_of_finished_mr() {
    use perch_forge::{BrowseQuery, BrowseSort, FilterState};
    let (forge, mr, _) = fixture();
    let result = std::process::Command::new("python3")
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/live_ce/finished_browse.py"),
        )
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let seed: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let repo = RepoKey::new(mr.repo.host(), seed["repo"].as_str().unwrap()).unwrap();
    let query = BrowseQuery {
        repos: vec![repo.clone()],
        state: Some(FilterState::ClosedOrMerged),
        text: Some(seed["tag"].as_str().unwrap().into()),
        sort: BrowseSort::CreatedAsc,
        limit: Some(1),
        ..Default::default()
    };
    let key = |name: &str, kind| SubjectKey::new(repo.clone(), kind, seed[name].as_u64().unwrap());
    perch_forge_conformance::assert_browse_pagination(
        &forge,
        &query,
        &[
            key("issue", ItemKind::Issue),
            key("merged", ItemKind::PullRequest),
            key("closed", ItemKind::PullRequest),
        ],
    )
    .await;
}
