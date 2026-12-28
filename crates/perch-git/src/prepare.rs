//! Turning a pull request into a checkout on disk.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::cmd::{Git, Progress};
use crate::keyed::KeyedMutex;
use crate::scan::parse_worktree_list;
use crate::store::{default_clone_url, Store};
use crate::Error;
use perch_core::RepoKey;

/// How long a clone may go without reporting progress. A clone has no
/// limit on the whole: a large repository takes as long as it takes.
const CLONE_IDLE: Duration = Duration::from_secs(120);
const FETCH_TIMEOUT: Duration = Duration::from_secs(120);
const WORKTREE_TIMEOUT: Duration = Duration::from_secs(30);
const QUERY_TIMEOUT: Duration = Duration::from_secs(30);

/// What the caller is told while a checkout is being prepared.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Cloning {
        phase: String,
        percent: Option<u8>,
    },
    Fetching,
    /// A partial clone's files for the checkout, ahead of writing them.
    Downloading {
        phase: String,
        percent: Option<u8>,
    },
    CreatingWorktree,
    ComputingDiff,
}

/// A pull request fetched before its head was known, for `prepare_after`.
#[derive(Debug, Clone, PartialEq)]
pub struct Prefetched {
    /// The head the fetch before it saw.
    previous: Option<String>,
}

/// A prepared checkout, on a branch Perch owns.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Checkout {
    pub worktree: PathBuf,
    /// The bare clone the worktree belongs to. Blob reads go here.
    pub bare: PathBuf,
    /// The local branch checked out in the worktree, such as `perch/pr-7`.
    pub branch: String,
    /// The commit actually on disk. Normally the head that was asked for;
    /// when `stale` is set, the older head the worktree was kept at.
    pub head_sha: String,
    /// Set when the pull request moved to this head but the worktree had
    /// uncommitted changes, so it was left where it was rather than reset
    /// over the top of them.
    pub stale: Option<String>,
    /// The commit the diff is taken against.
    ///
    /// This is the merge base of the base branch and the head, not the base
    /// branch tip. It is what GitHub's Files changed tab shows, and it keeps
    /// commits that landed on the base branch after the pull request opened
    /// out of the diff.
    pub merge_base: String,
}

/// A branch cut by `cut_branch`, checked out and ready to be opened.
#[derive(Debug, Clone, PartialEq)]
pub struct Cut {
    /// The name that was free: the one asked for, or it with `-2`, `-3`…
    pub branch: String,
    pub worktree: PathBuf,
}

/// A branch new work can start from, as the base picker lists it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct BaseBranch {
    /// The branch's name, without a remote: `main`, `chris/fix`.
    pub name: String,
    /// The remote it is on, for a remote-tracking branch, or one the
    /// store's clone only knows from `ls-remote`. `None` for a local one.
    pub remote: Option<String>,
}

impl BaseBranch {
    pub fn local(name: &str) -> Self {
        Self {
            name: name.to_string(),
            remote: None,
        }
    }

    pub fn on(remote: &str, name: &str) -> Self {
        Self {
            name: name.to_string(),
            remote: Some(remote.to_string()),
        }
    }

    /// `origin/fix`, or `fix` for a local branch: what git calls it in a
    /// clone that has the remote.
    pub fn label(&self) -> String {
        match &self.remote {
            Some(remote) => format!("{remote}/{}", self.name),
            None => self.name.clone(),
        }
    }
}

/// Put the base first, and list each other name once: a local branch
/// before a remote one of the same name. `refs` are `for-each-ref` names,
/// newest first.
fn order_bases(refs: &[String], remote: Option<&str>, base: &str) -> Vec<BaseBranch> {
    let mut locals = Vec::new();
    let mut remotes = Vec::new();
    for name in refs {
        if let Some(branch) = name.strip_prefix("refs/heads/") {
            locals.push(BaseBranch::local(branch));
        } else if let Some(remote) = remote {
            if let Some(branch) = name.strip_prefix(&format!("refs/remotes/{remote}/")) {
                if branch != "HEAD" {
                    remotes.push(BaseBranch::on(remote, branch));
                }
            }
        }
    }
    let mut out = Vec::new();
    // The base as the remote has it, fetched just before the cut, then as
    // the clone has it, which may be behind or ahead.
    if let Some(b) = remotes.iter().find(|b| b.name == base) {
        out.push(b.clone());
    }
    if let Some(b) = locals.iter().find(|b| b.name == base) {
        out.push(b.clone());
    }
    for b in &locals {
        if b.name != base {
            out.push(b.clone());
        }
    }
    for b in &remotes {
        if b.name != base && !locals.iter().any(|l| l.name == b.name) {
            out.push(b.clone());
        }
    }
    out
}

/// A path for an index of Perch's own beside nothing of the reader's: in
/// the temporary directory, named for the worktree and the moment.
fn tempfile_path(worktree: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    worktree.hash(&mut hasher);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    std::env::temp_dir().join(format!("perch-index-{:x}-{nanos}", hasher.finish()))
}

/// Commit a worktree as it is without touching it: an index of Perch's
/// own is filled from `HEAD` and then with every tracked and untracked
/// file that is not ignored, written as a tree, and committed with `HEAD`
/// as its parent. The worktree's own index, `HEAD` and files are as they
/// were. Nothing points at the commit, so a caller that keeps it past the
/// next `gc` gives it a ref or copies it out.
pub(crate) async fn commit_worktree(
    git: &Git,
    worktree: &Path,
    message: &str,
) -> Result<String, Error> {
    let index = tempfile_path(worktree);
    let result = commit_with_index(git, worktree, &index, message).await;
    let _ = std::fs::remove_file(&index);
    result
}

async fn commit_with_index(
    git: &Git,
    worktree: &Path,
    index: &Path,
    message: &str,
) -> Result<String, Error> {
    let env: [(&str, &std::ffi::OsStr); 5] = [
        ("GIT_INDEX_FILE", index.as_os_str()),
        ("GIT_AUTHOR_NAME", "Perch".as_ref()),
        ("GIT_AUTHOR_EMAIL", "perch@localhost".as_ref()),
        ("GIT_COMMITTER_NAME", "Perch".as_ref()),
        ("GIT_COMMITTER_EMAIL", "perch@localhost".as_ref()),
    ];
    git.run_env(Some(worktree), ["read-tree", "HEAD"], &env, QUERY_TIMEOUT)
        .await?;
    let placeholders =
        crate::sandbox::untracked_sandbox_placeholders_env(git, worktree, &env).await?;
    let mut add_args: Vec<String> = vec!["add".into(), "-A".into(), "--".into(), ".".into()];
    add_args.extend(
        placeholders
            .iter()
            .map(|path| crate::sandbox::exclude_pathspec(path)),
    );
    git.run_env(Some(worktree), &add_args, &env, WORKTREE_TIMEOUT)
        .await?;
    // A sandboxed command may have started during `git add -A` and created
    // 0-byte read-only placeholders after the pre-scan (or already removed
    // them right after `git add` hashed them). Drop any newly added empty
    // placeholder from the temporary index before writing the tree.
    if crate::sandbox::BWRAP_HOST {
        drop_staged_placeholders(git, worktree, &env).await?;
    }
    let tree = git
        .run_env(Some(worktree), ["write-tree"], &env, QUERY_TIMEOUT)
        .await?;
    // `commit.gpgSign` would otherwise ask for a key for a commit no one
    // else sees.
    let commit = git
        .run_env(
            Some(worktree),
            [
                "commit-tree",
                "--no-gpg-sign",
                tree.trim(),
                "-p",
                "HEAD",
                "-m",
                message,
            ],
            &env,
            QUERY_TIMEOUT,
        )
        .await?;
    Ok(commit.trim().to_string())
}

async fn drop_staged_placeholders(
    git: &Git,
    worktree: &Path,
    env: &[(&str, &std::ffi::OsStr)],
) -> Result<(), Error> {
    let raw = git
        .run_env(
            Some(worktree),
            [
                "diff",
                "--cached",
                "--raw",
                "--no-abbrev",
                "-z",
                "--diff-filter=A",
            ],
            env,
            QUERY_TIMEOUT,
        )
        .await?;
    let stray: Vec<String> = crate::scope::parse_raw(&raw)
        .into_iter()
        .filter(|change| {
            change.regular
                && change
                    .head_blob
                    .as_deref()
                    .is_some_and(crate::sandbox::is_empty_blob)
                && crate::sandbox::is_placeholder_name(&change.path)
                && crate::sandbox::skip_untracked_file(worktree, &change.path)
        })
        .map(|change| change.path)
        .collect();
    if stray.is_empty() {
        return Ok(());
    }
    let mut args: Vec<String> = vec!["update-index".into(), "--force-remove".into(), "--".into()];
    args.extend(stray);
    git.run_env(Some(worktree), &args, env, QUERY_TIMEOUT)
        .await?;
    Ok(())
}

/// Where `ensure_home` fetches a default branch's tip to in the bare clone.
pub fn home_ref(branch: &str) -> String {
    format!("refs/perch/home/{branch}")
}

/// The ref recording the pull/merge request head that Perch's review worktree
/// was last checked out or reset to. Kept separate from
/// `refs/perch/pull/{number}/head` so background fetches (e.g. summaries) or
/// a dirty worktree left behind on a force-push don't erase the commit a
/// subsequent clean retry compares `HEAD` against.
pub fn pull_checked_out_ref(number: u64) -> String {
    format!("refs/perch/pull/{number}/checked-out")
}

/// Where `fetch_pull` also puts a pull request's base, under a name that
/// says which branch it was fetched from. The branch name is hex so that
/// `release` and `release/1.0` never make a ref and a directory of one
/// path.
fn base_of_ref(number: u64, base_ref: &str) -> String {
    let hex: String = base_ref.bytes().map(|b| format!("{b:02x}")).collect();
    format!("refs/perch/base-of/{number}/{hex}")
}

/// The branch `git ls-remote --symref <remote> HEAD` says HEAD points at.
///
/// The line is `ref: refs/heads/<name>\tHEAD`; the sha line after it is not
/// needed. A detached remote HEAD prints no `ref:` line at all.
fn parse_symref_head(out: &str) -> Option<String> {
    out.lines().find_map(|line| {
        let rest = line.strip_prefix("ref: ")?;
        let (target, _) = rest.split_once('\t')?;
        let name = target.strip_prefix("refs/heads/")?;
        (!name.is_empty()).then(|| name.to_string())
    })
}

/// A directory removed when this is dropped, if it is still there.
struct RemoveOnDrop<'a>(&'a Path);

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0);
    }
}

/// Missing object IDs obtained from a local promisor repository.
pub struct MissingBlobs(Vec<u8>);

#[derive(Clone)]
pub struct Preparer {
    target: Option<(RepoKey, Git)>,
    sources: std::collections::BTreeMap<RepoKey, Result<Git, String>>,
    git: Git,
    store: Store,
    /// A repository's, held while its bare clone is made, so two callers
    /// that both find it missing do not clone into the same staging
    /// directory. Per repository: a large clone holds no other up.
    cloning: Arc<KeyedMutex>,
    /// A repository's, held while its home is fetched and moved, so a home
    /// brought up to date behind an open issue and one Start work needs do
    /// not race on its ref and its directory.
    homes: Arc<KeyedMutex>,
    /// Held per pull request while its refs are fetched. Git fails a fetch
    /// whose `refs/perch/base/<n>` another fetch moved under it, so an open
    /// and a base refresh take turns.
    change_fetches: Arc<KeyedMutex>,
    /// Repositories to clone without their history's file contents: see
    /// `clone_partially`.
    partial: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

/// Where the bare clone remembers its remote's default branch. A clone
/// made with `--bare` has no `refs/remotes/origin/HEAD` to say so.
const DEFAULT_BRANCH_KEY: &str = "perch.defaultBranch";

/// Only a rejected source object permits a second fetch. SSH, TLS and
/// credential failures must be returned without contacting another repository.
fn remote_rejected_object(stderr: &str, oid: &str) -> bool {
    let oid_lower = oid.to_ascii_lowercase();
    stderr.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        (lower.contains(&oid_lower) || line.contains("upload-pack"))
            && [
                "not our ref",
                "couldn't find remote ref",
                "unadvertised object",
                "not valid",
            ]
            .iter()
            .any(|text| line.contains(text))
    })
}

fn validate_branch(branch: &str) -> Result<(), Error> {
    if branch.starts_with('-')
        || perch_core::ChangeRefSpec::new(Some(format!("refs/heads/{branch}")), "").is_err()
    {
        return Err(Error::Parse("invalid Git branch name".into()));
    }
    Ok(())
}

fn validate_oid(oid: &str) -> Result<(), Error> {
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Parse("invalid Git commit OID".into()));
    }
    Ok(())
}

fn validate_change_source(target: &RepoKey, spec: &perch_core::ChangeRefSpec) -> Result<(), Error> {
    if let Some(source) = spec.source_repo() {
        if source.host() != target.host() || source.is_local() {
            return Err(Error::Parse(format!(
                "change source {source} does not belong to target host {}",
                target.host()
            )));
        }
    }
    Ok(())
}

impl Preparer {
    pub fn new(store: Store, token: Option<String>) -> Self {
        Self {
            target: None,
            sources: Default::default(),
            git: Git::new(token),
            store,
            cloning: Arc::default(),
            homes: Arc::default(),
            change_fetches: Arc::default(),
            partial: Default::default(),
        }
    }

    /// Pin managed network operations to the repository and account chosen
    /// for this action. Local git commands never inherit its credentials.
    pub fn with_transport(
        &self,
        repo: &RepoKey,
        transport: crate::RemoteTransport,
    ) -> Result<Self, Error> {
        let mut network = Git::new(None);
        network.endpoint = Some(Arc::new(crate::transport::Endpoint::new(repo, transport)?));
        Ok(Self {
            target: Some((repo.clone(), network)),
            sources: Default::default(),
            git: Git::new(None),
            ..self.clone()
        })
    }

    pub fn with_source_transport(
        &self,
        repo: &RepoKey,
        transport: crate::RemoteTransport,
    ) -> Result<Self, Error> {
        self.with_source_transport_result(repo, Ok(transport))
    }

    /// The target may already serve a private fork's commit. Save a failed
    /// credential lookup so the checkout can report it if it needs the fork.
    pub fn with_source_transport_result(
        &self,
        repo: &RepoKey,
        transport: Result<crate::RemoteTransport, String>,
    ) -> Result<Self, Error> {
        let Some((target, _)) = &self.target else {
            return Err(Error::Parse(
                "a fork transport requires a target repository".into(),
            ));
        };
        if target.host() != repo.host() || target == repo {
            return Err(Error::Parse("invalid change source repository".into()));
        }
        let network = match transport {
            Ok(transport) => {
                let mut git = Git::new(None);
                git.endpoint = Some(Arc::new(crate::transport::Endpoint::new(repo, transport)?));
                Ok(git)
            }
            Err(cause) => Err(cause),
        };
        let mut bound = self.clone();
        bound.sources.insert(repo.clone(), network);
        Ok(bound)
    }

    fn network(&self, repo: &RepoKey) -> Result<&Git, Error> {
        match &self.target {
            Some((target, network)) if target == repo => Ok(network),
            Some(_) => self
                .sources
                .get(repo)
                .ok_or_else(|| Error::Parse(format!("no Git transport selected for {repo}")))?
                .as_ref()
                .map_err(|cause| Error::Parse(format!("Could not access fork {repo}: {cause}"))),
            None => Ok(&self.git),
        }
    }

    pub fn clone_url(&self, repo: &RepoKey) -> Result<String, Error> {
        match &self.network(repo)?.endpoint {
            Some(endpoint) => Ok(endpoint.transport.clone_url.clone()),
            None => default_clone_url(repo),
        }
    }

    /// A persisted origin may use an old protocol or account. Network
    /// operations use the exact URL selected by routing. Named alternatives
    /// must resolve to it and local Git URL rewrite rules must agree.
    async fn destination(
        &self,
        network: &Git,
        cwd: Option<&Path>,
        requested: &str,
        push: bool,
    ) -> Result<String, Error> {
        if requested.is_empty()
            || requested.starts_with('-')
            || requested.contains(['\0', '\r', '\n'])
        {
            return Err(Error::Parse("invalid Git remote".into()));
        }
        let Some(endpoint) = &network.endpoint else {
            return Ok(requested.to_string());
        };
        let expected = &endpoint.transport.clone_url;
        let plain = Git::plain();
        let equivalent_url = requested.contains("://")
            && url::Url::parse(requested)
                .is_ok_and(|u| u.as_str().trim_end_matches('/') == expected);
        if requested != "origin" && requested != expected && !equivalent_url {
            if !requested
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
            {
                return Err(Error::Parse(
                    "Git remote does not match the selected repository".into(),
                ));
            }
            let mut args = vec!["remote", "get-url", "--all"];
            if push {
                args.push("--push")
            }
            args.extend(["--", requested]);
            let actual = plain.run(cwd, args, QUERY_TIMEOUT).await?;
            if actual.lines().collect::<Vec<_>>() != [expected.as_str()] {
                return Err(Error::Parse(
                    "Git remote does not match the selected repository".into(),
                ));
            }
        }
        let actual = if push {
            // Git applies pushInsteadOf to explicit push URLs too.
            let listing = plain
                .run(
                    cwd,
                    [
                        "-c",
                        &format!("remote.perch-transport-check.url={expected}"),
                        "remote",
                        "-v",
                    ],
                    QUERY_TIMEOUT,
                )
                .await?;
            let mut destinations = listing.lines().filter_map(|line| {
                line.strip_prefix("perch-transport-check\t")?
                    .strip_suffix(" (push)")
            });
            let first = destinations.next().unwrap_or("");
            if destinations.next().is_some() {
                return Err(Error::Parse("ambiguous Git push destination".into()));
            }
            first.to_string()
        } else {
            plain
                .run(
                    cwd,
                    ["ls-remote", "--get-url", "--", expected],
                    QUERY_TIMEOUT,
                )
                .await?
        };
        if actual.lines().collect::<Vec<_>>() != [expected.as_str()] {
            return Err(Error::Parse(
                "Git URL rewrite does not match the selected repository".into(),
            ));
        }
        Ok(expected.clone())
    }

    fn selected_git(&self) -> &Git {
        self.target.as_ref().map_or(&self.git, |(_, git)| git)
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Use this token for every git command from now on.
    pub fn set_token(&self, token: Option<String>) {
        if self.target.is_none() {
            self.git.set_token(token);
        }
    }

    /// Clone if needed, fetch the pull request, and put its head on
    /// `branch` in a worktree.
    ///
    /// The worktree is keyed by the branch, so opening the same pull request
    /// again finds the same directory. When its head has moved since, a
    /// clean worktree is reset to the new head; a dirty one is left alone
    /// and the checkout reports the head it did not take, so nothing
    /// anyone wrote in there is ever reset away. So is a clean one holding
    /// a commit the pull request never had: one the reader made there and
    /// has not pushed.
    pub async fn prepare(
        &self,
        id: &RepoKey,
        number: u64,
        head_sha: &str,
        base_ref: &str,
        branch: &str,
        on_step: impl FnMut(Step) + Send,
    ) -> Result<Checkout, Error> {
        self.prepare_after(id, number, head_sha, base_ref, branch, None, None, on_step)
            .await
    }

    /// Fetch the forge's change ref and base into the managed store. A named
    /// change ref can be prefetched before its head OID is known.
    pub async fn prefetch(
        &self,
        id: &RepoKey,
        number: u64,
        spec: &perch_core::ChangeRefSpec,
        base_ref: &str,
        mut on_step: impl FnMut(Step) + Send,
    ) -> Result<Prefetched, Error> {
        validate_change_source(id, spec)?;
        let bare = self.ensure_bare(id, &mut on_step).await?;
        let previous = self
            .resolve(&bare, &format!("refs/perch/pull/{number}/head"))
            .await;
        on_step(Step::Fetching);
        self.fetch_change(id, &bare, "origin", number, spec, base_ref)
            .await?;
        Ok(Prefetched { previous })
    }

    /// `prepare`, after a `prefetch` of the same pull request, or with
    /// `None` when there was none.
    #[allow(clippy::too_many_arguments)]
    pub async fn prepare_after(
        &self,
        id: &RepoKey,
        number: u64,
        head_sha: &str,
        base_ref: &str,
        branch: &str,
        prefetched: Option<Prefetched>,
        preferred_path: Option<&Path>,
        on_step: impl FnMut(Step) + Send,
    ) -> Result<Checkout, Error> {
        let spec = perch_core::ChangeRefSpec::github(number, head_sha)
            .map_err(|error| Error::Parse(error.to_string()))?;
        self.prepare_change_after(
            id,
            number,
            &spec,
            base_ref,
            branch,
            prefetched,
            preferred_path,
            on_step,
        )
        .await
    }

    /// Forge-aware variant of [`prepare_after`](Self::prepare_after) using an
    /// explicit [`perch_core::ChangeRefSpec`] supplied by the owning `Forge`.
    #[allow(clippy::too_many_arguments)]
    pub async fn prepare_change_after(
        &self,
        id: &RepoKey,
        number: u64,
        ref_spec: &perch_core::ChangeRefSpec,
        base_ref: &str,
        branch: &str,
        prefetched: Option<Prefetched>,
        preferred_path: Option<&Path>,
        mut on_step: impl FnMut(Step) + Send,
    ) -> Result<Checkout, Error> {
        validate_change_source(id, ref_spec)?;
        validate_branch(branch)?;
        validate_branch(base_ref)?;
        let head_sha = ref_spec.fallback_sha();
        let bare = self.ensure_bare(id, &mut on_step).await?;
        let pull_ref = format!("refs/perch/pull/{number}/head");
        let existing_pull = self.resolve_pull(&bare, number, base_ref).await;
        let previous = match prefetched {
            Some(prefetched) => prefetched.previous,
            None => match &existing_pull {
                Some((head, _, _)) => Some(head.clone()),
                None => self.resolve(&bare, &pull_ref).await,
            },
        };

        let fetched_head = match existing_pull {
            Some((head, base, base_of))
                if head.eq_ignore_ascii_case(head_sha) && base == base_of =>
            {
                head
            }
            _ => {
                on_step(Step::Fetching);
                self.fetch_change(id, &bare, "origin", number, ref_spec, base_ref)
                    .await?;
                // Named refs and fork branches can advance after the API snapshot, and a
                // named ref is also usable without any advertised fallback SHA.
                self.resolve(&bare, &pull_ref)
                    .await
                    .ok_or_else(|| Error::Parse(format!("no fetched head for change {number}")))?
            }
        };
        let head_sha = fetched_head.as_str();
        let checked_out = self.pull_checked_out(&bare, number).await;
        let base_local = format!("refs/perch/base/{number}");

        let mut merge_base = self.merge_base(&bare, &base_local, head_sha).await?;

        self.fill_blobs_many(&bare, &[head_sha, &merge_base], &mut on_step)
            .await?;
        on_step(Step::CreatingWorktree);
        let destination = self.store.worktree_path(id, branch);
        let (existing, replaced) = self
            .find_pull_worktree(id, &bare, branch, &destination, preferred_path)
            .await?;
        let (worktree, existing_head) = if let Some((existing, head)) = existing {
            (existing, (!head.is_empty()).then_some(head))
        } else {
            self.prepare_worktree_destination(&destination)?;
            for path in replaced {
                self.prune_replaced_worktree(&bare, branch, &path).await?;
            }
            // A stale registration of a directory that is gone can block
            // checking out its branch again.
            let _ = self
                .git
                .run(Some(&bare), ["worktree", "prune"], WORKTREE_TIMEOUT)
                .await;

            let path = destination.to_string_lossy();
            if self.branch_exists(&bare, branch).await {
                // An archived worktree being restored: the branch is still
                // here, so check it out as it is. The head check below
                // brings it up to date.
                self.fill_blobs(&bare, branch, &mut on_step).await?;
                self.git
                    .run(
                        Some(&bare),
                        ["worktree", "add", "--", path.as_ref(), branch],
                        WORKTREE_TIMEOUT,
                    )
                    .await?;
            } else {
                self.git
                    .run(
                        Some(&bare),
                        [
                            "worktree",
                            "add",
                            "-B",
                            branch,
                            "--",
                            path.as_ref(),
                            head_sha,
                        ],
                        WORKTREE_TIMEOUT,
                    )
                    .await?;
            }
            (destination, None)
        };

        // Whether the directory was just made or already here, make sure it
        // is at the head that was asked for, unless someone has work in it.
        let on_disk = match existing_head {
            Some(head) => head,
            None => self
                .git
                .run(Some(&worktree), ["rev-parse", "HEAD"], QUERY_TIMEOUT)
                .await?
                .trim()
                .to_string(),
        };

        let (head_sha, stale) = if on_disk == head_sha {
            (head_sha.to_string(), None)
        } else if self.is_dirty(&worktree).await?
            || !self
                .came_from_pull(
                    &worktree,
                    &on_disk,
                    head_sha,
                    previous.as_deref(),
                    checked_out.as_deref(),
                )
                .await
        {
            (on_disk, Some(head_sha.to_string()))
        } else {
            // HEAD is attached to the branch, so this moves the branch too.
            self.git
                .run(
                    Some(&worktree),
                    ["reset", "--hard", head_sha],
                    WORKTREE_TIMEOUT,
                )
                .await?;
            (head_sha.to_string(), None)
        };

        if stale.is_none() {
            self.record_pull_checked_out(&bare, number, &head_sha).await;
        }

        if stale.is_some() {
            let new_merge_base = self.merge_base(&bare, &base_local, &head_sha).await?;
            if new_merge_base != merge_base {
                merge_base = new_merge_base;
                self.fill_blobs(&bare, &merge_base, &mut on_step).await?;
            }
        }

        Ok(Checkout {
            worktree,
            bare,
            branch: branch.to_string(),
            head_sha,
            merge_base,
            stale,
        })
    }

    /// Ensure the bare clone has the commits and blobs needed to inspect a
    /// pull/merge request without creating or modifying any worktree.
    ///
    /// Returns `(bare_path, head_sha, merge_base)`.
    pub async fn prepare_change_bare(
        &self,
        id: &RepoKey,
        number: u64,
        ref_spec: &perch_core::ChangeRefSpec,
        base_ref: &str,
    ) -> Result<(PathBuf, String, String), Error> {
        validate_change_source(id, ref_spec)?;
        validate_branch(base_ref)?;
        let requested_head = ref_spec.fallback_sha();
        let bare = self.ensure_bare(id, |_| {}).await?;
        let pull_ref = format!("refs/perch/pull/{number}/head");
        let existing_pull = self.resolve_pull(&bare, number, base_ref).await;
        let fetched_head = match existing_pull {
            Some((head, base, base_of))
                if head.eq_ignore_ascii_case(requested_head) && base == base_of =>
            {
                head
            }
            _ => {
                self.fetch_change(id, &bare, "origin", number, ref_spec, base_ref)
                    .await?;
                self.resolve(&bare, &pull_ref)
                    .await
                    .ok_or_else(|| Error::Parse(format!("no fetched head for change {number}")))?
            }
        };
        let base_local = format!("refs/perch/base/{number}");
        // Prefer the API-reported head when it is already present in the bare
        // clone so the diff matches the snapshot's metadata; otherwise use the
        // fetched head (e.g. when a named PR ref advanced after the API read).
        let head_sha = if !requested_head.is_empty()
            && !requested_head.eq_ignore_ascii_case(&fetched_head)
            && self.has_commit(&bare, requested_head).await
        {
            requested_head.to_owned()
        } else {
            fetched_head
        };
        let merge_base = self.merge_base(&bare, &base_local, &head_sha).await?;
        self.fill_blobs_many(&bare, &[&head_sha, &merge_base], &mut |_| {})
            .await?;
        Ok((bare, head_sha, merge_base))
    }

    async fn merge_base(&self, repo: &Path, base: &str, head: &str) -> Result<String, Error> {
        let sha = match self
            .git
            .run(Some(repo), ["merge-base", base, head], QUERY_TIMEOUT)
            .await
        {
            Ok(out) => out.trim().to_string(),
            Err(Error::Git { status: 1, .. }) => return Err(Error::NoMergeBase),
            Err(err) => return Err(err),
        };
        if sha.is_empty() {
            return Err(Error::NoMergeBase);
        }
        Ok(sha)
    }

    /// In a partial clone, download the files `rev` has that are not here
    /// yet, saying how it goes, before a checkout writes them out. git
    /// would fetch them itself as the checkout reads them, but silently,
    /// and under the checkout's short timeout, which a large tree outlasts.
    /// The request is the one git makes for them. A full clone has every
    /// file already, so this asks nothing of it.
    async fn fill_blobs(
        &self,
        repo: &Path,
        rev: &str,
        on_step: &mut (impl FnMut(Step) + Send),
    ) -> Result<(), Error> {
        self.fill_blobs_many(repo, &[rev], on_step).await
    }

    async fn fill_blobs_many(
        &self,
        repo: &Path,
        revs: &[&str],
        on_step: &mut (impl FnMut(Step) + Send),
    ) -> Result<(), Error> {
        if let Some(missing) = self.missing_blobs(repo, revs).await? {
            self.fetch_missing_blobs(repo, missing, on_step).await?;
        }
        Ok(())
    }

    /// Look for missing contents locally before asking the engine for credentials.
    /// Passing trees (not commit ranges) avoids traversing an entire history.
    pub async fn missing_blobs(
        &self,
        repo: &Path,
        revs: &[&str],
    ) -> Result<Option<MissingBlobs>, Error> {
        if revs.is_empty()
            || !self
                .git
                .run(
                    Some(repo),
                    ["config", "--bool", "--get", "remote.origin.promisor"],
                    QUERY_TIMEOUT,
                )
                .await
                .is_ok_and(|value| value.trim() == "true")
        {
            return Ok(None);
        }
        let args = [
            "rev-list",
            "--objects",
            "--missing=print",
            "--end-of-options",
        ]
        .into_iter()
        .map(String::from)
        .chain(revs.iter().map(|rev| format!("{rev}^{{tree}}")))
        .chain(std::iter::once("--".into()));
        let listed = self.git.run(Some(repo), args, QUERY_TIMEOUT).await?;
        let mut missing = Vec::new();
        for oid in listed.lines().filter_map(|line| line.strip_prefix('?')) {
            if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(Error::Parse("invalid missing Git object id".into()));
            }
            missing.extend_from_slice(oid.as_bytes());
            missing.push(b'\n');
        }
        Ok((!missing.is_empty()).then_some(MissingBlobs(missing)))
    }

    /// Download promised blobs through the selected repository's transport.
    /// File filters, diff drivers and checkout hooks run later, without it.
    pub async fn fetch_missing_blobs(
        &self,
        repo: &Path,
        missing: MissingBlobs,
        mut on_step: impl FnMut(Step) + Send,
    ) -> Result<(), Error> {
        let network = self.selected_git();
        let remote = self
            .destination(network, Some(repo), "origin", false)
            .await?;
        network
            .run_with_progress_input(
                Some(repo),
                [
                    "-c",
                    "fetch.negotiationAlgorithm=noop",
                    "fetch",
                    "--progress",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--filter=blob:none",
                    "--stdin",
                    "--",
                    &remote,
                ],
                Some(missing.0),
                CLONE_IDLE,
                |p: Progress| {
                    on_step(Step::Downloading {
                        phase: p.phase,
                        percent: p.percent,
                    })
                },
            )
            .await
    }

    /// Clone this repository, if it is cloned from now on, with its commits
    /// and trees but not the contents of every file it ever had
    /// (`--filter=blob:none`). git fetches a file's contents when a checkout
    /// or a diff reads them, so a review costs what its files weigh rather
    /// than what the whole history does. For a repository too large to
    /// download whole: a read deep in history becomes a round trip to
    /// GitHub, and a reviewer's snapshot of it cannot read what was never
    /// fetched.
    pub fn clone_partially(&self, id: &RepoKey) {
        if let Ok(mut partial) = self.partial.lock() {
            partial.insert(id.canonical());
        }
    }

    fn clones_partially(&self, id: &RepoKey) -> bool {
        self.partial
            .lock()
            .is_ok_and(|partial| partial.contains(&id.canonical()))
    }

    /// Clone `url` into `dest`, a checkout for the reader to keep as one
    /// of their own. Perch's token answers for github.com while the
    /// history comes down, for that command only, so nothing of it is
    /// written into the clone. The files are then checked out by the
    /// reader's own git, with their config and none of the token: a
    /// checkout runs the filters the repository names, Git LFS among them.
    /// It is built under a name of its own beside `dest` and moved into
    /// place whole; a clone that fails or is dropped leaves nothing, and
    /// nothing that was there is removed. Two asked for at once take
    /// turns, and the second finds `dest` there. `dest` must not exist.
    pub async fn clone_checkout(&self, url: &str, dest: &Path) -> Result<(), Error> {
        static STAGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let _cloning = self
            .cloning
            .lock(format!("checkout:{}", dest.display()))
            .await;
        // A link that leads nowhere is still something there.
        if dest.symlink_metadata().is_ok() {
            return Err(Error::Io(format!("{} is already there", dest.display())));
        }
        let Some(name) = dest.file_name() else {
            return Err(Error::Io(format!("{} names no folder", dest.display())));
        };
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::Io(e.to_string()))?;
        }
        let mut staging = std::ffi::OsString::from(".");
        staging.push(name);
        staging.push(format!(
            ".cloning-{}-{}",
            std::process::id(),
            STAGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let staging = dest.with_file_name(staging);
        if staging.symlink_metadata().is_ok() {
            return Err(Error::Io(format!("{} is in the way", staging.display())));
        }
        let _partial = RemoveOnDrop(&staging);
        let network = self.selected_git();
        let url = self.destination(network, None, url, false).await?;
        let args = [
            "clone".into(),
            "--no-checkout".into(),
            "--progress".into(),
            "--".into(),
            std::ffi::OsString::from(url),
            staging.clone().into_os_string(),
        ];
        network
            .run_with_progress(None, args, CLONE_IDLE, |_: Progress| {})
            .await?;
        Git::plain()
            .run_with_progress(
                Some(&staging),
                ["reset", "--hard", "--quiet", "HEAD"],
                CLONE_IDLE,
                |_: Progress| {},
            )
            .await?;
        std::fs::rename(&staging, dest).map_err(|e| Error::Io(e.to_string()))
    }

    /// The bare clone, made if it is missing. Every checkout starts here.
    pub async fn ensure_bare(
        &self,
        id: &RepoKey,
        mut on_step: impl FnMut(Step) + Send,
    ) -> Result<PathBuf, Error> {
        let network = self.network(id)?;
        let bare = self.store.bare_path(id);
        if bare.join("HEAD").is_file() {
            return Ok(bare);
        }
        let _cloning = self.cloning.lock(id.canonical()).await;
        let bare = self.store.bare_path(id);
        if bare.join("HEAD").is_file() {
            return Ok(bare);
        }

        let url = self
            .destination(network, None, &self.clone_url(id)?, false)
            .await?;
        let parent = bare
            .parent()
            .expect("a bare path has a repository namespace");
        std::fs::create_dir_all(parent).map_err(|e| Error::Io(e.to_string()))?;
        // A fixed "<project>.git.partial" can be the name of a GitLab subgroup
        // containing other clones. Only clean up a directory we created.
        let staging = tempfile::Builder::new()
            .prefix(".perch-clone-")
            .tempdir_in(parent)
            .map_err(|e| Error::Io(e.to_string()))?;

        let mut args = vec![
            "clone".to_string(),
            "--bare".to_string(),
            "--progress".to_string(),
        ];
        if self.clones_partially(id) {
            args.push("--filter=blob:none".to_string());
        }
        args.push("--".into());
        args.push(url);
        args.push(staging.path().to_string_lossy().into_owned());
        network
            .run_with_progress(None, args, CLONE_IDLE, |p: Progress| {
                on_step(Step::Cloning {
                    phase: p.phase,
                    percent: p.percent,
                })
            })
            .await?;

        std::fs::rename(staging.path(), &bare).map_err(|e| Error::Io(e.to_string()))?;
        Ok(bare)
    }

    /// The repository's default branch, as the remote reports it.
    ///
    /// `refs/remotes/origin/HEAD` in the bare clone answers without the
    /// network when something has set it; a bare clone does not get one
    /// from `git clone`, so the first answer is one `ls-remote` round trip,
    /// which the clone then remembers. A home fetch that fails forgets it,
    /// so a renamed default branch is asked about again. A remote whose
    /// HEAD is not a branch, or an empty repository, gets `main`, which is
    /// not remembered. A remote that cannot be reached is an error, because
    /// the fetch that follows would fail on it anyway and this says so
    /// sooner.
    pub async fn default_branch(&self, id: &RepoKey) -> Result<String, Error> {
        let network = self.network(id)?;
        let bare = self.store.bare_path(id);
        let has_bare = self.store.has_bare_clone(id);

        if has_bare {
            if let Ok(target) = self
                .git
                .run(
                    Some(&bare),
                    ["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
                    QUERY_TIMEOUT,
                )
                .await
            {
                if let Some(name) = target.trim().strip_prefix("refs/remotes/origin/") {
                    if !name.is_empty() {
                        return Ok(name.to_string());
                    }
                }
            }
            if let Ok(name) = self
                .git
                .run(
                    Some(&bare),
                    ["config", "--get", DEFAULT_BRANCH_KEY],
                    QUERY_TIMEOUT,
                )
                .await
            {
                let name = name.trim();
                if !name.is_empty() {
                    return Ok(name.to_string());
                }
            }
        }

        // With a clone, ask its origin, which in a test may be a local path;
        // without one, ask GitHub directly rather than cloning to find out.
        let (cwd, remote) = if has_bare {
            (Some(bare.as_path()), "origin".to_string())
        } else {
            (None, self.clone_url(id)?)
        };
        let remote = self.destination(network, cwd, &remote, false).await?;
        let out = network
            .run(
                cwd,
                ["ls-remote", "--symref", "--", &remote, "HEAD"],
                FETCH_TIMEOUT,
            )
            .await?;

        let Some(name) = parse_symref_head(&out) else {
            return Ok("main".to_string());
        };
        if has_bare {
            if let Err(e) = self
                .git
                .run(
                    Some(&bare),
                    ["config", DEFAULT_BRANCH_KEY, &name],
                    QUERY_TIMEOUT,
                )
                .await
            {
                tracing::debug!(error = %e, "could not remember the default branch");
            }
        }
        Ok(name)
    }

    /// Bring the home checkout up to date with the default branch, making
    /// it if it does not exist yet.
    ///
    /// The branch tip is fetched into `refs/perch/home/<branch>`, a
    /// namespace of Perch's own so it can never collide with a branch the
    /// user has, and one keyed by branch rather than the pull-request-keyed
    /// `refs/perch/base/<n>` because a home has no pull request. The
    /// worktree sits on a local branch of the default branch's name, and on
    /// each call it is fast-forwarded to the fetched tip. A home that cannot
    /// be fast-forwarded, because someone left changes or commits in it, is
    /// left where it is with a log line; nothing here ever resets or removes
    /// a home.
    pub async fn ensure_home(&self, id: &RepoKey, default_branch: &str) -> Result<PathBuf, Error> {
        validate_branch(default_branch)?;
        let bare = self.ensure_bare(id, |_| {}).await?;
        let _homes = self.homes.lock(id.canonical()).await;
        let fetched = home_ref(default_branch);

        if let Err(e) = self.fetch_home_ref(&bare, default_branch).await {
            // The branch may be gone, renamed on GitHub: the next open asks
            // the remote again rather than repeating what it remembered.
            let _ = self
                .git
                .run(
                    Some(&bare),
                    ["config", "--unset", DEFAULT_BRANCH_KEY],
                    QUERY_TIMEOUT,
                )
                .await;
            return Err(e);
        }

        let home = self.store.home_path(id);
        self.fill_blobs(&bare, &fetched, &mut |_| {}).await?;

        if !home.join(".git").exists() {
            std::fs::create_dir_all(self.store.homes_dir())
                .map_err(|e| Error::Io(e.to_string()))?;
            // As in `prepare`: a directory an interrupted run left behind,
            // or a registration of one that is gone, would make `worktree
            // add` refuse.
            let _ = std::fs::remove_dir_all(&home);
            let _ = self
                .git
                .run(Some(&bare), ["worktree", "prune"], WORKTREE_TIMEOUT)
                .await;

            let path = home.to_string_lossy().into_owned();
            // `-B`: the bare clone's own copy of the branch is whatever the
            // clone saw, and the home is the only place it is checked out,
            // so it is simply moved to the tip that was just fetched.
            self.git
                .run(
                    Some(&bare),
                    [
                        "worktree",
                        "add",
                        "-B",
                        default_branch,
                        "--",
                        &path,
                        &fetched,
                    ],
                    WORKTREE_TIMEOUT,
                )
                .await?;
            return Ok(home);
        }

        if let Err(e) = self
            .git
            .run(
                Some(&home),
                ["merge", "--ff-only", &fetched],
                WORKTREE_TIMEOUT,
            )
            .await
        {
            tracing::warn!(
                home = %home.display(),
                branch = default_branch,
                error = %e,
                "home checkout could not be fast-forwarded; leaving it as it is"
            );
        }
        Ok(home)
    }

    /// Cut a new branch at `from` and check it out in a worktree of its own.
    ///
    /// Start work, Fork and new work all come here. `repo` is where the
    /// branch is made: the store's bare clone of `id`, or one of the
    /// reader's roots. The worktree goes under the store either way, named
    /// for `id`. `wanted` is the name asked for; when `repo` already has a
    /// branch of that name, `-2`, `-3` and so on are tried, so a second
    /// Start work on the same issue or a second Fork of the same item gets
    /// a fresh branch rather than an error. `from` is anything git
    /// resolves to a commit: a sha, a branch, or the
    /// `refs/perch/home/<branch>` ref a home was just fetched to.
    pub async fn cut_branch(
        &self,
        repo: &Path,
        id: &RepoKey,
        wanted: &str,
        from: &str,
        reserved: &[String],
    ) -> Result<Cut, Error> {
        if !repo.exists() {
            return Err(Error::Io(format!("no repository at {}", repo.display())));
        }

        // A name is taken when the branch exists, when a worktree already
        // sits at the path the name maps to (two branches can map to one
        // path once slashes become dashes, and a checkout there is
        // someone's work whichever branch it is on), or when the caller
        // has it spoken for: a root's branch is not in this clone, but it
        // is a row, and a second row on the name would be refused.
        let mut branch = wanted.to_string();
        let mut n = 1u32;
        loop {
            if !self.branch_taken(repo, id, &branch, reserved).await {
                break;
            }
            n += 1;
            branch = format!("{wanted}-{n}");
        }

        let worktree = self
            .add_worktree(repo, id, &branch, &["-b", &branch], from)
            .await?;
        Ok(Cut { branch, worktree })
    }

    /// Whether a new branch can't have this name: `repo` has a branch of
    /// it, a worktree sits at the path it maps to, or the caller has it
    /// spoken for.
    pub async fn branch_taken(
        &self,
        repo: &Path,
        id: &RepoKey,
        branch: &str,
        reserved: &[String],
    ) -> bool {
        let path = self.store.worktree_path(id, branch);
        reserved.iter().any(|r| r == branch)
            || self.branch_exists(repo, branch).await
            || path.join(".git").exists()
            || (self.store.has_custom_worktrees_dir() && path.symlink_metadata().is_ok())
    }

    /// The branches of one of the reader's clones that new work can start
    /// from: its local branches and `remote`'s, newest first, `base`
    /// first of all. No network.
    pub async fn local_bases(
        &self,
        repo: &Path,
        remote: Option<&str>,
        base: &str,
    ) -> Result<Vec<BaseBranch>, Error> {
        let mut args = vec![
            "for-each-ref".to_string(),
            "--sort=-committerdate".to_string(),
            "--format=%(refname)".to_string(),
            "refs/heads/".to_string(),
        ];
        if let Some(remote) = remote {
            args.push(format!("refs/remotes/{remote}/"));
        }
        let out = self.git.run(Some(repo), args, QUERY_TIMEOUT).await?;
        let refs: Vec<String> = out.lines().map(str::to_string).collect();
        Ok(order_bases(&refs, remote, base))
    }

    /// The branches GitHub has for a repository with no root, `base`
    /// first. One round trip, asked of the store's clone's `origin` when
    /// there is a clone and of GitHub directly when there is not, so
    /// listing them does not clone.
    pub async fn remote_bases(&self, id: &RepoKey, base: &str) -> Result<Vec<BaseBranch>, Error> {
        let bare = self.store.bare_path(id);
        let network = self.network(id)?;
        let (cwd, remote) = if self.store.has_bare_clone(id) {
            (Some(bare.as_path()), "origin".to_string())
        } else {
            (None, self.clone_url(id)?)
        };
        let remote = self.destination(network, cwd, &remote, false).await?;
        let out = network
            .run(cwd, ["ls-remote", "--heads", "--", &remote], FETCH_TIMEOUT)
            .await?;
        let mut names: Vec<&str> = out
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .filter_map(|(_, name)| name.strip_prefix("refs/heads/"))
            .collect();
        names.sort();
        let mut out = vec![BaseBranch::on("origin", base)];
        out.extend(
            names
                .into_iter()
                .filter(|name| *name != base)
                .map(|name| BaseBranch::on("origin", name)),
        );
        Ok(out)
    }

    /// Fetch one branch of `remote` into its remote-tracking ref in one of
    /// the reader's clones, with the reader's own credentials and none of
    /// Perch's. Nothing can prompt: SSH runs in batch mode on top of
    /// whatever SSH the reader has set, so a key that wants a passphrase
    /// or a host not yet known fails the fetch instead of waiting.
    pub async fn fetch_branch(&self, repo: &Path, remote: &str, branch: &str) -> Result<(), Error> {
        validate_branch(branch)?;
        validate_branch(remote)?;
        let plain = Git::plain();
        plain
            .run(
                Some(repo),
                [
                    "fetch".to_string(),
                    "--no-tags".to_string(),
                    "--".to_string(),
                    remote.to_string(),
                    format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}"),
                ],
                FETCH_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Push the worktree's HEAD to `branch` on `remote`, never forcing.
    ///
    /// `own_credentials` is for a worktree of one of the reader's clones:
    /// their credential helpers and SSH key, never Perch's token, SSH in
    /// batch mode as `fetch_branch` has it, and the branch set to track
    /// what it was pushed to, so a `git push` in a terminal goes to the
    /// same place. Otherwise the worktree is of Perch's own clone, and the
    /// push goes with Perch's git and token, and tracks nothing. A branch
    /// the remote already has at HEAD pushes nothing and succeeds.
    pub async fn push_branch(
        &self,
        worktree: &Path,
        remote: &str,
        branch: &str,
        own_credentials: bool,
    ) -> Result<(), PushError> {
        let refspec = format!("HEAD:refs/heads/{branch}");
        validate_branch(branch).map_err(PushError::from_git)?;
        let pushed = if own_credentials {
            let plain = Git::plain();
            plain
                .run(
                    Some(worktree),
                    ["push", "--set-upstream", "--", remote, &refspec],
                    FETCH_TIMEOUT,
                )
                .await
        } else {
            let network = self.selected_git();
            let remote = self
                .destination(network, Some(worktree), remote, true)
                .await
                .map_err(PushError::from_git)?;
            network
                .run(
                    Some(worktree),
                    ["push", "--recurse-submodules=no", "--", &remote, &refspec],
                    FETCH_TIMEOUT,
                )
                .await
        };
        pushed.map(|_| ()).map_err(PushError::from_git)
    }

    /// How long ago a ref's commit was made, as git says it: `3 days ago`.
    /// For a notice about a fetch that failed.
    pub async fn age_of(&self, repo: &Path, rev: &str) -> Option<String> {
        self.git
            .run(
                Some(repo),
                ["log", "-1", "--format=%cr", rev, "--"],
                QUERY_TIMEOUT,
            )
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Fetch a branch of the store's clone's `origin` into
    /// `refs/perch/home/<branch>`, where a cut starts from.
    pub async fn fetch_home_ref(&self, bare: &Path, branch: &str) -> Result<(), Error> {
        validate_branch(branch)?;
        let network = self.selected_git();
        let remote = self
            .destination(network, Some(bare), "origin", false)
            .await?;
        network
            .run(
                Some(bare),
                [
                    "fetch".to_string(),
                    "--no-tags".to_string(),
                    "--".to_string(),
                    remote,
                    format!("+refs/heads/{branch}:{}", home_ref(branch)),
                ],
                FETCH_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// The repository a checkout belongs to, as a path a branch can be
    /// cut from and that outlives the checkout: its main worktree, or the
    /// bare repository when it has none. `git worktree list` names that
    /// first, from any worktree of the repository.
    pub async fn repository_of(&self, checkout: &Path) -> Result<PathBuf, Error> {
        let out = self
            .git
            .run(
                Some(checkout),
                ["worktree", "list", "--porcelain"],
                QUERY_TIMEOUT,
            )
            .await?;
        out.lines()
            .find_map(|line| line.strip_prefix("worktree "))
            .map(PathBuf::from)
            .ok_or_else(|| Error::Io(format!("git lists no worktree for {}", checkout.display())))
    }

    async fn git_dir(&self, repo: &Path, flag: &str) -> Result<PathBuf, Error> {
        let out = self
            .git
            .run(
                Some(repo),
                ["rev-parse", "--path-format=absolute", flag],
                QUERY_TIMEOUT,
            )
            .await?;
        Path::new(out.trim_end_matches(['\r', '\n']))
            .canonicalize()
            .map_err(|e| Error::Io(e.to_string()))
    }

    /// Whether the path is a linked checkout of the expected repository
    /// and branch. A saved path can be reused by another checkout.
    pub async fn owns_worktree(
        &self,
        repo: &Path,
        worktree: &Path,
        branch: &str,
        allow_detached: bool,
    ) -> Result<bool, Error> {
        let marker = worktree.join(".git");
        if !(repo.join(".git").exists() || repo.join("HEAD").is_file())
            || !marker
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_file())
        {
            return Ok(false);
        }
        let common = self.git_dir(repo, "--git-common-dir").await?;
        self.owns_worktree_with_common(&common, worktree, branch, allow_detached)
            .await
    }

    async fn owns_worktree_with_common(
        &self,
        common: &Path,
        worktree: &Path,
        branch: &str,
        allow_detached: bool,
    ) -> Result<bool, Error> {
        let marker = worktree.join(".git");
        if !marker
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file())
        {
            return Ok(false);
        }
        let admin = self.git_dir(worktree, "--git-dir").await?;
        if admin.parent() != Some(common.join("worktrees").as_path()) {
            return Ok(false);
        }
        let backlink =
            std::fs::read_to_string(admin.join("gitdir")).map_err(|e| Error::Io(e.to_string()))?;
        let backlink = admin.join(backlink.trim_end_matches(['\r', '\n']));
        let marker = marker
            .canonicalize()
            .map_err(|e| Error::Io(e.to_string()))?;
        if !backlink
            .canonicalize()
            .is_ok_and(|backlink| backlink == marker)
        {
            return Ok(false);
        }
        let head =
            std::fs::read_to_string(admin.join("HEAD")).map_err(|e| Error::Io(e.to_string()))?;
        let head = head.trim_end_matches(['\r', '\n']);
        match head.strip_prefix("ref: refs/heads/") {
            Some(current) => Ok(current == branch),
            None => Ok(allow_detached
                && matches!(head.len(), 40 | 64)
                && head.bytes().all(|b| b.is_ascii_hexdigit())),
        }
    }

    /// Find a review checkout registered to Perch's bare clone, including
    /// one created before the worktree directory changed.
    async fn find_pull_worktree(
        &self,
        key: &RepoKey,
        bare: &Path,
        branch: &str,
        destination: &Path,
        preferred_path: Option<&Path>,
    ) -> Result<(Option<(PathBuf, String)>, Vec<PathBuf>), Error> {
        let default = self
            .store
            .root()
            .join("worktrees")
            .join(destination.file_name().unwrap());
        let aliases: Vec<_> = preferred_path
            .into_iter()
            .chain([destination, default.as_path()])
            .filter_map(|path| Some((path, path.canonicalize().ok()?)))
            .collect();
        let listed = self
            .git
            .run(
                Some(bare),
                ["worktree", "list", "--porcelain"],
                QUERY_TIMEOUT,
            )
            .await?;
        let alias_rank = |real: &Path| aliases.iter().position(|(_, path)| path == real);
        let mut candidates: Vec<_> = parse_worktree_list(&listed)
            .into_iter()
            .filter(|entry| {
                !entry.prunable
                    && entry.branch.as_deref().is_none_or(|name| name == branch)
                    && entry.path.join(".git").exists()
            })
            .filter_map(|entry| Some((entry.path.canonicalize().ok()?, entry)))
            .filter(|(real, entry)| {
                entry
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| Store::matches_worktree_name(key, branch, name))
                    || alias_rank(real).is_some()
            })
            .collect();
        candidates.sort_by_key(|(real, entry)| {
            (
                alias_rank(real).unwrap_or(usize::MAX),
                entry.branch.is_none(),
            )
        });

        let mut replaced = Vec::new();
        if candidates.is_empty() {
            return Ok((None, replaced));
        }
        if !(bare.join(".git").exists() || bare.join("HEAD").is_file()) {
            return Ok((None, replaced));
        }
        let common = self.git_dir(bare, "--git-common-dir").await?;
        let mut verification_error = None;
        for (real, entry) in candidates {
            match self
                .owns_worktree_with_common(&common, &entry.path, branch, entry.branch.is_none())
                .await
            {
                Ok(true) => {
                    let path = alias_rank(&real)
                        .map(|rank| aliases[rank].0.to_path_buf())
                        .unwrap_or(entry.path);
                    return Ok((Some((path, entry.head_sha)), replaced));
                }
                Ok(false) if entry.branch.as_deref() == Some(branch) => {
                    replaced.push(entry.path);
                }
                Ok(false) => {}
                Err(error) => verification_error = Some(error),
            }
        }
        if let Some(error) = verification_error {
            return Err(error);
        }
        Ok((None, replaced))
    }

    /// Git's prune sees the foreign checkout's .git file and keeps the stale
    /// record. Remove only this branch's obsolete administrative directory.
    async fn prune_replaced_worktree(
        &self,
        bare: &Path,
        branch: &str,
        path: &Path,
    ) -> Result<(), Error> {
        let common = self.git_dir(bare, "--git-common-dir").await?;
        let marker = path.join(".git");
        let marker = marker
            .canonicalize()
            .map_err(|e| Error::Io(e.to_string()))?;
        let admins =
            std::fs::read_dir(common.join("worktrees")).map_err(|e| Error::Io(e.to_string()))?;
        for admin in admins {
            let admin = admin.map_err(|e| Error::Io(e.to_string()))?;
            if !admin
                .file_type()
                .map_err(|e| Error::Io(e.to_string()))?
                .is_dir()
            {
                continue;
            }
            let admin = admin.path();
            let Ok(backlink) = std::fs::read_to_string(admin.join("gitdir")) else {
                continue;
            };
            let backlink = admin.join(backlink.trim_end_matches(['\r', '\n']));
            if !backlink
                .canonicalize()
                .is_ok_and(|backlink| backlink == marker)
            {
                continue;
            }
            let Ok(head) = std::fs::read_to_string(admin.join("HEAD")) else {
                continue;
            };
            if head
                .trim_end_matches(['\r', '\n'])
                .strip_prefix("ref: refs/heads/")
                != Some(branch)
            {
                continue;
            }
            if !admin
                .join("locked")
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                || !path.join(".git").exists()
                || self.git_dir(path, "--git-dir").await? == admin
            {
                return Err(Error::Io(format!(
                    "worktree registration at {} is still in use or locked",
                    path.display()
                )));
            }
            std::fs::remove_dir_all(&admin).map_err(|e| Error::Io(e.to_string()))?;
        }
        Ok(())
    }

    fn prepare_worktree_destination(&self, path: &Path) -> Result<(), Error> {
        std::fs::create_dir_all(self.store.worktrees_dir())
            .map_err(|e| Error::Io(e.to_string()))?;
        match path.symlink_metadata() {
            Ok(_) if self.store.has_custom_worktrees_dir() || path.join(".git").exists() => {
                Err(Error::Io(format!("{} is already occupied", path.display())))
            }
            // A private store may contain a leftover from an interrupted checkout.
            Ok(_) => std::fs::remove_dir_all(path).map_err(|e| Error::Io(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::Io(e.to_string())),
        }
    }

    /// `git worktree add <flags> <path> <commitish>` in `repo`, at the
    /// store's path for `branch`, after clearing a leftover there.
    async fn add_worktree(
        &self,
        repo: &Path,
        id: &RepoKey,
        branch: &str,
        flags: &[&str],
        commitish: &str,
    ) -> Result<PathBuf, Error> {
        let worktree = self.store.worktree_path(id, branch);
        self.prepare_worktree_destination(&worktree)?;
        let _ = self
            .git
            .run(Some(repo), ["worktree", "prune"], WORKTREE_TIMEOUT)
            .await;

        self.fill_blobs(repo, commitish, &mut |_| {}).await?;
        let path = worktree.to_string_lossy().into_owned();
        let mut args = vec!["worktree", "add"];
        args.extend_from_slice(flags);
        args.push(&path);
        args.push(commitish);
        self.git.run(Some(repo), args, WORKTREE_TIMEOUT).await?;
        Ok(worktree)
    }

    /// Whether the commit on disk is one the pull request had: behind its
    /// new head, behind the head the last fetch saw, or behind the pull
    /// request head this review worktree was last set to (before a force push
    /// or an intermediate bare fetch moved `refs/perch/pull/<n>/head`).
    /// Anything else was committed here, and resetting would leave it
    /// reachable from nothing but the reflog.
    async fn came_from_pull(
        &self,
        worktree: &Path,
        on_disk: &str,
        head: &str,
        previous: Option<&str>,
        checked_out: Option<&str>,
    ) -> bool {
        if self.is_ancestor(worktree, on_disk, head).await {
            return true;
        }
        if let Some(previous) = previous {
            if self.is_ancestor(worktree, on_disk, previous).await {
                return true;
            }
        }
        match checked_out {
            Some(checked_out) => self.is_ancestor(worktree, on_disk, checked_out).await,
            None => false,
        }
    }

    /// Record `commit` as the pull/merge request head that Perch's review
    /// worktree for `number` is currently at.
    pub async fn record_pull_checked_out(&self, bare: &Path, number: u64, commit: &str) {
        let checked_out_ref = pull_checked_out_ref(number);
        let _ = self
            .git
            .run(
                Some(bare),
                ["update-ref", &checked_out_ref, commit],
                QUERY_TIMEOUT,
            )
            .await;
    }

    /// The pull/merge request head Perch's review worktree for `number` was
    /// last set to, if recorded.
    pub async fn pull_checked_out(&self, bare: &Path, number: u64) -> Option<String> {
        self.resolve(bare, &pull_checked_out_ref(number)).await
    }

    /// `git merge-base --is-ancestor a b`: whether `a` is `b` or behind it.
    /// A commit git cannot find is not an ancestor of anything.
    pub async fn is_ancestor(&self, repo: &Path, a: &str, b: &str) -> bool {
        self.git
            .run(
                Some(repo),
                ["merge-base", "--is-ancestor", a, b],
                QUERY_TIMEOUT,
            )
            .await
            .is_ok()
    }

    /// Whether `repo` has `rev` as a local commit object.
    pub async fn has_commit(&self, repo: &Path, rev: &str) -> bool {
        if rev.is_empty() || rev.starts_with('-') {
            return false;
        }
        self.resolve(repo, rev).await.is_some()
    }

    /// The commit a ref names, or `None` when there is no such ref.
    async fn resolve(&self, repo: &Path, name: &str) -> Option<String> {
        self.git
            .run(
                Some(repo),
                [
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &format!("{name}^{{commit}}"),
                ],
                QUERY_TIMEOUT,
            )
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Whether `repo` has `branch`. Unlike `branch_exists`, a git that
    /// fails or takes too long is an error, not a no.
    pub async fn has_branch(&self, repo: &Path, branch: &str) -> Result<bool, Error> {
        let asked = self
            .git
            .run(
                Some(repo),
                [
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ],
                QUERY_TIMEOUT,
            )
            .await;
        match asked {
            Ok(_) => Ok(true),
            Err(Error::Git { status: 1, .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    async fn branch_exists(&self, bare: &Path, branch: &str) -> bool {
        self.git
            .run(
                Some(bare),
                [
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ],
                QUERY_TIMEOUT,
            )
            .await
            .is_ok()
    }

    /// Fetch a change request's head and base from any forge using its
    /// `ChangeRefSpec` (`refs/pull/N/head`, `refs/merge-requests/N/head`,
    /// `refs/pull-requests/N/from`, or direct SHA fetch).
    pub async fn fetch_change(
        &self,
        target: &RepoKey,
        bare: &Path,
        from: &str,
        number: u64,
        spec: &perch_core::ChangeRefSpec,
        base_ref: &str,
    ) -> Result<(), Error> {
        validate_change_source(target, spec)?;
        validate_branch(base_ref)?;
        let network = self.network(target)?;
        let remote = self.destination(network, Some(bare), from, false).await?;
        let from = remote.as_str();
        let key = format!("{}:{number}", bare.display());
        let _guard = self.change_fetches.lock(&key).await;
        // Before overwriting `refs/perch/pull/{number}/head`, seed
        // `checked-out` once from its prior value if none is recorded yet
        // (for worktrees created before this ref existed).
        let checked_out_ref = pull_checked_out_ref(number);
        if self.resolve(bare, &checked_out_ref).await.is_none() {
            if let Some(prev) = self
                .resolve(bare, &format!("refs/perch/pull/{number}/head"))
                .await
            {
                let _ = self
                    .git
                    .run(
                        Some(bare),
                        ["update-ref", &checked_out_ref, &prev],
                        QUERY_TIMEOUT,
                    )
                    .await;
            }
        }
        let fetch = |head: &str| {
            [
                "fetch".to_string(),
                "--no-tags".to_string(),
                "--atomic".to_string(),
                "--".to_string(),
                from.to_string(),
                format!("+{head}:refs/perch/pull/{number}/head"),
                format!("+refs/heads/{base_ref}:refs/perch/base/{number}"),
                format!("+refs/heads/{base_ref}:{}", base_of_ref(number, base_ref)),
            ]
        };
        match spec.primary_ref() {
            Some(primary_ref) => {
                let fetched = network
                    .run(Some(bare), fetch(primary_ref), FETCH_TIMEOUT)
                    .await;
                match fetched {
                    Err(Error::Git { stderr, .. })
                        if !spec.fallback_sha().is_empty()
                            && stderr
                                .contains(&format!("couldn't find remote ref {primary_ref}")) =>
                    {
                        network
                            .run(Some(bare), fetch(spec.fallback_sha()), FETCH_TIMEOUT)
                            .await?;
                    }
                    other => {
                        other?;
                    }
                }
            }
            None => {
                if let Err(error) = network
                    .run(Some(bare), fetch(spec.fallback_sha()), FETCH_TIMEOUT)
                    .await
                {
                    let (Some(source), Some(branch)) = (spec.source_repo(), spec.source_branch())
                    else {
                        return Err(error);
                    };
                    // A fork can be deleted or its branch can be renamed. Prefer the
                    // advertised SHA whenever the base serves it. Query the fork only
                    // when git reports that the base does not serve this object.
                    let Error::Git { stderr, .. } = &error else {
                        return Err(error);
                    };
                    if !remote_rejected_object(stderr, spec.fallback_sha()) {
                        return Err(error);
                    }
                    if source == target {
                        network
                            .run(
                                Some(bare),
                                fetch(&format!("refs/heads/{branch}")),
                                FETCH_TIMEOUT,
                            )
                            .await?;
                        return Ok(());
                    }
                    let (source_git, url) = if self.target.is_some() {
                        let git = self.network(source)?;
                        let url = self.destination(git, Some(bare), "origin", false).await?;
                        (git, url)
                    } else {
                        (&self.git, default_clone_url(source)?)
                    };
                    network
                        .run(
                            Some(bare),
                            [
                                "fetch",
                                "--no-tags",
                                "--atomic",
                                "--",
                                from,
                                &format!("+refs/heads/{base_ref}:refs/perch/base/{number}"),
                                &format!(
                                    "+refs/heads/{base_ref}:{}",
                                    base_of_ref(number, base_ref)
                                ),
                            ],
                            FETCH_TIMEOUT,
                        )
                        .await?;
                    source_git
                        .run(
                            Some(bare),
                            [
                                "fetch",
                                "--no-tags",
                                "--",
                                &url,
                                &format!("+refs/heads/{branch}:refs/perch/pull/{number}/head"),
                            ],
                            FETCH_TIMEOUT,
                        )
                        .await?;
                }
            }
        }
        Ok(())
    }

    /// Fetch a change request's base branch into `refs/perch/base/<n>` and
    /// `refs/perch/base-of/<n>/...` without moving `refs/perch/pull/<n>/head`.
    pub async fn fetch_change_base(
        &self,
        target: &RepoKey,
        bare: &Path,
        from: &str,
        number: u64,
        base_ref: &str,
    ) -> Result<(), Error> {
        validate_branch(base_ref)?;
        let network = self.network(target)?;
        let remote = self.destination(network, Some(bare), from, false).await?;
        let key = format!("{}:{number}", bare.display());
        let _guard = self.change_fetches.lock(&key).await;
        network
            .run(
                Some(bare),
                [
                    "fetch".to_string(),
                    "--no-tags".to_string(),
                    "--atomic".to_string(),
                    "--".to_string(),
                    remote,
                    format!("+refs/heads/{base_ref}:refs/perch/base/{number}"),
                    format!("+refs/heads/{base_ref}:{}", base_of_ref(number, base_ref)),
                ],
                FETCH_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Fetch a specific commit object into `bare` without updating any named
    /// ref. Used when a pull request's reported `base_sha` is no longer
    /// reachable from `refs/heads/<base_ref>`.
    pub async fn fetch_commit(
        &self,
        target: &RepoKey,
        bare: &Path,
        from: &str,
        commit_sha: &str,
    ) -> Result<(), Error> {
        validate_oid(commit_sha)?;
        let network = self.network(target)?;
        let remote = self.destination(network, Some(bare), from, false).await?;
        let key = format!("{}:{commit_sha}", bare.display());
        let _guard = self.change_fetches.lock(&key).await;
        network
            .run(
                Some(bare),
                [
                    "fetch".to_string(),
                    "--no-tags".to_string(),
                    "--".to_string(),
                    remote,
                    commit_sha.to_string(),
                ],
                FETCH_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Whether the last `fetch_change` for this pull request saw `head_sha`
    /// as its head and fetched its base from `base_ref`. One local git
    /// call; anything missing or unreadable is a no.
    async fn resolve_pull(
        &self,
        bare: &Path,
        number: u64,
        base_ref: &str,
    ) -> Option<(String, String, String)> {
        let out = self
            .git
            .run(
                Some(bare),
                [
                    "rev-parse".to_string(),
                    format!("refs/perch/pull/{number}/head"),
                    format!("refs/perch/base/{number}"),
                    base_of_ref(number, base_ref),
                    "--".to_string(),
                ],
                QUERY_TIMEOUT,
            )
            .await
            .ok()?;
        let mut shas = out.lines().map(str::trim);
        match (shas.next(), shas.next(), shas.next()) {
            (Some(head), Some(base), Some(base_of)) => {
                Some((head.to_string(), base.to_string(), base_of.to_string()))
            }
            _ => None,
        }
    }

    pub async fn has_pull(&self, bare: &Path, number: u64, head_sha: &str, base_ref: &str) -> bool {
        self.resolve_pull(bare, number, base_ref)
            .await
            .is_some_and(|(head, base, base_of)| {
                head.eq_ignore_ascii_case(head_sha) && base == base_of
            })
    }

    /// Whether a worktree has uncommitted changes, untracked files included.
    ///
    /// This is the check that makes it safe for anything to write into a
    /// worktree: nothing here resets or removes one that answers yes.
    ///
    /// `status` passes over edits inside a submodule (see
    /// `guard_submodules` in `cmd.rs`), so a submodule whose directory
    /// holds a `.git` counts as dirty whatever is in it.
    pub async fn is_dirty(&self, worktree: &Path) -> Result<bool, Error> {
        if !crate::sandbox::status_entries(&self.git, worktree)
            .await?
            .is_empty()
        {
            return Ok(true);
        }
        let staged = self
            .git
            .run(Some(worktree), ["ls-files", "--stage", "-z"], QUERY_TIMEOUT)
            .await?;
        Ok(staged
            .split('\0')
            .filter_map(|entry| entry.strip_prefix("160000 "))
            .filter_map(|entry| entry.split_once('\t'))
            .any(|(_, path)| worktree.join(path).join(".git").symlink_metadata().is_ok()))
    }

    /// Remove a worktree's directory and git's record of it, keeping the
    /// branch and the fetched refs so it can be restored without a clone.
    ///
    /// Deliberately not `git worktree remove --force`, which would happily
    /// delete uncommitted work. Callers check for dirt first; this only
    /// removes the directory and then tells git it is gone.
    pub async fn remove_worktree(
        &self,
        bare: &Path,
        worktree: &Path,
        branch: &str,
    ) -> Result<(), Error> {
        if worktree.exists() {
            if !self.owns_worktree(bare, worktree, branch, true).await? {
                return Err(Error::Io(format!(
                    "{} is no longer the worktree for {branch} in {}",
                    worktree.display(),
                    bare.display()
                )));
            }
            std::fs::remove_dir_all(worktree).map_err(|e| Error::Io(e.to_string()))?;
        }
        self.git
            .run(Some(bare), ["worktree", "prune"], WORKTREE_TIMEOUT)
            .await?;
        Ok(())
    }

    /// Delete a branch Perch owns. Only for a worktree being forgotten,
    /// after its directory is already gone.
    pub async fn delete_branch(&self, bare: &Path, branch: &str) -> Result<(), Error> {
        self.git
            .run(Some(bare), ["branch", "-D", branch], WORKTREE_TIMEOUT)
            .await?;
        Ok(())
    }

    /// How many commits on `branch` no other ref holds: no other branch,
    /// tag, remote-tracking branch, or ref of Perch's own such as a pull
    /// request's fetched head. These are what deleting the branch loses.
    /// Worktrees' `HEAD`s are left out on purpose, since the branch's own
    /// worktree would otherwise hold every one of them. So are a Work
    /// run's records under `refs/perch/runs/`: each is a commit on top of
    /// the branch's `HEAD`, and they go with the item. An older Perch
    /// kept such commits under `refs/perch/walkthroughs/` too, and
    /// nothing drops those now, so they are left out as well.
    pub async fn commits_only_on(&self, repo: &Path, branch: &str) -> Result<u64, Error> {
        let out = self
            .git
            .run(
                Some(repo),
                [
                    "rev-list".to_string(),
                    "--count".to_string(),
                    format!("refs/heads/{branch}"),
                    "--not".to_string(),
                    format!("--exclude={branch}"),
                    "--branches".to_string(),
                    "--tags".to_string(),
                    "--remotes".to_string(),
                    "--exclude=refs/perch/runs/*".to_string(),
                    "--exclude=refs/perch/walkthroughs/*".to_string(),
                    "--glob=refs/perch/*".to_string(),
                    "--".to_string(),
                ],
                QUERY_TIMEOUT,
            )
            .await?;
        out.trim()
            .parse()
            .map_err(|_| Error::Io(format!("git rev-list --count said {:?}", out.trim())))
    }

    /// Record a worktree as it is, as a commit, without touching it, as
    /// [`commit_worktree`] does. The commit is kept at `reference`, a ref
    /// under `refs/perch/`, so `gc` keeps it.
    pub async fn record_worktree(
        &self,
        worktree: &Path,
        reference: &str,
        message: &str,
    ) -> Result<String, Error> {
        let commit = commit_worktree(&self.git, worktree, message).await?;
        self.git
            .run(
                Some(worktree),
                ["update-ref", reference, &commit],
                QUERY_TIMEOUT,
            )
            .await?;
        Ok(commit)
    }

    /// Drop refs a run recorded, where they are still there to drop.
    pub async fn drop_refs(&self, repo: &Path, references: &[String]) {
        if references.is_empty() {
            return;
        }
        if references.len() == 1 {
            let _ = self
                .git
                .run(
                    Some(repo),
                    ["update-ref", "-d", &references[0]],
                    QUERY_TIMEOUT,
                )
                .await;
            return;
        }
        let mut args = vec![
            "for-each-ref".to_string(),
            "--format=delete %(refname)".to_string(),
        ];
        args.extend(references.iter().cloned());
        if let Ok(cmds) = self.git.run(Some(repo), args, QUERY_TIMEOUT).await {
            if cmds.trim().is_empty() {
                return;
            }
            if self
                .git
                .run_with_input(
                    Some(repo),
                    ["update-ref", "--stdin"],
                    cmds.as_bytes(),
                    QUERY_TIMEOUT,
                )
                .await
                .is_ok()
            {
                return;
            }
        }
        for reference in references {
            let _ = self
                .git
                .run(Some(repo), ["update-ref", "-d", reference], QUERY_TIMEOUT)
                .await;
        }
    }

    /// `(files, added, removed)` between two commits, binary files
    /// counted as files with no lines.
    pub async fn change_count(
        &self,
        repo: &Path,
        from: &str,
        to: &str,
    ) -> Result<(u32, u32, u32), Error> {
        let out = self
            .git
            .run(
                Some(repo),
                ["diff", "--numstat", "--no-renames", from, to],
                QUERY_TIMEOUT,
            )
            .await?;
        let mut counts = (0, 0, 0);
        for line in out.lines() {
            let mut parts = line.split('\t');
            let added = parts
                .next()
                .and_then(|n| n.parse::<u32>().ok())
                .unwrap_or(0);
            let removed = parts
                .next()
                .and_then(|n| n.parse::<u32>().ok())
                .unwrap_or(0);
            counts.0 += 1;
            counts.1 += added;
            counts.2 += removed;
        }
        Ok(counts)
    }

    /// Every directory under the worktrees root, whether or not a record
    /// claims it. Startup uses this to find directories no row knows.
    pub fn worktree_dirs(&self) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(self.store.worktrees_dir()) else {
            return Vec::new();
        };
        entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect()
    }

    /// Read a blob at a commit. Used for the base side of a diff and for
    /// files the pull request deleted.
    pub async fn show_blob(
        &self,
        bare: &std::path::Path,
        commit: &str,
        path: &str,
    ) -> Result<String, Error> {
        self.git
            .run(
                Some(bare),
                ["show", &format!("{commit}:{path}")],
                QUERY_TIMEOUT,
            )
            .await
    }

    pub fn git(&self) -> &Git {
        &self.git
    }
}

/// The SSH git would pick, in its own order: a command, from
/// `GIT_SSH_COMMAND` or `core.sshCommand`, then a `GIT_SSH` program, then
/// `ssh`, with batch mode added. A `GIT_SSH` program is run as it is, with
/// no shell, so quote it as one word and use the batch flag for its dialect.
pub(crate) fn batch_ssh_command(command: Option<String>, program: Option<String>) -> String {
    if let Some(command) = command.filter(|arg| !arg.trim().is_empty()) {
        return format!("{command} -o BatchMode=yes");
    }
    let Some(program) = program.filter(|arg| !arg.trim().is_empty()) else {
        return "ssh -o BatchMode=yes".to_string();
    };
    let quoted = format!("'{}'", program.replace('\'', r"'\''"));
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&program)
        .to_ascii_lowercase();
    if matches!(name.trim_end_matches(".exe"), "plink" | "tortoiseplink") {
        format!("{quoted} -batch")
    } else {
        format!("{quoted} -o BatchMode=yes")
    }
}

/// Why a push did not go.
#[derive(Debug, thiserror::Error)]
pub enum PushError {
    /// The remote's branch has commits HEAD doesn't: a push would have to
    /// force, and Perch never does.
    #[error("the remote's branch has commits this one doesn't")]
    Rejected,
    /// The remote wouldn't take the credentials, or there were none that
    /// could be given without a prompt.
    #[error("could not authenticate: {0}")]
    Auth(String),
    #[error(transparent)]
    Other(Error),
}

impl PushError {
    /// Told apart by what git says, which is English whatever the
    /// reader's locale: `Git` runs it with `LC_ALL=C`.
    fn from_git(error: Error) -> Self {
        let Error::Git { stderr, .. } = &error else {
            return Self::Other(error);
        };
        let said = stderr.to_ascii_lowercase();
        if said.contains("[rejected]") || said.contains("non-fast-forward") {
            return Self::Rejected;
        }
        const AUTH: [&str; 8] = [
            "permission denied",
            "authentication failed",
            "could not read username",
            "could not read password",
            "terminal prompts disabled",
            "host key verification failed",
            "invalid username or password",
            "returned error: 403",
        ];
        if AUTH.iter().any(|needle| said.contains(needle)) {
            return Self::Auth(stderr.clone());
        }
        Self::Other(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_server_object_rejections_trigger_the_source_branch_fallback() {
        let sha = "a".repeat(40);
        for error in [
            format!("fatal: git upload-pack: not our ref {sha}"),
            format!("fatal: remote error: SHA {sha} is not valid"),
            format!("Server does not allow request for unadvertised object {sha}"),
        ] {
            assert!(remote_rejected_object(&error, &sha));
        }
        assert!(!remote_rejected_object("credentials are not valid", &sha));
        assert!(!remote_rejected_object(
            "fatal: couldn't find remote ref refs/heads/missing-base",
            &sha
        ));
    }

    #[test]
    fn the_symref_line_names_the_default_branch() {
        let out = "ref: refs/heads/develop\tHEAD\n0123abcd\tHEAD\n";
        assert_eq!(parse_symref_head(out).as_deref(), Some("develop"));
    }

    #[test]
    fn a_detached_remote_head_has_no_symref_line() {
        assert_eq!(parse_symref_head("0123abcd\tHEAD\n"), None);
        assert_eq!(parse_symref_head(""), None);
    }

    #[test]
    fn the_base_comes_first_and_each_other_name_once() {
        let refs: Vec<String> = [
            "refs/heads/feature",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/fix",
            "refs/heads/main",
            "refs/remotes/origin/feature",
            "refs/remotes/origin/main",
            "refs/remotes/fork/other",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let bases = order_bases(&refs, Some("origin"), "main");
        let labels: Vec<String> = bases.iter().map(BaseBranch::label).collect();
        assert_eq!(labels, ["origin/main", "main", "feature", "origin/fix"]);
    }

    #[test]
    fn a_clone_with_no_remote_lists_its_branches() {
        let refs: Vec<String> = ["refs/heads/b", "refs/heads/main", "refs/heads/a"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let labels: Vec<String> = order_bases(&refs, None, "main")
            .iter()
            .map(BaseBranch::label)
            .collect();
        assert_eq!(labels, ["main", "b", "a"]);
    }

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            // Not the developer's own config: a `commit.gpgsign` there asks for
            // a passphrase, and fails the commit when none is given.
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A bare remote with `main`, and a clone of it on `feature` one
    /// commit past `main`.
    fn clone_with_feature(dir: &Path) -> (PathBuf, PathBuf) {
        let remote = dir.join("remote.git");
        let seed = dir.join("seed");
        std::fs::create_dir_all(&seed).unwrap();
        git(
            dir,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                remote.to_str().unwrap(),
            ],
        );
        git(&seed, &["init", "-q", "-b", "main"]);
        git(&seed, &["config", "user.name", "Perch Test"]);
        git(&seed, &["config", "user.email", "perch@example.com"]);
        std::fs::write(seed.join("a.txt"), "a\n").unwrap();
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "-q", "-m", "first"]);
        git(&seed, &["push", "-q", remote.to_str().unwrap(), "main"]);
        let clone = dir.join("clone");
        git(
            dir,
            &[
                "clone",
                "-q",
                remote.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        git(&clone, &["config", "user.name", "Perch Test"]);
        git(&clone, &["config", "user.email", "perch@example.com"]);
        git(&clone, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(clone.join("b.txt"), "b\n").unwrap();
        git(&clone, &["add", "-A"]);
        git(&clone, &["commit", "-q", "-m", "Add b", "-m", "Because b."]);
        (remote, clone)
    }

    fn preparer(dir: &Path) -> Preparer {
        Preparer::new(Store::new(dir.join("store")), None)
    }

    /// The objects `rev`'s tree has that `repo` does not.
    fn missing(repo: &Path, rev: &str) -> usize {
        git(
            repo,
            &[
                "rev-list",
                "--objects",
                "--missing=print",
                &format!("{rev}^{{tree}}"),
            ],
        )
        .lines()
        .filter(|line| line.starts_with('?'))
        .count()
    }

    /// A partial clone gets a tree's files ahead of a checkout, saying how
    /// it goes; a full clone is asked for nothing.
    /// A checkout cloned for the reader lands whole at the place asked,
    /// leaves no staging folder, and is refused over a folder already
    /// there; one that fails leaves nothing.
    #[tokio::test]
    async fn a_checkout_is_cloned_whole_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let (remote, _clone) = clone_with_feature(dir.path());
        let url = format!("file://{}", remote.display());
        let preparer = preparer(dir.path());
        let dest = dir.path().join("code/widgets");
        preparer.clone_checkout(&url, &dest).await.unwrap();
        assert!(dest.join(".git").is_dir());
        let beside = |dir: &Path| -> Vec<String> {
            std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(beside(&dir.path().join("code")), ["widgets"]);
        assert!(dest.join("a.txt").is_file(), "the files are checked out");
        let origin = git(&dest, &["remote", "get-url", "origin"]);
        assert_eq!(origin.trim(), url);

        assert!(preparer.clone_checkout(&url, &dest).await.is_err());
        let missing = dir.path().join("code/missing");
        let gone = format!("file://{}", dir.path().join("nowhere.git").display());
        assert!(preparer.clone_checkout(&gone, &missing).await.is_err());
        assert!(!missing.exists());
        assert_eq!(beside(&dir.path().join("code")), ["widgets"]);

        // A link that leads nowhere is in the way too, and a folder of
        // the reader's with a name like the staging one's is left alone.
        let link = dir.path().join("code/linked");
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &link).unwrap();
        assert!(preparer.clone_checkout(&url, &link).await.is_err());
        let theirs = dir.path().join("code/other.partial");
        std::fs::create_dir_all(&theirs).unwrap();
        preparer
            .clone_checkout(&url, &dir.path().join("code/other"))
            .await
            .unwrap();
        assert!(theirs.is_dir());

        // Two at once for one place: one clones, the other finds it there.
        let twice = dir.path().join("code/twice");
        let (first, second) = tokio::join!(
            preparer.clone_checkout(&url, &twice),
            preparer.clone_checkout(&url, &twice)
        );
        assert!(first.is_ok() != second.is_ok(), "{first:?} {second:?}");
        assert!(twice.join(".git").is_dir());
    }

    #[tokio::test]
    async fn a_partial_clone_downloads_a_trees_files_before_its_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let (remote, _clone) = clone_with_feature(dir.path());
        git(&remote, &["config", "uploadpack.allowFilter", "true"]);
        git(
            &remote,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        let url = format!("file://{}", remote.display());
        let partial = dir.path().join("partial.git");
        let full = dir.path().join("full.git");
        for (args, to) in [(vec!["--filter=blob:none"], &partial), (Vec::new(), &full)] {
            let mut clone = vec!["clone", "-q", "--bare"];
            clone.extend(args);
            clone.extend([url.as_str(), to.to_str().unwrap()]);
            git(dir.path(), &clone);
        }
        assert_eq!(missing(&partial, "main"), 1, "a.txt is not here yet");

        let preparer = preparer(dir.path());
        let mut steps = Vec::new();
        preparer
            .fill_blobs(&partial, "main", &mut |step| steps.push(step))
            .await
            .unwrap();
        assert_eq!(missing(&partial, "main"), 0);
        assert!(
            steps
                .iter()
                .any(|step| matches!(step, Step::Downloading { .. })),
            "{steps:?}"
        );

        let mut steps = Vec::new();
        preparer
            .fill_blobs(&full, "main", &mut |step| steps.push(step))
            .await
            .unwrap();
        assert!(steps.is_empty(), "{steps:?}");
    }

    #[tokio::test]
    async fn a_push_with_the_readers_git_sets_the_upstream_and_again_is_a_no_op() {
        let dir = tempfile::tempdir().unwrap();
        let (remote, clone) = clone_with_feature(dir.path());
        let preparer = preparer(dir.path());

        preparer
            .push_branch(&clone, "origin", "feature", true)
            .await
            .unwrap();

        assert_eq!(
            git(&remote, &["rev-parse", "refs/heads/feature"]),
            git(&clone, &["rev-parse", "HEAD"])
        );
        assert_eq!(
            git(&clone, &["rev-parse", "--abbrev-ref", "feature@{upstream}"]),
            "origin/feature"
        );
        preparer
            .push_branch(&clone, "origin", "feature", true)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_push_with_perchs_git_tracks_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (remote, clone) = clone_with_feature(dir.path());

        preparer(dir.path())
            .push_branch(&clone, "origin", "feature", false)
            .await
            .unwrap();

        assert_eq!(
            git(&remote, &["rev-parse", "refs/heads/feature"]),
            git(&clone, &["rev-parse", "HEAD"])
        );
        let upstream = std::process::Command::new("git")
            .current_dir(&clone)
            .args(["rev-parse", "--abbrev-ref", "feature@{upstream}"])
            .output()
            .unwrap();
        assert!(!upstream.status.success());
    }

    #[tokio::test]
    async fn a_push_the_remote_is_ahead_of_is_refused_and_not_forced() {
        let dir = tempfile::tempdir().unwrap();
        let (remote, clone) = clone_with_feature(dir.path());
        // Someone else's commit on the remote's feature, one this clone
        // doesn't have.
        let other = dir.path().join("other");
        git(
            dir.path(),
            &[
                "clone",
                "-q",
                remote.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        git(&other, &["config", "user.name", "Other"]);
        git(&other, &["config", "user.email", "other@example.com"]);
        git(&other, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(other.join("c.txt"), "c\n").unwrap();
        git(&other, &["add", "-A"]);
        git(&other, &["commit", "-q", "-m", "Add c"]);
        git(&other, &["push", "-q", "origin", "feature"]);
        let theirs = git(&other, &["rev-parse", "HEAD"]);

        let pushed = preparer(dir.path())
            .push_branch(&clone, "origin", "feature", true)
            .await;

        assert!(matches!(pushed, Err(PushError::Rejected)), "{pushed:?}");
        assert_eq!(git(&remote, &["rev-parse", "refs/heads/feature"]), theirs);
    }

    #[test]
    fn batch_mode_goes_on_the_ssh_git_would_pick() {
        let some = |s: &str| Some(s.to_string());
        assert_eq!(batch_ssh_command(None, None), "ssh -o BatchMode=yes");
        assert_eq!(
            batch_ssh_command(some("  "), some("\t")),
            "ssh -o BatchMode=yes"
        );
        assert_eq!(
            batch_ssh_command(some(" "), some("/opt/ssh")),
            "'/opt/ssh' -o BatchMode=yes"
        );
        assert_eq!(
            batch_ssh_command(some("ssh -i ~/.ssh/work"), some("/usr/bin/other")),
            "ssh -i ~/.ssh/work -o BatchMode=yes"
        );
        // A `GIT_SSH` program is kept, not swapped for plain `ssh`.
        assert_eq!(
            batch_ssh_command(None, some("/opt/it's/ssh")),
            r"'/opt/it'\''s/ssh' -o BatchMode=yes"
        );
        assert_eq!(
            batch_ssh_command(None, some(r"C:\PuTTY\plink.exe")),
            r"'C:\PuTTY\plink.exe' -batch"
        );
    }

    /// The batch-mode SSH reaches git through `GIT_SSH_COMMAND`, which
    /// outranks a `GIT_SSH_COMMAND` of the reader's own.
    #[tokio::test]
    async fn a_fetch_from_a_clone_runs_its_ssh_in_batch_mode() {
        if ["GIT_SSH_COMMAND", "GIT_SSH"]
            .iter()
            .any(|key| std::env::var(key).is_ok_and(|s| !s.trim().is_empty()))
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (_remote, clone) = clone_with_feature(dir.path());
        let said = dir.path().join("ssh-args");
        let ssh = dir.path().join("fake-ssh");
        std::fs::write(
            &ssh,
            format!("#!/bin/sh\necho \"$@\" > '{}'\nexit 1\n", said.display()),
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        git(
            &clone,
            &["remote", "add", "far", "ssh://perch.invalid/repo.git"],
        );
        git(
            &clone,
            &["config", "core.sshCommand", ssh.to_str().unwrap()],
        );

        let fetched = preparer(dir.path())
            .fetch_branch(&clone, "far", "main")
            .await;

        assert!(fetched.is_err());
        let said = std::fs::read_to_string(&said).unwrap();
        assert!(said.starts_with("-o BatchMode=yes"), "{said}");
    }

    #[test]
    fn what_git_says_tells_a_refusal_from_a_credential_from_the_rest() {
        let said = |stderr: &str| {
            PushError::from_git(Error::Git {
                status: 1,
                stderr: stderr.into(),
            })
        };
        assert!(matches!(
            said(" ! [rejected]        HEAD -> feature (fetch first)"),
            PushError::Rejected
        ));
        assert!(matches!(
            said("git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository."),
            PushError::Auth(_)
        ));
        assert!(matches!(
            said("fatal: could not read Username for 'https://github.com': terminal prompts disabled"),
            PushError::Auth(_)
        ));
        assert!(matches!(
            said(" ! [remote rejected] HEAD -> feature (protected branch hook declined)"),
            PushError::Other(_)
        ));
        assert!(matches!(
            PushError::from_git(Error::Timeout),
            PushError::Other(Error::Timeout)
        ));
    }

    #[tokio::test]
    async fn readiness_counts_the_commits_the_dirt_and_names_the_branch() {
        let dir = tempfile::tempdir().unwrap();
        let (_remote, clone) = clone_with_feature(dir.path());
        std::fs::write(clone.join("a.txt"), "changed\n").unwrap();
        std::fs::write(clone.join("new.txt"), "new\n").unwrap();
        git(&clone, &["commit", "-q", "--allow-empty", "-m", "Second"]);

        let ready = crate::branch_readiness(&Git::plain(), &clone, "origin/main")
            .await
            .unwrap();

        assert_eq!(ready.ahead, 2);
        assert_eq!(ready.dirty_files, 2);
        assert_eq!(ready.head_branch.as_deref(), Some("feature"));
        assert_eq!(
            ready.commits,
            [
                ("Add b".to_string(), "Because b.".to_string()),
                ("Second".to_string(), String::new()),
            ]
        );

        git(&clone, &["checkout", "-q", "--detach"]);
        let detached = crate::branch_readiness(&Git::plain(), &clone, "origin/main")
            .await
            .unwrap();
        assert_eq!(detached.head_branch, None);
    }

    #[test]
    fn home_refs_sit_in_their_own_namespace() {
        assert_eq!(home_ref("main"), "refs/perch/home/main");
        assert!(!home_ref("main").starts_with("refs/heads/"));
    }

    #[tokio::test]
    async fn stale_dirty_worktree_computes_merge_base_against_on_disk_head() {
        let dir = tempfile::tempdir().unwrap();
        let (remote, clone) = clone_with_feature(dir.path());
        let b1 = git(&clone, &["rev-parse", "origin/main"]);
        let h1 = git(&clone, &["rev-parse", "HEAD"]);
        git(
            &clone,
            &[
                "push",
                "-q",
                remote.to_str().unwrap(),
                "HEAD:refs/pull/7/head",
            ],
        );

        let repo_id = RepoKey::github("org/repo").unwrap();
        let prep = preparer(dir.path());
        let bare = prep.store.bare_path(&repo_id);
        std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git(
            dir.path(),
            &[
                "clone",
                "-q",
                "--bare",
                remote.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );

        let first = prep
            .prepare(&repo_id, 7, &h1, "main", "feature", |_| {})
            .await
            .unwrap();
        assert_eq!(first.head_sha, h1);
        assert_eq!(first.merge_base, b1);
        assert_eq!(first.stale, None);

        // Leave an uncommitted edit in the PR worktree.
        std::fs::write(first.worktree.join("b.txt"), "dirty local edit\n").unwrap();

        // Advance `main` to B2 and rebase the PR onto B2 as H2 on remote.
        git(&clone, &["checkout", "-q", "main"]);
        std::fs::write(clone.join("main2.txt"), "m2\n").unwrap();
        git(&clone, &["add", "-A"]);
        git(&clone, &["commit", "-q", "-m", "main advance"]);
        let b2 = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["push", "-q", remote.to_str().unwrap(), "main"]);

        git(&clone, &["checkout", "-q", "feature"]);
        git(&clone, &["rebase", "-q", "main"]);
        let h2 = git(&clone, &["rev-parse", "HEAD"]);
        assert_ne!(h1, h2);
        assert_ne!(b1, b2);
        git(
            &clone,
            &[
                "push",
                "-q",
                "--force",
                remote.to_str().unwrap(),
                "HEAD:refs/pull/7/head",
            ],
        );

        let second = prep
            .prepare(&repo_id, 7, &h2, "main", "feature", |_| {})
            .await
            .unwrap();
        assert_eq!(second.head_sha, h1);
        assert_eq!(second.stale.as_deref(), Some(h2.as_str()));
        assert_eq!(second.merge_base, b1);
    }

    #[tokio::test]
    async fn unrelated_histories_return_no_merge_base() {
        let dir = tempfile::tempdir().unwrap();
        let (remote, clone) = clone_with_feature(dir.path());
        git(&clone, &["checkout", "-q", "--orphan", "unrelated"]);
        git(&clone, &["rm", "-rfq", "."]);
        std::fs::write(clone.join("u.txt"), "u\n").unwrap();
        git(&clone, &["add", "-A"]);
        git(&clone, &["commit", "-q", "-m", "orphan"]);
        let orphan = git(&clone, &["rev-parse", "HEAD"]);
        git(
            &clone,
            &[
                "push",
                "-q",
                remote.to_str().unwrap(),
                "HEAD:refs/pull/8/head",
            ],
        );

        let repo_id = RepoKey::github("org/repo").unwrap();
        let prep = preparer(dir.path());
        let bare = prep.store.bare_path(&repo_id);
        std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git(
            dir.path(),
            &[
                "clone",
                "-q",
                "--bare",
                remote.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );

        let err = prep
            .prepare(&repo_id, 8, &orphan, "main", "unrelated", |_| {})
            .await
            .unwrap_err();
        assert!(matches!(err, Error::NoMergeBase), "got {err:?}");
    }

    #[tokio::test]
    async fn prepare_change_bare_fetches_updates_without_creating_a_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let (remote, clone) = clone_with_feature(dir.path());
        let base = git(&clone, &["rev-parse", "main"]);
        let h1 = git(&clone, &["rev-parse", "feature"]);
        git(
            &clone,
            &[
                "push",
                "-q",
                remote.to_str().unwrap(),
                "feature:refs/pull/9/head",
            ],
        );

        let repo_id = RepoKey::github("org/repo").unwrap();
        let prep = preparer(dir.path());
        let bare = prep.store.bare_path(&repo_id);
        std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git(
            dir.path(),
            &[
                "clone",
                "-q",
                "--bare",
                remote.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );

        let spec1 = perch_core::ChangeRefSpec::github(9, h1.clone()).unwrap();
        let (got_bare, got_head, got_base) = prep
            .prepare_change_bare(&repo_id, 9, &spec1, "main")
            .await
            .unwrap();
        assert_eq!(got_bare, bare);
        assert_eq!(got_head, h1);
        assert_eq!(got_base, base);
        assert!(
            prep.worktree_dirs().is_empty(),
            "bare preparation must not create a worktree"
        );

        // Push a second commit to the PR and re-prepare bare.
        git(&clone, &["checkout", "-q", "feature"]);
        std::fs::write(clone.join("c.txt"), "second commit\n").unwrap();
        git(&clone, &["add", "c.txt"]);
        git(&clone, &["commit", "-q", "-m", "second"]);
        let h2 = git(&clone, &["rev-parse", "HEAD"]);
        git(
            &clone,
            &[
                "push",
                "-q",
                remote.to_str().unwrap(),
                "HEAD:refs/pull/9/head",
            ],
        );

        let spec2 = perch_core::ChangeRefSpec::github(9, h2.clone()).unwrap();
        let (_, got_head2, got_base2) = prep
            .prepare_change_bare(&repo_id, 9, &spec2, "main")
            .await
            .unwrap();
        assert_eq!(got_head2, h2);
        assert_eq!(got_base2, base);
        assert!(prep.worktree_dirs().is_empty());
    }
}
