use super::*;

// The config reload separately probes each account's viewer in the background.
fn subject_requests(paths: &Mutex<Vec<String>>) -> Vec<String> {
    paths
        .lock()
        .unwrap()
        .iter()
        .filter(|p| p.as_str() != "/user")
        .cloned()
        .collect()
}

fn gitlab_config(server: &str) -> Config {
    Config::parse(&format!(
        "[forge.providers.lab]\nkind = 'gitlab'\nhost = 'lab.test'\napi_url = '{server}'\ngraphql_url = '{server}/graphql'\n[forge.providers.lab.auth]\ntoken = 'fixture'\n"
    ))
    .unwrap()
}

fn lab_mr(number: u64) -> PullRequest {
    let mut mr = pull_request(number);
    mr.repo = RepoKey::new("lab.test", "team/service").unwrap();
    mr.head_repo = Some(mr.repo.clone());
    mr.html_url = format!("https://lab.test/team/service/-/merge_requests/{number}");
    mr
}

#[tokio::test]
async fn sweep_groups_accounts_and_uses_each_returned_subject_once() {
    let dir = tempfile::tempdir().unwrap();
    let (public, github_requests) = serve_by_body(|_, path, _, query| {
        if path != "/graphql" {
            return ("404 Not Found", "{}".into());
        }
        assert!(query.contains("n7:") && query.contains("n8:"));
        let open =
            serde_json::json!({"__typename":"PullRequest","pull_state":"OPEN","is_draft":false});
        (
            "200 OK",
            serde_json::json!({"data":{"r0":{"n7":open, "n8":open}}}).to_string(),
        )
    });
    let (lab, lab_requests) = serve_by_path(|path| {
        if path == "/projects/team%2Fservice/merge_requests/7?with_labels_details=true" {
            let result = serde_json::json!({
                "iid":7, "state":"merged", "merged_at":"2026-09-19T00:00:00Z",
                "merged_by":{"username":"merger"}
            });
            ("200 OK", result.to_string())
        } else {
            ("404 Not Found", "{}".into())
        }
    });
    let (ctx, _) = ctx(dir.path(), &public, &[]);
    ctx.replace_config(gitlab_config(&lab));
    let mut gh_mr = store_pull(&ctx, 7);
    let mut second_pr = store_pull(&ctx, 8);
    let mut inaccessible = store_pull_snapshot(&ctx, lab_mr(8));
    let mut merged = store_pull_snapshot(&ctx, lab_mr(7));
    for item in [&mut gh_mr, &mut second_pr, &mut inaccessible, &mut merged] {
        item.pinned_at = Some(Timestamp::now());
        ctx.with_cache(|c| c.update_item(item)).unwrap().unwrap();
    }
    refresh_item_states(&ctx).await;

    assert!(ctx
        .item(&gh_mr.id)
        .unwrap()
        .pull_request()
        .unwrap()
        .is_open());
    assert!(ctx
        .item(&inaccessible.id)
        .unwrap()
        .pull_request()
        .unwrap()
        .is_open());
    let lab_item = ctx.item(&merged.id).unwrap();
    let updated = lab_item.pull_request().unwrap();
    assert!(updated.merged && updated.merged_at.is_some());
    assert_eq!(updated.merged_by.as_deref(), Some("merger"));
    assert_eq!(updated.title, merged.pull_request().unwrap().title);
    let mut paths = subject_requests(&lab_requests);
    paths.sort();
    assert_eq!(
        paths,
        [
            "/projects/team%2Fservice/merge_requests/7?with_labels_details=true",
            "/projects/team%2Fservice/merge_requests/8?with_labels_details=true"
        ]
    );
    assert_eq!(subject_requests(&github_requests), ["/graphql"]);
}

#[tokio::test]
async fn recheck_throttles_only_the_account_that_reported_a_rate_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (public, github_requests) = serve_by_path(|path| match path {
        "/repos/a/b/pulls/9" => ("200 OK", opened_pull(9, "h", "open")),
        _ => ("404 Not Found", "{}".into()),
    });
    let (lab, lab_requests) = serve("429 Too Many Requests", "{}");
    let (ctx, _) = ctx(dir.path(), &public, &[]);
    ctx.replace_config(gitlab_config(&lab));
    for (index, item) in [
        store_pull_snapshot(&ctx, lab_mr(7)),
        store_pull_snapshot(&ctx, lab_mr(8)),
        store_pull(&ctx, 9),
    ]
    .iter()
    .enumerate()
    {
        let window = (index + 1) as WindowId;
        ctx.views.lock().unwrap().push(View::new(window));
        open_in_slot(&ctx.for_window(window), item);
    }

    recheck_open_subjects(&ctx).await;

    assert_eq!(
        subject_requests(&lab_requests),
        ["/projects/team%2Fservice/merge_requests/7?with_labels_details=true"]
    );
    assert_eq!(subject_requests(&github_requests), ["/repos/a/b/pulls/9"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn gitlab_fast_open_shows_the_cached_mr_before_io_then_reopens_offline_and_refetches() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Once,
    };

    let dir = tempfile::tempdir().unwrap();
    let (public, public_requests) = serve("404 Not Found", "{}");
    let (ctx, events) = ctx(dir.path(), &public, &[]);
    let (kept, head) = clone_with_pull(&ctx, dir.path());
    let repo = RepoKey::new("lab.test", "team/service").unwrap();
    let source = dir.path().join("source");
    git(
        &source,
        &["update-ref", "refs/merge-requests/3/head", &head],
    );
    git(&source, &["update-ref", "-d", "refs/pull/3/head"]);
    let bare = ctx.preparer.store().bare_path(&repo);
    std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
    git(
        &source,
        &["clone", "-q", "--bare", ".", bare.to_str().unwrap()],
    );

    let (release, held) = mpsc::channel();
    let first = Once::new();
    let refetch = Arc::new(AtomicBool::new(false));
    let refreshed = refetch.clone();
    let live_head = head.clone();
    let (lab, _) = serve_by_path(move |path| match path.split('?').next().unwrap() {
        "/projects/team%2Fservice/merge_requests/3" => {
            first.call_once(|| {
                held.recv_timeout(Duration::from_secs(15))
                    .expect("release MR read")
            });
            let title = if refreshed.load(Ordering::SeqCst) {
                "refetched MR"
            } else {
                "live MR"
            };
            ("200 OK", serde_json::json!({"iid":3,"state":"opened","title":title,"sha":live_head,"source_branch":"feature","target_branch":"main"}).to_string())
        }
        "/projects/team%2Fservice/merge_requests/3/approvals" => ("200 OK", "{}".into()),
        "/projects/team%2Fservice/merge_requests/3/discussions"
        | "/projects/team%2Fservice/merge_requests/3/pipelines"
        | "/projects/team%2Fservice/merge_requests/3/reviewers" => ("200 OK", "[]".into()),
        _ => ("404 Not Found", "{}".into()),
    });
    let config = gitlab_config(&lab);
    ctx.replace_config(config.clone());
    serve_fixture_git(&ctx, &repo, &bare, &source);
    let mut snapshot = lab_mr(3);
    snapshot.head_sha = kept.clone();
    let item = store_pull_snapshot(&ctx, snapshot);
    let nav = ctx.navigation_requests.begin_current();
    let opening = {
        let ctx = ctx.clone();
        let repo = repo.clone();
        tokio::spawn(async move { open_pull_request(&ctx, repo, 3, nav).await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if events.try_iter().any(|e| matches!(e, Event::PullRequestReady { item: shown, pull_request, navigation_id } if navigation_id == nav && shown.id == item.id && pull_request.head_sha == kept)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("cached MR did not paint before the blocked API read");
    release.send(()).unwrap();
    assert!(opening.await.unwrap());
    assert!(events.try_iter().any(|e| matches!(e, Event::ReviewReady { shown_early: true, offline: false, pull_request: Some(pr), files, .. } if pr.head_sha == head && files.iter().any(|f| f.path == "three.txt"))));

    ctx.replace_config(Config::default());
    assert!(
        open_pull_request(
            &ctx,
            repo.clone(),
            3,
            ctx.navigation_requests.begin_current()
        )
        .await
    );
    assert!(events.try_iter().any(|e| matches!(e, Event::ReviewReady { offline: true, pull_request: Some(pr), files, .. } if pr.head_sha == head && files.iter().any(|f| f.path == "three.txt"))));

    refetch.store(true, Ordering::SeqCst);
    ctx.replace_config(config);
    assert!(open_pull_request(&ctx, repo, 3, ctx.navigation_requests.begin_current()).await);
    tokio::time::timeout(Duration::from_secs(5), async {
        while ctx.item(&item.id).unwrap().pull_request().unwrap().title != "refetched MR" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("reopening the GitLab checkout did not refetch its MR");
    assert!(subject_requests(&public_requests).is_empty());
}
