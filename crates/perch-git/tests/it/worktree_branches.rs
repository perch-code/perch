//! Worktrees on branches, against a real git repository in a temp dir.
//!
//! The store expects to clone from GitHub, so these tests pre-create the
//! bare clone from a local "remote" instead. `prepare` then finds it, skips
//! cloning, and fetches from the local path the clone recorded as `origin`.
//! The pull request ref that GitHub would serve is written into the remote
//! by hand.

use std::path::PathBuf;

use perch_core::RepoKey;

use perch_git::{Preparer, Store};

use crate::support::git;

struct Fixture {
    _tmp: tempfile::TempDir,
    remote: PathBuf,
    store: Store,
    id: RepoKey,
    preparer: Preparer,
}

impl Fixture {
    fn new() -> Self {
        Self::for_repo(RepoKey::github("acme/widgets").unwrap())
    }

    fn for_repo(id: RepoKey) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let remote = tmp.path().join("remote");
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "-q", "-b", "main"]);
        std::fs::write(remote.join("a.txt"), "one\n").unwrap();
        git(&remote, &["add", "."]);
        git(&remote, &["commit", "-q", "-m", "one"]);

        let store = Store::new(tmp.path().join("store"));
        let bare = store.bare_path(&id);
        std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git(
            tmp.path(),
            &[
                "clone",
                "-q",
                "--bare",
                remote.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );

        let preparer = Preparer::new(store.clone(), None);
        Self {
            _tmp: tmp,
            remote,
            store,
            id,
            preparer,
        }
    }

    /// A new commit on the remote's main, published as pull request 7's head.
    fn push_commit(&self, name: &str) -> String {
        std::fs::write(self.remote.join(format!("{name}.txt")), name).unwrap();
        git(&self.remote, &["add", "."]);
        git(&self.remote, &["commit", "-q", "-m", name]);
        let sha = git(&self.remote, &["rev-parse", "HEAD"]);
        git(&self.remote, &["update-ref", "refs/pull/7/head", &sha]);
        sha
    }

    async fn prepare(&self, head: &str) -> perch_git::Checkout {
        self.preparer
            .prepare(&self.id, 7, head, "main", "perch/pr-7", |_| {})
            .await
            .expect("prepare")
    }

    /// Prepare against `base`, saying whether it fetched.
    async fn prepare_on(&self, head: &str, base: &str) -> (perch_git::Checkout, bool) {
        let mut fetched = false;
        let checkout = self
            .preparer
            .prepare(&self.id, 7, head, base, "perch/pr-7", |step| {
                fetched |= step == perch_git::Step::Fetching;
            })
            .await
            .expect("prepare");
        (checkout, fetched)
    }

    fn bare(&self) -> PathBuf {
        self.store.bare_path(&self.id)
    }

    fn branches(&self) -> String {
        git(&self.bare(), &["branch", "--list", "perch/*"])
    }
}

#[tokio::test]
async fn a_fresh_worktree_is_created_on_its_own_branch() {
    let f = Fixture::new();
    let head = f.push_commit("pr");

    let checkout = f.prepare(&head).await;

    assert_eq!(checkout.branch, "perch/pr-7");
    assert_eq!(checkout.head_sha, head);
    assert_eq!(checkout.stale, None);
    assert!(checkout.worktree.join("a.txt").is_file());
    assert_eq!(
        git(&checkout.worktree, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "perch/pr-7",
        "HEAD is attached to the branch, not detached"
    );
    assert!(f.branches().contains("perch/pr-7"), "{}", f.branches());
}

#[tokio::test]
async fn a_head_github_never_published_is_fetched_by_commit() {
    // GitHub sometimes serves only `refs/pull/N/merge` for a new pull
    // request; the head is still reachable on its branch.
    let f = Fixture::new();
    git(&f.remote, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(f.remote.join("pr.txt"), "pr").unwrap();
    git(&f.remote, &["add", "."]);
    git(&f.remote, &["commit", "-q", "-m", "pr"]);
    let head = git(&f.remote, &["rev-parse", "HEAD"]);
    git(&f.remote, &["checkout", "-q", "main"]);

    let checkout = f.prepare(&head).await;

    assert_eq!(checkout.head_sha, head);
    assert!(checkout.worktree.join("pr.txt").is_file());
    assert!(f.preparer.has_pull(&f.bare(), 7, &head, "main").await);
}

#[tokio::test]
async fn opening_again_reuses_the_directory() {
    let f = Fixture::new();
    let head = f.push_commit("pr");

    let first = f.prepare(&head).await;
    let marker = first.worktree.join(".perch-marker");
    // A file git does not know about, so the second prepare is asked to
    // leave the directory alone rather than recreate it.
    std::fs::write(&marker, "here").unwrap();

    let second = f.prepare(&head).await;
    assert_eq!(first.worktree, second.worktree);
    assert!(marker.exists(), "the directory was recreated, not reused");
}

#[tokio::test]
async fn opening_a_head_already_fetched_does_not_fetch_again() {
    let f = Fixture::new();
    let head = f.push_commit("pr");
    let (_, fetched) = f.prepare_on(&head, "main").await;
    assert!(fetched, "the first open fetches");

    // With the remote gone, a fetch would fail.
    std::fs::rename(&f.remote, f.remote.with_extension("gone")).unwrap();
    let (checkout, fetched) = f.prepare_on(&head, "main").await;
    assert!(!fetched);
    assert_eq!(checkout.head_sha, head);
}

#[tokio::test]
async fn a_retargeted_pull_request_fetches_its_new_base() {
    let f = Fixture::new();
    let first = git(&f.remote, &["rev-parse", "HEAD"]);
    git(&f.remote, &["branch", "old", &first]);
    let head = f.push_commit("pr");

    let (on_main, _) = f.prepare_on(&head, "main").await;
    assert_eq!(on_main.merge_base, head, "main has the head");

    let (on_old, fetched) = f.prepare_on(&head, "old").await;
    assert!(fetched, "a new base is fetched though the head is the same");
    assert_eq!(on_old.merge_base, first);

    let (back, fetched) = f.prepare_on(&head, "main").await;
    assert!(
        fetched,
        "the old base's ref is not what refs/perch/base holds now"
    );
    assert_eq!(back.merge_base, head);
}

#[tokio::test]
async fn fetch_change_base_refreshes_base_without_moving_pull_head() {
    let f = Fixture::new();
    git(&f.remote, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(f.remote.join("pr.txt"), "pr1\n").unwrap();
    git(&f.remote, &["add", "."]);
    git(&f.remote, &["commit", "-q", "-m", "pr1"]);
    let head1 = git(&f.remote, &["rev-parse", "HEAD"]);
    git(&f.remote, &["update-ref", "refs/pull/7/head", &head1]);

    f.prepare(&head1).await;

    // Advance both main and refs/pull/7/head on the remote.
    std::fs::write(f.remote.join("pr.txt"), "pr2\n").unwrap();
    git(&f.remote, &["commit", "-qam", "pr2"]);
    let head2 = git(&f.remote, &["rev-parse", "HEAD"]);
    git(&f.remote, &["update-ref", "refs/pull/7/head", &head2]);

    git(&f.remote, &["checkout", "-q", "main"]);
    std::fs::write(f.remote.join("main.txt"), "moved\n").unwrap();
    git(&f.remote, &["add", "."]);
    git(&f.remote, &["commit", "-q", "-m", "moved"]);
    let base2 = git(&f.remote, &["rev-parse", "HEAD"]);

    assert!(!f.preparer.has_commit(&f.bare(), &base2).await);

    f.preparer
        .fetch_change_base(&f.id, &f.bare(), "origin", 7, "main")
        .await
        .expect("fetch_change_base");

    assert!(f.preparer.has_commit(&f.bare(), &base2).await);
    assert_eq!(git(&f.bare(), &["rev-parse", "refs/perch/base/7"]), base2);
    assert_eq!(
        git(&f.bare(), &["rev-parse", "refs/perch/pull/7/head"]),
        head1,
        "fetch_change_base must leave refs/perch/pull/<n>/head untouched"
    );

    // Invalid or flag-like OIDs are rejected before spawning git.
    assert!(f
        .preparer
        .fetch_commit(&f.id, &f.bare(), "origin", "--upload-pack=evil")
        .await
        .is_err());
    assert!(f
        .preparer
        .fetch_commit(&f.id, &f.bare(), "origin", "not-a-sha")
        .await
        .is_err());
}

/// Opening a pull request while a review refreshes its base: both write
/// `refs/perch/base/<n>`, and git fails the fetch that finds it moved.
#[tokio::test]
async fn a_base_refresh_does_not_fail_an_open_running_beside_it() {
    let f = Fixture::new();
    let head = git(&f.remote, &["rev-parse", "HEAD"]);
    git(&f.remote, &["update-ref", "refs/pull/7/head", &head]);
    f.prepare(&head).await;
    let bare = f.bare();
    let spec = perch_core::ChangeRefSpec::new(Some("refs/pull/7/head".into()), "").unwrap();

    for round in 0..10 {
        let message = format!("round {round}");
        git(
            &f.remote,
            &["commit", "-q", "--allow-empty", "-m", &message],
        );
        let (opened, first, second) = tokio::join!(
            f.preparer
                .fetch_change(&f.id, &bare, "origin", 7, &spec, "main"),
            f.preparer
                .fetch_change_base(&f.id, &bare, "origin", 7, "main"),
            f.preparer
                .fetch_change_base(&f.id, &bare, "origin", 7, "main"),
        );
        opened.expect("the open's fetch");
        first.expect("a base refresh");
        second.expect("another base refresh");
    }
}

#[tokio::test]
async fn checkout_uses_the_fetched_ref_when_the_forge_advertises_no_sha_or_an_older_sha() {
    let f = Fixture::new();
    let published = f.push_commit("first");
    assert_eq!(f.prepare("").await.head_sha, published);

    let snapshot = f.push_commit("snapshot");
    let latest = f.push_commit("advanced");
    assert_eq!(f.prepare(&snapshot).await.head_sha, latest);
}

#[tokio::test]
async fn a_clean_worktree_follows_a_moved_head() {
    let f = Fixture::new();
    let one = f.push_commit("pr");
    f.prepare(&one).await;

    let two = f.push_commit("more");
    let checkout = f.prepare(&two).await;

    assert_eq!(checkout.head_sha, two);
    assert_eq!(checkout.stale, None);
    assert_eq!(git(&checkout.worktree, &["rev-parse", "HEAD"]), two);
    assert_eq!(
        git(&f.bare(), &["rev-parse", "refs/heads/perch/pr-7"]),
        two,
        "the branch moved with the reset"
    );
}

#[tokio::test]
async fn a_dirty_worktree_is_left_alone_and_says_so() {
    let f = Fixture::new();
    let one = f.push_commit("pr");
    let checkout = f.prepare(&one).await;
    std::fs::write(checkout.worktree.join("scratch.txt"), "work in progress").unwrap();

    let two = f.push_commit("more");
    let kept = f.prepare(&two).await;

    assert_eq!(kept.head_sha, one, "the older head is what is on disk");
    assert_eq!(kept.stale.as_deref(), Some(two.as_str()));
    assert!(
        kept.worktree.join("scratch.txt").exists(),
        "the uncommitted file survived"
    );

    // Once the work is gone, the next open catches up.
    std::fs::remove_file(kept.worktree.join("scratch.txt")).unwrap();
    let caught_up = f.prepare(&two).await;
    assert_eq!(caught_up.head_sha, two);
    assert_eq!(caught_up.stale, None);
}

#[tokio::test]
async fn dirt_means_any_change_including_untracked_files() {
    let f = Fixture::new();
    let head = f.push_commit("pr");
    let checkout = f.prepare(&head).await;

    assert!(!f.preparer.is_dirty(&checkout.worktree).await.unwrap());
    std::fs::write(checkout.worktree.join("new.txt"), "x").unwrap();
    assert!(f.preparer.is_dirty(&checkout.worktree).await.unwrap());
    // Even where the reader's config hides untracked files from status.
    git(
        &checkout.worktree,
        &["config", "status.showUntrackedFiles", "no"],
    );
    assert!(f.preparer.is_dirty(&checkout.worktree).await.unwrap());
}

#[tokio::test]
async fn archiving_keeps_the_branch_and_restoring_needs_no_clone() {
    let f = Fixture::new();
    let head = f.push_commit("pr");
    let checkout = f.prepare(&head).await;

    f.preparer
        .remove_worktree(&f.bare(), &checkout.worktree, "perch/pr-7")
        .await
        .unwrap();
    assert!(!checkout.worktree.exists());
    assert!(
        f.branches().contains("perch/pr-7"),
        "archiving must keep the branch: {}",
        f.branches()
    );
    assert!(
        !git(&f.bare(), &["worktree", "list"]).contains("perch-pr-7"),
        "git's record of the directory was pruned"
    );

    // Restore: the branch already exists, so it is checked out as-is.
    let restored = f.prepare(&head).await;
    assert_eq!(restored.worktree, checkout.worktree);
    assert!(restored.worktree.join("a.txt").is_file());
    assert_eq!(
        git(&restored.worktree, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "perch/pr-7"
    );
}

#[tokio::test]
async fn a_saved_mixed_case_worktree_path_is_authoritative() {
    let f = Fixture::new();
    let head = f.push_commit("pr");
    let original = f.prepare(&head).await;
    let saved = original
        .worktree
        .with_file_name("Acme__WIDGETS__perch-pr-7");
    git(
        &f.bare(),
        &[
            "worktree",
            "move",
            original.worktree.to_str().unwrap(),
            saved.to_str().unwrap(),
        ],
    );
    std::fs::write(saved.join("kept.txt"), "untracked").unwrap();
    let checkout = f
        .preparer
        .prepare_after(
            &f.id,
            7,
            &head,
            "main",
            "perch/pr-7",
            None,
            Some(&saved),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(checkout.worktree, saved);
    assert!(!original.worktree.exists());
    assert_eq!(
        std::fs::read_to_string(saved.join("kept.txt")).unwrap(),
        "untracked"
    );
}

#[tokio::test]
async fn reviews_recover_mixed_case_and_unbounded_checkouts_without_a_saved_path() {
    let project = "Frame".repeat(25);
    for (repo, old_slug) in [
        (
            RepoKey::github("acme/widgets").unwrap(),
            "Acme__Widgets".to_owned(),
        ),
        (
            RepoKey::new("gitlab", &format!("Acme/{project}")).unwrap(),
            format!("gitlab__Acme%2F{project}"),
        ),
    ] {
        let f = Fixture::for_repo(repo);
        let head = f.push_commit("pr");
        let checkout = f.prepare(&head).await;
        let original = f
            .store
            .worktrees_dir()
            .join(format!("{old_slug}__perch-pr-7"));
        git(
            &f.bare(),
            &[
                "worktree",
                "move",
                checkout.worktree.to_str().unwrap(),
                original.to_str().unwrap(),
            ],
        );
        std::fs::write(original.join("edits.txt"), "unfinished").unwrap();
        assert_eq!(f.store.worktree_path(&f.id, "perch/pr-7"), original);
        // A different configured root also has to find the registered old checkout.
        let preparer = Preparer::new(
            f.store
                .clone()
                .with_worktrees_dir(Some(f._tmp.path().join("new-root"))),
            None,
        );
        let reopened = preparer
            .prepare(&f.id, 7, &head, "main", "perch/pr-7", |_| {})
            .await
            .unwrap();
        assert_eq!(reopened.worktree, original);
        assert_eq!(
            std::fs::read_to_string(original.join("edits.txt")).unwrap(),
            "unfinished"
        );
    }
}

#[tokio::test]
async fn reviews_reuse_existing_checkouts_and_restore_into_the_configured_directory() {
    let f = Fixture::new();
    let head = f.push_commit("pr");
    let original = f.prepare(&head).await;
    let dir = f._tmp.path().join("shared-worktrees");
    let store = f.store.clone().with_worktrees_dir(Some(dir.clone()));
    let preparer = Preparer::new(store, None);

    let reopened = preparer
        .prepare(&f.id, 7, &head, "main", "perch/pr-7", |_| {})
        .await
        .unwrap();
    assert_eq!(reopened.worktree, original.worktree);
    preparer
        .remove_worktree(&f.bare(), &original.worktree, "perch/pr-7")
        .await
        .unwrap();

    let destination = dir.join("acme__widgets__perch-pr-7");
    std::fs::create_dir_all(&destination).unwrap();
    std::fs::write(destination.join("keep.txt"), "keep").unwrap();
    let error = preparer
        .prepare(&f.id, 7, &head, "main", "perch/pr-7", |_| {})
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already occupied"));
    assert!(destination.join("keep.txt").is_file());
    std::fs::remove_dir_all(&destination).unwrap();

    let restored = preparer
        .prepare(&f.id, 7, &head, "main", "perch/pr-7", |_| {})
        .await
        .unwrap();
    assert_eq!(restored.worktree, destination);
    assert!(restored.worktree.join("a.txt").is_file());
    assert_eq!(
        f.prepare(&head).await.worktree.canonicalize().unwrap(),
        destination.canonicalize().unwrap()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn reviews_keep_the_configured_path_when_git_canonicalizes_it() {
    let f = Fixture::new();
    let head = f.push_commit("pr");
    let actual = f._tmp.path().join("actual");
    let alias = f._tmp.path().join("alias");
    std::fs::create_dir(&actual).unwrap();
    std::os::unix::fs::symlink(&actual, &alias).unwrap();
    let store = f.store.clone().with_worktrees_dir(Some(alias.clone()));
    let preparer = Preparer::new(store, None);

    for _ in 0..2 {
        let checkout = preparer
            .prepare(&f.id, 7, &head, "main", "perch/pr-7", |_| {})
            .await
            .unwrap();
        assert_eq!(checkout.worktree, alias.join("acme__widgets__perch-pr-7"));
    }
}

#[tokio::test]
async fn a_replacement_at_the_old_path_does_not_block_restoring_a_review() {
    let f = Fixture::new();
    let head = f.push_commit("pr");
    let old = f.prepare(&head).await.worktree;
    git(&f.bare(), &["worktree", "lock", old.to_str().unwrap()]);
    std::fs::remove_dir_all(&old).unwrap();
    git(
        &f.remote,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "foreign",
            old.to_str().unwrap(),
        ],
    );
    let store = f
        .store
        .clone()
        .with_worktrees_dir(Some(f._tmp.path().join("shared")));
    let destination = store.worktree_path(&f.id, "perch/pr-7");
    let preparer = Preparer::new(store, None);

    assert!(preparer
        .remove_worktree(&f.bare(), &old, "perch/pr-7")
        .await
        .is_err());
    let error = preparer
        .prepare(&f.id, 7, &head, "main", "perch/pr-7", |_| {})
        .await
        .unwrap_err();
    assert!(error.to_string().contains("locked"));
    git(&f.bare(), &["worktree", "unlock", old.to_str().unwrap()]);
    let restored = preparer
        .prepare(&f.id, 7, &head, "main", "perch/pr-7", |_| {})
        .await
        .unwrap();
    assert_eq!(restored.worktree, destination);
    assert_eq!(git(&old, &["branch", "--show-current"]), "foreign");
    assert!(old.join("pr.txt").is_file());
    preparer
        .remove_worktree(&f.bare(), &destination, "perch/pr-7")
        .await
        .unwrap();
    preparer
        .delete_branch(&f.bare(), "perch/pr-7")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_replaced_saved_path_does_not_hide_a_valid_checkout() {
    let f = Fixture::new();
    let head = f.push_commit("pr");
    let old = f.prepare(&head).await.worktree;
    let store = f
        .store
        .clone()
        .with_worktrees_dir(Some(f._tmp.path().join("shared")));
    let destination = store.worktree_path(&f.id, "perch/pr-7");
    git(
        &f.bare(),
        &[
            "worktree",
            "add",
            "--force",
            destination.to_str().unwrap(),
            "perch/pr-7",
        ],
    );
    std::fs::remove_dir_all(&old).unwrap();
    git(
        &f.remote,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "foreign",
            old.to_str().unwrap(),
        ],
    );

    let preparer = Preparer::new(store, None);
    let checkout = preparer
        .prepare_after(
            &f.id,
            7,
            &head,
            "main",
            "perch/pr-7",
            None,
            Some(&old),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(checkout.worktree, destination);
    assert_eq!(git(&old, &["branch", "--show-current"]), "foreign");
}

#[tokio::test]
async fn forgetting_deletes_the_branch() {
    let f = Fixture::new();
    let head = f.push_commit("pr");
    let checkout = f.prepare(&head).await;
    f.preparer
        .remove_worktree(&f.bare(), &checkout.worktree, "perch/pr-7")
        .await
        .unwrap();

    f.preparer
        .delete_branch(&f.bare(), "perch/pr-7")
        .await
        .unwrap();
    assert!(!f.branches().contains("perch/pr-7"));
}

#[tokio::test]
async fn every_directory_is_listed_whether_or_not_it_is_known() {
    let f = Fixture::new();
    let head = f.push_commit("pr");
    let checkout = f.prepare(&head).await;
    let stray = f
        .store
        .worktrees_dir()
        .join("acme__widgets__old-commit-layout");
    std::fs::create_dir_all(&stray).unwrap();

    let mut dirs = f.preparer.worktree_dirs();
    dirs.sort();
    let mut expected = vec![checkout.worktree.clone(), stray];
    expected.sort();
    assert_eq!(dirs, expected);
}

#[tokio::test]
async fn a_clean_worktree_with_a_commit_of_its_own_is_not_reset() {
    let f = Fixture::new();
    let one = f.push_commit("pr");
    let checkout = f.prepare(&one).await;
    std::fs::write(checkout.worktree.join("mine.txt"), "mine").unwrap();
    git(&checkout.worktree, &["add", "."]);
    git(&checkout.worktree, &["commit", "-q", "-m", "mine"]);
    let mine = git(&checkout.worktree, &["rev-parse", "HEAD"]);

    // Nothing moved on GitHub: the reader's commit is still not the head.
    let same = f.prepare(&one).await;
    assert_eq!(same.head_sha, mine);
    assert_eq!(same.stale.as_deref(), Some(one.as_str()));

    let two = f.push_commit("more");
    let kept = f.prepare(&two).await;
    assert_eq!(
        kept.head_sha, mine,
        "the unpushed commit is still checked out"
    );
    assert_eq!(kept.stale.as_deref(), Some(two.as_str()));
    assert_eq!(git(&kept.worktree, &["rev-parse", "HEAD"]), mine);
}

#[tokio::test]
async fn a_clean_worktree_follows_a_force_push() {
    let f = Fixture::new();
    let base = git(&f.remote, &["rev-parse", "HEAD"]);
    let one = f.push_commit("pr");
    f.prepare(&one).await;

    // Rewrite the pull request: the old head is behind nothing new.
    git(&f.remote, &["reset", "-q", "--hard", &base]);
    let rewritten = f.push_commit("rewritten");
    let checkout = f.prepare(&rewritten).await;

    assert_eq!(checkout.head_sha, rewritten);
    assert_eq!(checkout.stale, None);
    assert_eq!(git(&checkout.worktree, &["rev-parse", "HEAD"]), rewritten);
}

#[tokio::test]
async fn commits_only_on_counts_what_deleting_the_branch_loses() {
    let f = Fixture::new();
    let main = git(&f.bare(), &["rev-parse", "refs/heads/main"]);
    let cut = f
        .preparer
        .cut_branch(&f.bare(), &f.id, "chris/work", &main, &[])
        .await
        .unwrap();
    assert_eq!(
        f.preparer
            .commits_only_on(&f.bare(), &cut.branch)
            .await
            .unwrap(),
        0
    );

    for name in ["one", "two"] {
        std::fs::write(cut.worktree.join(name), name).unwrap();
        git(&cut.worktree, &["add", "."]);
        git(&cut.worktree, &["commit", "-q", "-m", name]);
    }
    assert_eq!(
        f.preparer
            .commits_only_on(&f.bare(), &cut.branch)
            .await
            .unwrap(),
        2,
        "the worktree's own HEAD does not count as holding them"
    );
    // Nor does a Work run's record, a commit on top of HEAD that is
    // dropped with the item.
    f.preparer
        .record_worktree(&cut.worktree, "refs/perch/runs/r1/after", "after r1")
        .await
        .unwrap();
    assert_eq!(
        f.preparer
            .commits_only_on(&f.bare(), &cut.branch)
            .await
            .unwrap(),
        2,
        "a run's record does not count as holding them"
    );
    // Nor does a record an older Perch left under `walkthroughs/`.
    f.preparer
        .record_worktree(&cut.worktree, "refs/perch/walkthroughs/x/w1", "old record")
        .await
        .unwrap();
    assert_eq!(
        f.preparer
            .commits_only_on(&f.bare(), &cut.branch)
            .await
            .unwrap(),
        2,
        "an old record does not count as holding them"
    );

    // Another branch at the first commit keeps it.
    git(&cut.worktree, &["branch", "keep", "HEAD~1"]);
    assert_eq!(
        f.preparer
            .commits_only_on(&f.bare(), &cut.branch)
            .await
            .unwrap(),
        1
    );
    // So does a ref of Perch's own, such as a pull request's head.
    let head = git(&cut.worktree, &["rev-parse", "HEAD"]);
    git(&f.bare(), &["update-ref", "refs/perch/pull/9/head", &head]);
    assert_eq!(
        f.preparer
            .commits_only_on(&f.bare(), &cut.branch)
            .await
            .unwrap(),
        0
    );
    assert!(f.preparer.has_branch(&f.bare(), &cut.branch).await.unwrap());
    assert!(!f.preparer.has_branch(&f.bare(), "nope").await.unwrap());
}
