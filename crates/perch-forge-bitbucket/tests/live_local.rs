//! Opt-in tests for the local targets in dev/bitbucket-cloud and dev/bitbucket-dc.
use std::{env, fs, path::Path};

use perch_core::{ForgeConfig, ItemKind, RepoKey, Side, SubjectKey};
use perch_forge::{DiffAnchor, Forge};
use perch_forge_bitbucket::BitbucketForge;
use perch_forge_conformance::{
    assert_core_read_contract, assert_discussion_write_contract, assert_url_and_identity_contract,
};
use serde_json::json;

fn fixture(
    kind: &str,
    port: u16,
    path: &str,
    state: &Path,
    ca: &str,
) -> (BitbucketForge, SubjectKey) {
    let host = format!("127.0.0.1:{port}");
    let token = fs::read_to_string(state.join("token")).expect("start and seed the local fixture");
    let config: ForgeConfig = serde_json::from_value(json!({
        "id": "local", "kind": kind, "host": host,
        "tls": {"ca_cert": state.join(ca)},
        "auth": {"token": token.trim()},
    }))
    .unwrap();
    let repo = RepoKey::new(&host, path).unwrap();
    (
        BitbucketForge::from_config(&config).unwrap(),
        SubjectKey::new(repo, ItemKind::PullRequest, 1),
    )
}

async fn check_reads(forge: &BitbucketForge, key: &SubjectKey) {
    assert_url_and_identity_contract(forge, &key.repo, key.number);
    assert_core_read_contract(forge, key).await;
    let pull = forge.fetch_change_request(key).await.unwrap();
    assert_eq!(pull.base_ref, "main");
    assert_eq!(pull.head_sha.len(), 40);
    let checks = forge
        .ci()
        .unwrap()
        .fetch_checks(key, &pull.head_sha)
        .await
        .unwrap();
    assert_eq!(checks.state, perch_core::CheckState::Passing);
}

#[tokio::test]
#[ignore = "requires the seeded local Atlassian Bitbucket instance"]
async fn dc_reads_and_writes() {
    let state = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dev/bitbucket-dc/.state");
    let (forge, key) = fixture(
        "bitbucket_data_center",
        7990,
        "PERCH/demo",
        &state,
        "ca.pem",
    );
    check_reads(&forge, &key).await;
    forge.probe_capabilities().await;
    let seed = std::process::Command::new("python3")
        .arg(state.parent().unwrap().join("seed.py"))
        .arg("--disposable-review")
        .output()
        .expect("prepare scratch branches and reviewer");
    assert!(
        seed.status.success(),
        "{}",
        String::from_utf8_lossy(&seed.stderr)
    );
    let setup: serde_json::Value = serde_json::from_slice(&seed.stdout).unwrap();
    let reviewer = setup["reviewer"].as_str().unwrap();
    let branch = setup["head"].as_str().unwrap();
    let base = setup["base"].as_str().unwrap();
    let repo = key.repo.clone();
    let pull = forge
        .create_change_request(perch_forge::CreateChangeRequest {
            repo: repo.clone(),
            head_repo: Some(repo.clone()),
            head_branch: branch.into(),
            base_branch: base.into(),
            title: branch.into(),
            body: "Data Center parity test".into(),
            draft: false,
        })
        .await
        .unwrap();
    let key = SubjectKey::new(repo.clone(), ItemKind::PullRequest, pull.number);
    let found = forge
        .find_change_for_branch(&repo, &repo, branch, None)
        .await
        .unwrap();
    assert!(
        matches!(found, perch_forge::Conditional::Changed { value: Some(pr), .. } if pr.number == pull.number)
    );
    assert!(forge
        .mentionable_users(&repo, setup["username"].as_str().unwrap())
        .await
        .unwrap()
        .iter()
        .any(
            |u| u.login == reviewer && u.mention_username.as_deref() == setup["username"].as_str()
        ));
    let candidates = forge
        .reviewers()
        .unwrap()
        .requestable_reviewers(&key, 100)
        .await
        .unwrap()
        .unwrap();
    assert!(candidates
        .iter()
        .any(|candidate| candidate.reviewer_id() == reviewer));
    let user = forge.profile(reviewer).await.unwrap().unwrap();
    assert_eq!(user.login, reviewer);
    assert!(!user.avatar_url.is_empty());
    use perch_forge::preview::{Preview, Target};
    assert!(matches!(
        forge
            .link_preview(&Target::Repository { repo: repo.clone() })
            .await
            .unwrap(),
        Some(Preview::Repository { .. })
    ));
    assert!(
        matches!(forge.link_preview(&Target::Commit { repo: repo.clone(), sha: pull.head_sha.clone() }).await.unwrap(), Some(Preview::Commit { sha, .. }) if sha == pull.head_sha)
    );
    assert!(
        matches!(forge.link_preview(&Target::Blob { repo: repo.clone(), rev: pull.head_sha.clone(), path: "perch.txt".into(), line: Some(1), end_line: None }).await.unwrap(), Some(Preview::Blob { lines, .. }) if !lines.is_empty())
    );
    let reviewer_config: ForgeConfig = serde_json::from_value(json!({
        "id":"reviewer","kind":"bitbucket_data_center","host":repo.host(),
        "tls":{"ca_cert":state.join("ca.pem")},
        "auth":{"token":fs::read_to_string(state.join("named-reviewer-token")).unwrap().trim()}
    }))
    .unwrap();
    let review_forge = BitbucketForge::from_config(&reviewer_config).unwrap();
    assert_ne!(reviewer, setup["username"].as_str().unwrap());
    assert_eq!(review_forge.viewer().await.unwrap().login, reviewer);
    let revision = review_forge.credential_version().unwrap();
    let restricted = RepoKey::new(repo.host(), "PRIVATE/restricted").unwrap();
    let search = perch_forge::BrowseQuery {
        repos: vec![restricted.clone()],
        ..Default::default()
    };
    assert!(matches!(
        review_forge.browse(&search, None).await,
        Err(perch_forge::ForgeError::Forbidden(_))
    ));
    assert_eq!(review_forge.credential_version(), Some(revision));
    let accessible = review_forge
        .browse(
            &perch_forge::BrowseQuery {
                repos: vec![restricted, repo.clone()],
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(accessible.hits.iter().any(|h| h.number == key.number));
    assert_eq!(
        review_forge
            .fetch_change_overview(&key)
            .await
            .unwrap()
            .viewer_can_update_change,
        Some(true)
    );
    assert!(
        review_forge
            .fetch_discussion(&key)
            .await
            .unwrap()
            .viewer_can_update
    );
    let anchor = DiffAnchor {
        path: "perch.txt".into(),
        old_path: None,
        side: Side::Right,
        line: Some(1),
        start_line: None,
        start_side: None,
        opposite_line: None,
        start_opposite_line: None,
        commit_sha: pull.head_sha.clone(),
        diff_refs: None,
    };
    for (author, resolver) in [(&forge, &review_forge), (&review_forge, &forge)] {
        let login = author.viewer().await.unwrap().login;
        let root = author
            .create_inline_comment(
                &key,
                perch_forge::InlineCommentDraft {
                    anchor: anchor.clone(),
                    body: "Initial thread text".into(),
                },
            )
            .await
            .unwrap();
        // Resolve from the original thread reference after the other user edits
        // their comment. A resolver may change the state without replacing text.
        let edited = format!("Edited by {login}");
        author.update_comment(&root.target, &edited).await.unwrap();
        let thread = root.target.thread.unwrap();
        perch_forge_conformance::assert_thread_resolution(resolver, &thread).await;
        let discussion = resolver.fetch_discussion(&key).await.unwrap();
        assert!(discussion
            .review_comments
            .iter()
            .any(|comment| comment.user == login && comment.body == edited));
    }
    assert_discussion_write_contract(&review_forge, &key, anchor).await;
    perch_forge_conformance::assert_change_lifecycle(
        &forge,
        &key,
        "Updated DC description",
        reviewer,
    )
    .await;
    forge
        .reviewers()
        .unwrap()
        .set_requested_reviewers(&key, &[reviewer.to_owned()])
        .await
        .unwrap();
    let requested = review_forge
        .browse(
            &perch_forge::BrowseQuery {
                repos: vec![repo.clone()],
                involvement: perch_forge::Involvement::ReviewRequestedFromMe,
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(requested
        .hits
        .iter()
        .any(|hit| hit.repo == repo && hit.number == key.number));
    perch_forge_conformance::assert_change_draft_toggle(&forge, &key).await;
    for verdict in [
        perch_forge::ReviewVerdict::RequestChanges,
        perch_forge::ReviewVerdict::Approve,
    ] {
        let receipt = review_forge
            .submit_review(
                &key,
                perch_forge::ReviewSubmission {
                    verdict,
                    body: None,
                    comments: vec![],
                    commit_sha: pull.head_sha.clone(),
                },
            )
            .await
            .unwrap();
        assert!(receipt.warning.is_none());
    }
    for involvement in [
        perch_forge::Involvement::Any,
        perch_forge::Involvement::AuthoredByMe,
    ] {
        let query = perch_forge::BrowseQuery {
            text: Some(branch.into()),
            involvement,
            limit: Some(2),
            ..Default::default()
        };
        assert!(forge
            .browse(&query, None)
            .await
            .unwrap()
            .hits
            .iter()
            .any(|hit| hit.repo == repo && hit.number == key.number));
    }
    let files = forge.remote_files().unwrap();
    let text = files
        .read_file(&repo, branch, "perch.txt")
        .await
        .unwrap()
        .unwrap();
    let changed = files
        .commit_file(
            &repo,
            branch,
            &pull.head_sha,
            "perch.txt",
            &format!("{text}Reviewed\n"),
            "Apply review suggestion",
        )
        .await
        .unwrap();
    assert!(matches!(
        files
            .commit_file(&repo, branch, &pull.head_sha, "perch.txt", "stale", "stale")
            .await,
        Err(perch_forge::ForgeError::Conflict(_))
    ));
    let html = "<!doctype html><title>Reviewed</title>";
    let changed = files
        .commit_file(
            &repo,
            branch,
            &changed,
            "review/index.html",
            html,
            "Create review page",
        )
        .await
        .unwrap();
    assert_eq!(
        files
            .read_file(&repo, &changed, "review/index.html")
            .await
            .unwrap()
            .as_deref(),
        Some(html)
    );
    let opts = perch_forge::MergeOptions {
        head_sha: pull.head_sha.clone(),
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
            .merge_change_request(&key, opts.clone())
            .await,
        Err(perch_forge::ForgeError::Conflict(_))
    ));
    perch_forge_conformance::assert_merge_contract(
        forge.merges().unwrap(),
        &key,
        perch_forge::MergeOptions {
            head_sha: changed,
            ..opts
        },
    )
    .await;
    let found = forge
        .find_change_for_branch(&repo, &repo, branch, None)
        .await
        .unwrap();
    assert!(
        matches!(found, perch_forge::Conditional::Changed { value: Some(pr), .. } if pr.number == pull.number && pr.merged)
    );
    let subjects = [(repo.clone(), ItemKind::PullRequest, pull.number)];
    let people = forge
        .participants()
        .unwrap()
        .fetch_participants(&subjects)
        .await
        .unwrap();
    assert!(people[0].1.iter().any(|p| p.login == reviewer));
    let entry = perch_core::HistorySubject {
        kind: ItemKind::PullRequest,
        number: pull.number,
    };
    let (subject, discussion) = forge
        .history()
        .unwrap()
        .fetch_history_subject(&repo, &repo, entry)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(subject, perch_core::ItemSubject::PullRequest(pr) if pr.number == pull.number)
    );
    assert!(!discussion.events.is_empty());
    let fork = RepoKey::new(repo.host(), setup["fork"].as_str().unwrap()).unwrap();
    assert_eq!(
        forge
            .repositories()
            .unwrap()
            .fork_root(&fork)
            .await
            .unwrap(),
        repo
    );
    let fork_pr = forge
        .create_change_request(perch_forge::CreateChangeRequest {
            repo: fork.clone(),
            head_repo: Some(repo.clone()),
            head_branch: branch.into(),
            base_branch: "main".into(),
            title: "Queue a reviewed fork".into(),
            body: "Awaiting approval".into(),
            draft: false,
        })
        .await
        .unwrap();
    assert_eq!(fork_pr.head_repo.as_ref(), Some(&repo));
    let fork_key = SubjectKey::new(fork.clone(), ItemKind::PullRequest, fork_pr.number);
    let overview = forge.fetch_change_overview(&fork_key).await.unwrap();
    assert!(overview.may_merge() && overview.viewer_can_push_head());
    assert_eq!(overview.merge_state, perch_core::MergeState::Blocked);
    assert_eq!(overview.mergeable, perch_core::MergeableState::Mergeable);
    let queued = forge
        .merges()
        .unwrap()
        .merge_change_request(
            &fork_key,
            perch_forge::MergeOptions {
                head_sha: fork_pr.head_sha.clone(),
                method: perch_core::MergeMethod::Merge,
                commit_message: None,
                auto_merge: true,
                delete_source_branch: false,
                admin_bypass: false,
            },
        )
        .await
        .unwrap();
    assert!(!queued.merged && queued.sha.is_none());
    let base_url = format!("https://{}", repo.host());
    let client = perch_forge::HttpClient::new(
        &reviewer_config,
        perch_forge::AuthScheme::Bearer,
        &[base_url.as_str()],
    )
    .unwrap();
    let pr_url = format!(
        "{base_url}/rest/api/1.0/projects/PERCH/repos/{}/pull-requests/{}",
        fork.path().split_once('/').unwrap().1,
        fork_pr.number
    );
    let queue_url = format!("{pr_url}/auto-merge");
    let _: serde_json::Value = client
        .get_json(&queue_url)
        .await
        .expect("server recorded the auto-merge request");
    let pending: serde_json::Value = client
        .post_json(
            &format!("{pr_url}/comments"),
            &json!({"text":"A draft from the web UI","state":"PENDING"}),
        )
        .await
        .unwrap();
    let approved = review_forge
        .submit_review(
            &fork_key,
            perch_forge::ReviewSubmission {
                verdict: perch_forge::ReviewVerdict::Approve,
                commit_sha: fork_pr.head_sha,
                body: Some("Ready to merge".into()),
                comments: vec![],
            },
        )
        .await
        .unwrap();
    assert!(approved.summary.is_some() && approved.warning.is_none());
    let saved: serde_json::Value = client
        .get_json(&format!("{pr_url}/comments/{}", pending["id"]))
        .await
        .unwrap();
    assert_eq!(
        saved["state"], "PENDING",
        "a Perch review must preserve the web draft"
    );
    // Trigger the same queued job that the server otherwise revisits on its
    // background schedule. A worker could already have completed it.
    if let Err(error) = client.send(http::Method::POST, &queue_url, None, &[]).await {
        assert!(
            forge.fetch_change_request(&fork_key).await.unwrap().merged,
            "{error}"
        );
    }
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if forge.fetch_change_request(&fork_key).await.unwrap().merged {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("Data Center should merge the queued PR after approval");
    assert!(forge
        .fetch_timeline(&fork_key, &[])
        .await
        .unwrap()
        .iter()
        .any(|event| matches!(event.kind, perch_core::PullEventKind::AutoMergeEnabled)));
}

#[tokio::test]
#[ignore = "adds comments to the seeded local Bitbucket Cloud fixture"]
async fn cloud_reads_and_writes() {
    let state = env::var_os("PERCH_CLOUD_STATE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dev/bitbucket-cloud/.state")
        });
    let port = env::var("PERCH_CLOUD_PORT").map_or(18443, |v| v.parse().expect("port"));
    cloud_contract(&state, port).await;
}

/// Exercise the full REST contract in the default test suite, including
/// asynchronous merges, with a private repository, port and CA for this run.
#[tokio::test]
async fn cloud_rest_contract() {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    let state = tempfile::tempdir().unwrap();
    let server = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dev/bitbucket-cloud/server.py");
    let mut child = tokio::process::Command::new("python3")
        .arg(server)
        .args(["--quiet", "--port", "0", "--state"])
        .arg(state.path())
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let line = tokio::time::timeout(std::time::Duration::from_secs(30), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .expect("fixture startup");
    let port = url::Url::parse(&line).unwrap().port().unwrap();
    cloud_contract(state.path(), port).await;
    child.kill().await.unwrap();
}

async fn cloud_contract(state: &Path, port: u16) {
    let (forge, key) = fixture("bitbucket_cloud", port, "perch/demo", state, "tls/ca.pem");
    check_reads(&forge, &key).await;
    let pull = forge.fetch_change_request(&key).await.unwrap();
    assert_eq!(
        (pull.changed_files, pull.additions, pull.deletions),
        (1, 1, 0)
    );
    let anchor = DiffAnchor {
        path: "perch.txt".into(),
        old_path: None,
        side: Side::Right,
        line: Some(2),
        start_line: Some(1),
        start_side: Some(Side::Right),
        opposite_line: None,
        start_opposite_line: None,
        commit_sha: pull.head_sha,
        diff_refs: None,
    };
    assert_discussion_write_contract(&forge, &key, anchor).await;
    cloud_pull_lifecycle(&forge, &key.repo, state).await;
}

/// Isolate every destructive operation on fresh branches in the fixture's
/// own bare repositories. The seeded PR stays open across repeated test runs.
async fn cloud_pull_lifecycle(forge: &BitbucketForge, repo: &RepoKey, state: &Path) {
    use perch_core::{HistoryStream, MergeMethod};
    use perch_forge::{
        BrowseQuery, CreateChangeRequest, ForgeError, Involvement, MergeOptions, ReviewSubmission,
        ReviewVerdict,
    };
    use perch_forge_conformance::{
        assert_change_draft_toggle, assert_change_lifecycle, assert_merge_contract,
    };
    let fork = RepoKey::new(repo.host(), "perch/demo-fork").unwrap();
    let repos = forge.repositories().unwrap();
    assert_eq!(repos.fork_root(&fork).await.unwrap(), *repo);
    assert!(repos.repository_size_kb(repo).await.unwrap() > 0);
    let uid = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let branch = |repo: &RepoKey, name: &str, from: &str| {
        let name = format!("perch-ci/{uid}-{name}");
        let status = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(state.join(format!("{}.git", repo.path())))
            .args(["branch", &name, from])
            .status()
            .unwrap();
        assert!(status.success());
        name
    };
    let base = branch(repo, "target", "main");
    let head = branch(&fork, "source", "feature");
    let open = |source: &RepoKey, branch: &str| {
        forge.create_change_request(CreateChangeRequest {
            repo: repo.clone(),
            head_repo: Some(source.clone()),
            base_branch: base.clone(),
            head_branch: branch.into(),
            title: format!("Perch conformance {uid}"),
            body: "Integration test".into(),
            draft: false,
        })
    };
    let pr = open(&fork, &head).await.unwrap();
    assert_eq!(pr.head_repo.as_ref(), Some(&fork));
    let key = SubjectKey::new(repo.clone(), ItemKind::PullRequest, pr.number);
    let files = forge.remote_files().unwrap();
    assert_eq!(
        files
            .read_file(&fork, &head, "perch.txt")
            .await
            .unwrap()
            .as_deref(),
        Some("base\nfeature\n")
    );
    let updated = files
        .commit_file(
            &fork,
            &head,
            &pr.head_sha,
            "perch.txt",
            "reviewed\n",
            "Apply suggestion",
        )
        .await
        .unwrap();
    assert_ne!(updated, pr.head_sha);
    let html = "<!doctype html><title>Reviewed</title>";
    let updated = files
        .commit_file(
            &fork,
            &head,
            &updated,
            "review/100% %2F \"résumé\".html",
            html,
            "Create review page",
        )
        .await
        .unwrap();
    assert_eq!(
        files
            .read_file(&fork, &head, "review/100% %2F \"résumé\".html")
            .await
            .unwrap()
            .as_deref(),
        Some(html)
    );
    assert!(files
        .read_file(&fork, &head, "review")
        .await
        .unwrap()
        .is_none());
    assert!(matches!(
        files
            .commit_file(&fork, &head, &pr.head_sha, "perch.txt", "stale", "stale")
            .await,
        Err(ForgeError::Conflict(_))
    ));
    let opts = MergeOptions {
        head_sha: updated.clone(),
        method: MergeMethod::Merge,
        commit_message: None,
        auto_merge: false,
        delete_source_branch: false,
        admin_bypass: false,
    };
    assert!(matches!(
        forge
            .merges()
            .unwrap()
            .merge_change_request(
                &key,
                MergeOptions {
                    head_sha: pr.head_sha,
                    ..opts.clone()
                }
            )
            .await,
        Err(ForgeError::Conflict(_))
    ));
    assert!(
        matches!(forge.find_change_for_branch(repo,&fork,&head,None).await.unwrap(),perch_forge::Conditional::Changed{value:Some(p),..} if p.number==key.number)
    );
    assert_change_draft_toggle(forge, &key).await;
    let review = forge
        .submit_review(
            &key,
            ReviewSubmission {
                verdict: ReviewVerdict::RequestChanges,
                body: None,
                comments: vec![],
                commit_sha: updated.clone(),
            },
        )
        .await
        .unwrap();
    assert!(review.warning.is_none());
    let overview = forge.fetch_change_overview(&key).await.unwrap();
    assert_eq!(
        overview.review_decision,
        Some(perch_core::ReviewDecision::ChangesRequested)
    );
    assert_eq!(overview.merge_state, perch_core::MergeState::Blocked);
    assert!(overview.allowed_merge_methods.merge);
    assert!(overview.may_merge());
    assert!(overview.viewer_can_push_head());
    assert_eq!(overview.mergeable, perch_core::MergeableState::Mergeable);
    forge
        .submit_review(
            &key,
            ReviewSubmission {
                verdict: ReviewVerdict::Approve,
                body: None,
                comments: vec![],
                commit_sha: updated.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        forge.fetch_change_overview(&key).await.unwrap().merge_state,
        perch_core::MergeState::Clean
    );
    let first_page = forge.mentionable_users(repo, "").await.unwrap();
    assert_eq!(first_page.len(), 100);
    assert!(forge
        .mentionable_users(repo, "member-99")
        .await
        .unwrap()
        .iter()
        .any(|u| u.reviewer_id() == "fixture-account-99"));
    forge
        .reviewers()
        .unwrap()
        .set_requested_reviewers(&key, &["fixture-account-99".into()])
        .await
        .unwrap();
    assert_eq!(
        forge
            .fetch_change_request(&key)
            .await
            .unwrap()
            .requested_reviewers[0]
            .reviewer_id(),
        "fixture-account-99"
    );
    let duplicates = forge.mentionable_users(repo, "perch").await.unwrap();
    assert_eq!(duplicates.iter().filter(|u| u.login == "perch").count(), 2);
    assert!(matches!(
        forge
            .reviewers()
            .unwrap()
            .set_requested_reviewers(&key, &["perch".into()])
            .await,
        Err(ForgeError::InvalidRequest(_))
    ));
    let users = forge
        .mentionable_users(repo, "Fixture Reviewer")
        .await
        .unwrap();
    assert_eq!(users[0].reviewer_id(), "mock-account-2");
    forge
        .reviewers()
        .unwrap()
        .set_requested_reviewers(&key, &["mock-account-2".into()])
        .await
        .unwrap();
    assert_eq!(
        forge
            .fetch_change_request(&key)
            .await
            .unwrap()
            .requested_reviewers[0]
            .reviewer_id(),
        "mock-account-2"
    );
    assert_change_draft_toggle(forge, &key).await;
    perch_forge_conformance::assert_change_description_update(
        forge,
        &key,
        "Keep the existing reviewer",
    )
    .await;
    assert_eq!(
        forge
            .fetch_change_request(&key)
            .await
            .unwrap()
            .requested_reviewers[0]
            .reviewer_id(),
        "mock-account-2"
    );
    let profile = forge.profile("mock-account-2").await.unwrap().unwrap();
    assert!(!profile.avatar_url.is_empty());
    let participants = forge
        .participants()
        .unwrap()
        .fetch_participants(&[(repo.clone(), ItemKind::PullRequest, key.number)])
        .await
        .unwrap();
    assert!(participants[0].1.iter().any(|p| p.login == "reviewer"));
    let query = BrowseQuery {
        text: Some(uid.to_string()),
        involvement: Involvement::AuthoredByMe,
        ..Default::default()
    };
    assert!(forge
        .browse(&query, None)
        .await
        .unwrap()
        .hits
        .iter()
        .any(|h| h.number == key.number));
    let merged = assert_merge_contract(forge.merges().unwrap(), &key, opts).await;
    assert!(forge
        .fetch_discussion(&key)
        .await
        .unwrap()
        .events
        .iter()
        .any(|event| matches!(event.kind, perch_core::PullEventKind::Merged)));
    let open_query = BrowseQuery {
        state: Some(perch_forge::FilterState::Open),
        ..query.clone()
    };
    assert!(forge
        .browse(&open_query, None)
        .await
        .unwrap()
        .hits
        .iter()
        .all(|hit| hit.repo != key.repo || hit.number != key.number));
    assert!(forge
        .fetch_timeline(&key, &[])
        .await
        .unwrap()
        .iter()
        .any(|e| matches!(e.kind, perch_core::PullEventKind::Merged)));
    for target in [
        perch_forge::preview::Target::Repository { repo: repo.clone() },
        perch_forge::preview::Target::Commit {
            repo: repo.clone(),
            sha: merged.sha.unwrap(),
        },
        perch_forge::preview::Target::Blob {
            repo: fork.clone(),
            rev: updated,
            path: "perch.txt".into(),
            line: Some(1),
            end_line: None,
        },
    ] {
        assert!(forge.link_preview(&target).await.unwrap().is_some());
    }
    let other = branch(repo, "closed", "feature");
    let second = open(repo, &other).await.unwrap();
    let second = SubjectKey::new(repo.clone(), ItemKind::PullRequest, second.number);
    assert_change_lifecycle(forge, &second, "Edited description", "reviewer").await;
    let query = BrowseQuery {
        text: Some(uid.to_string()),
        limit: Some(1),
        ..Default::default()
    };
    perch_forge_conformance::assert_browse_pagination(
        forge,
        &query,
        &[second.clone(), key.clone()],
    )
    .await;
    let source = branch(repo, "squash", &base);
    let squash = open(repo, &source).await.unwrap();
    let squash_sha = files
        .commit_file(
            repo,
            &source,
            &squash.head_sha,
            "perch.txt",
            "squashed\n",
            "Squash source",
        )
        .await
        .unwrap();
    let squash_key = SubjectKey::new(repo.clone(), ItemKind::PullRequest, squash.number);
    assert_merge_contract(
        forge.merges().unwrap(),
        &squash_key,
        MergeOptions {
            head_sha: squash_sha,
            method: MergeMethod::Squash,
            auto_merge: false,
            admin_bypass: false,
            delete_source_branch: false,
            commit_message: None,
        },
    )
    .await;
    let archive = forge
        .history()
        .unwrap()
        .history_page(repo, HistoryStream::Items, None, None)
        .await
        .unwrap();
    assert!(archive.subjects.iter().any(|s| s.number == second.number));
    let archived = forge
        .history()
        .unwrap()
        .fetch_history_subject(
            repo,
            repo,
            perch_core::HistorySubject {
                kind: ItemKind::PullRequest,
                number: second.number,
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(archived.1.body, "Edited description");

    // Incremental history includes the watermark itself, across closed states.
    let history = forge.history().unwrap();
    assert!(!history.lists_full_history());
    let since = forge
        .fetch_change_request(&squash_key)
        .await
        .unwrap()
        .updated_at
        .unwrap();
    let recent = history
        .history_page(repo, HistoryStream::Items, Some(since), None)
        .await
        .unwrap();
    assert!(recent
        .subjects
        .iter()
        .any(|s| s.number == squash_key.number));
    assert!(!recent.subjects.iter().any(|s| s.number == second.number));

    // A newer declined PR on the very same branch must not shadow its open PR.
    let active = open(repo, &other).await.unwrap();
    let alternate_base = branch(repo, "alternate-target", "main");
    let newer = forge
        .create_change_request(CreateChangeRequest {
            repo: repo.clone(),
            head_repo: Some(repo.clone()),
            base_branch: alternate_base,
            head_branch: other.clone(),
            title: format!("Alternate target {uid}"),
            body: String::new(),
            draft: false,
        })
        .await
        .unwrap();
    let newer = SubjectKey::new(repo.clone(), ItemKind::PullRequest, newer.number);
    forge
        .change_state()
        .unwrap()
        .set_change_state(&newer, perch_forge::ChangeStateAction::Close)
        .await
        .unwrap();
    assert!(matches!(
        forge.find_change_for_branch(repo, repo, &other, None).await.unwrap(),
        perch_forge::Conditional::Changed { value: Some(pr), .. } if pr.number == active.number
    ));
}
