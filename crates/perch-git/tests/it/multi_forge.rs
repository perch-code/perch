//! Multi-forge git storage, remote parsing, per-host credentials, and
//! change-ref fetching across GitHub, nested GitLab groups, and Bitbucket.

use std::process::Command;

use perch_core::{ChangeRefSpec, RepoKey};
use perch_git::{forge_remote, repo_key_from_remote, Preparer, Store};

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn remote_urls_parse_nested_gitlab_and_bitbucket_paths() {
    let hosts = &["github.com", "gitlab.internal.example", "bitbucket.org"];
    assert_eq!(
        repo_key_from_remote(
            "git@gitlab.internal.example:org/storage/r2/blob-gateway-worker.git",
            hosts,
        ),
        Some(
            RepoKey::new(
                "gitlab.internal.example",
                "org/storage/r2/blob-gateway-worker"
            )
            .unwrap()
        )
    );
    assert_eq!(
        repo_key_from_remote(
            "ssh://git@gitlab.internal.example:2222/org/sub/service",
            hosts,
        ),
        Some(RepoKey::new("gitlab.internal.example", "org/sub/service").unwrap())
    );
    assert_eq!(
        repo_key_from_remote("https://bitbucket.org/my-ws/api.git", hosts),
        Some(RepoKey::new("bitbucket.org", "my-ws/api").unwrap())
    );
    assert_eq!(
        repo_key_from_remote("https://unconfigured.example/a/b.git", hosts),
        None
    );

    let remotes = vec![
        (
            "origin".to_string(),
            "git@gitlab.internal.example:me/storage/r2/worker.git".to_string(),
        ),
        (
            "upstream".to_string(),
            "git@gitlab.internal.example:org/storage/r2/worker.git".to_string(),
        ),
    ];
    let (name, key) = forge_remote(&remotes, hosts).unwrap();
    assert_eq!(name, "upstream");
    assert_eq!(key.path(), "org/storage/r2/worker");
}

#[test]
fn store_namespaces_bare_clones_and_worktrees_by_host_and_nested_path() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());

    let gh = RepoKey::github("acme/service").unwrap();
    let gl = RepoKey::new("gitlab.internal.example", "org/sub/acme/service").unwrap();

    assert_eq!(
        store.bare_path_for_key(&gh),
        dir.path().join("repos/github.com/acme/service.git")
    );
    assert_eq!(
        store.bare_path_for_key(&gl),
        dir.path()
            .join("repos/gitlab.internal.example/org/sub/acme/service.git")
    );
    assert_ne!(
        store.worktree_path_for_key(&gh, "main"),
        store.worktree_path_for_key(&gl, "main")
    );
    assert_ne!(store.home_path_for_key(&gh), store.home_path_for_key(&gl));
}

#[tokio::test]
async fn fetch_change_fetches_gitlab_merge_request_ref_and_sha_only_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let remote = dir.path().join("remote.git");
    let work = dir.path().join("work");
    let bare = dir.path().join("bare.git");
    std::fs::create_dir_all(&remote).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&bare).unwrap();

    git(&remote, &["init", "--bare", "-b", "main"]);
    git(&work, &["init", "-b", "main"]);
    std::fs::write(work.join("README.md"), "base\n").unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "base"]);
    git(
        &work,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&work, &["push", "origin", "main"]);

    git(&work, &["checkout", "-b", "feat"]);
    std::fs::write(work.join("README.md"), "mr change\n").unwrap();
    git(&work, &["commit", "-am", "mr change"]);
    let mr_sha = git(&work, &["rev-parse", "HEAD"]);
    git(
        &work,
        &["push", "origin", "HEAD:refs/merge-requests/42/head"],
    );

    git(&bare, &["init", "--bare"]);
    let preparer = Preparer::new(Store::new(dir.path().join("store")), None);

    // GitLab merge-request ref
    let gl_spec = ChangeRefSpec::gitlab(42, &mr_sha);
    preparer
        .fetch_change(&bare, remote.to_str().unwrap(), 42, &gl_spec, "main")
        .await
        .unwrap();
    assert_eq!(
        git(&bare, &["rev-parse", "refs/perch/pull/42/head"]),
        mr_sha
    );

    // Bitbucket Cloud SHA-only fallback (no primary_ref)
    let sha_spec = ChangeRefSpec::sha_only(&mr_sha);
    preparer
        .fetch_change(&bare, remote.to_str().unwrap(), 99, &sha_spec, "main")
        .await
        .unwrap();
    assert_eq!(
        git(&bare, &["rev-parse", "refs/perch/pull/99/head"]),
        mr_sha
    );
}
