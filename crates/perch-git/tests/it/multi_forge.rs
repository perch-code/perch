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
fn remote_authorities_preserve_port_and_ipv6_identity() {
    let hosts = &[
        "forge.example",
        "forge.example:8443",
        "forge.example:9443",
        "[2001:db8::1]",
        "[2001:db8::1]:8443",
    ];
    for (url, expected) in [
        (
            "https://FORGE.example:8443/Team/Repo.git",
            "forge.example:8443",
        ),
        ("https://forge.example:9443/Team/Repo", "forge.example:9443"),
        ("https://forge.example:443/Team/Repo", "forge.example"),
        (
            "ssh://git@forge.example:8443/Team/Repo.git",
            "forge.example:8443",
        ),
        (
            "ssh://git@forge.example:2222/Team/Repo.git",
            "forge.example",
        ),
        (
            "https://[2001:0db8::1]:8443/Team/Repo",
            "[2001:db8::1]:8443",
        ),
        ("ssh://git@[2001:db8::1]:2222/Team/Repo", "[2001:db8::1]"),
        ("git@[2001:db8::1]:Team/Repo.git", "[2001:db8::1]"),
        ("[2001:db8::1]:Team/Repo", "[2001:db8::1]"),
        ("git@forge.example:9443:Team/Repo.git", "forge.example:9443"),
        ("git@[2001:db8::1]:8443:Team/Repo.git", "[2001:db8::1]:8443"),
    ] {
        assert_eq!(
            repo_key_from_remote(url, hosts).unwrap().as_str(),
            format!("{expected}/Team/Repo"),
            "{url}"
        );
    }
    assert!(repo_key_from_remote("https://forge.example:444/Team/Repo", hosts).is_none());
    assert!(repo_key_from_remote("git@[2001:db8::1:Team/Repo", hosts).is_none());
    assert!(repo_key_from_remote(
        "git@forge.example:Team/Repo",
        &["forge.example:8443", "forge.example:9443"]
    )
    .is_none());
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
        store.bare_path(&gh),
        dir.path().join("repos/github.com/acme/service.git")
    );
    assert_eq!(
        store.bare_path(&gl),
        dir.path()
            .join("repos/gitlab.internal.example/org/sub/acme/service.git")
    );
    assert_ne!(
        store.worktree_path(&gh, "main"),
        store.worktree_path(&gl, "main")
    );
    assert_ne!(store.home_path(&gh), store.home_path(&gl));
}

#[tokio::test]
async fn a_failed_clone_cannot_remove_a_sibling_subgroup() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    let host = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .to_string();
    let project = RepoKey::new(&host, "org/project").unwrap();
    let child = RepoKey::new(&host, "org/project.git.partial/service").unwrap();
    let child_dir = store.bare_path(&child);
    std::fs::create_dir_all(&child_dir).unwrap();
    std::fs::write(child_dir.join("HEAD"), "ref: refs/heads/main").unwrap();
    let preparer = Preparer::new(store, None);

    assert!(preparer.ensure_bare(&project, |_| {}).await.is_err());
    assert_eq!(
        std::fs::read_to_string(child_dir.join("HEAD")).unwrap(),
        "ref: refs/heads/main"
    );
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

    let gl = RepoKey::new("gitlab", "my/service").unwrap();
    let bb = RepoKey::new("bitbucket.org", "my/service").unwrap();
    // GitLab merge-request ref
    let gl_spec = ChangeRefSpec::gitlab(42, &mr_sha).unwrap();
    preparer
        .fetch_change(&gl, &bare, remote.to_str().unwrap(), 42, &gl_spec, "main")
        .await
        .unwrap();
    assert_eq!(
        git(&bare, &["rev-parse", "refs/perch/pull/42/head"]),
        mr_sha
    );

    // Bitbucket Cloud SHA-only fallback (no primary_ref)
    let sha_spec = ChangeRefSpec::sha_only(&mr_sha).unwrap();
    preparer
        .fetch_change(&bb, &bare, remote.to_str().unwrap(), 99, &sha_spec, "main")
        .await
        .unwrap();
    assert_eq!(
        git(&bare, &["rev-parse", "refs/perch/pull/99/head"]),
        mr_sha
    );

    // A stale API object has been removed, but the source branch is
    // advertised on the same remote. The base and current tip arrive together.
    git(
        &remote,
        &["update-ref", "refs/heads/feature/moved", &mr_sha],
    );
    let moved = ChangeRefSpec::sha_only("a".repeat(40))
        .unwrap()
        .with_source(bb.clone(), "feature/moved")
        .unwrap();
    preparer
        .fetch_change(&bb, &bare, remote.to_str().unwrap(), 98, &moved, "main")
        .await
        .unwrap();
    assert_eq!(
        git(&bare, &["rev-parse", "refs/perch/pull/98/head"]),
        mr_sha
    );
    // The next change exists exclusively on the contributor's fork. The fork
    // has no main branch and the base has no branch or commit for this change.
    let fork = dir.path().join("fork.git");
    std::fs::create_dir(&fork).unwrap();
    git(&fork, &["init", "--bare"]);
    git(&work, &["commit", "--allow-empty", "-m", "fork-only"]);
    let fork_sha = git(&work, &["rev-parse", "HEAD"]);
    git(
        &work,
        &[
            "push",
            fork.to_str().unwrap(),
            "HEAD:refs/heads/feature/fork",
        ],
    );
    let fork_key = RepoKey::new("bitbucket.org", "Other/Service").unwrap();
    git(
        &bare,
        &[
            "config",
            &format!("url.{}.insteadOf", fork.display()),
            &perch_git::default_clone_url(&fork_key).unwrap(),
        ],
    );
    let fork_spec = ChangeRefSpec::sha_only(&fork_sha)
        .unwrap()
        .with_source(fork_key, "feature/fork")
        .unwrap();
    preparer
        .fetch_change(
            &bb,
            &bare,
            remote.to_str().unwrap(),
            100,
            &fork_spec,
            "main",
        )
        .await
        .unwrap();
    let error = preparer
        .fetch_change(
            &gl,
            &bare,
            remote.to_str().unwrap(),
            101,
            &fork_spec,
            "main",
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("target host"));
    assert!(git(&bare, &["for-each-ref", "refs/perch/base/101"]).is_empty());
    assert_eq!(
        git(&bare, &["rev-parse", "refs/perch/pull/100/head"]),
        fork_sha
    );
    assert_eq!(
        git(&bare, &["rev-parse", "refs/perch/base/100"]),
        git(&remote, &["rev-parse", "main"])
    );
}
