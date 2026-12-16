//! Finding the branches a repository's roots have checked out.
//!
//! A root is a directory the user declared in config under a repository: a
//! clone of it, or a worktree of one. Asking it `git worktree
//! list` gives every worktree of that repository, the root itself included,
//! and each one on a branch other than the base is a worktree of the
//! reader's own. A remote on a configured forge identifies the repository by
//! host and path. The scan prefers `upstream`, then `origin`, then other remotes.
//! All refs and remotes are read from disk.

use std::path::{Path, PathBuf};
use std::time::Duration;

use perch_core::RepoKey;

use crate::cmd::Git;
use crate::Error;

const QUERY_TIMEOUT: Duration = Duration::from_secs(30);

/// One line of `git worktree list --porcelain`, as a checkout on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    pub head_sha: String,
    /// The repository's own working directory, the one `git clone` made,
    /// as opposed to a linked worktree.
    pub is_main: bool,
    /// Git still has a record of it but the directory is gone.
    pub prunable: bool,
}

/// What a root has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootScan {
    /// The repository identified by the selected remote on a configured forge.
    pub repo: Option<RepoKey>,
    /// The remote that named it: `upstream` over `origin` over any other.
    /// None when `repo` is.
    pub remote: Option<String>,
    /// The base branch: the remote's HEAD, else the `base` the caller gave,
    /// else `main` or `master`, whichever exists.
    pub base: String,
    /// What a branch is diffed against: `<remote>/<base>` for a forge-backed
    /// root whose remote has the base, since the branch left the base as
    /// the remote had it; `<base>` itself for a local root, and for a
    /// forge-backed root whose remote was added but never fetched, which has no
    /// copy of the base yet.
    pub base_ref: String,
    pub entries: Vec<WorktreeEntry>,
}

/// Parse `git worktree list --porcelain`.
///
/// Entries are blank-line separated stanzas of `worktree <path>`, `HEAD
/// <sha>`, and one of `branch <ref>`, `detached` or `bare`; `locked` and
/// `prunable` lines may follow; only `prunable` matters. The first stanza is the
/// main worktree. A `bare` stanza is the repository itself and has no
/// working directory, so it is not an entry.
pub fn parse_worktree_list(porcelain: &str) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut first = true;

    for stanza in porcelain.split("\n\n") {
        let mut path = None;
        let mut head = None;
        let mut branch = None;
        let mut bare = false;
        let mut prunable = false;

        for line in stanza.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(unquote(p));
            } else if let Some(sha) = line.strip_prefix("HEAD ") {
                head = Some(sha.trim().to_string());
            } else if let Some(r) = line.strip_prefix("branch ") {
                let r = r.trim();
                branch = Some(r.strip_prefix("refs/heads/").unwrap_or(r).to_string());
            } else if line == "bare" {
                bare = true;
            } else if line == "prunable" || line.starts_with("prunable ") {
                prunable = true;
            }
        }

        let Some(path) = path else { continue };
        let is_main = first;
        first = false;
        if bare {
            continue;
        }
        entries.push(WorktreeEntry {
            path: PathBuf::from(path),
            branch,
            head_sha: head.unwrap_or_default(),
            is_main,
            prunable,
        });
    }

    entries
}

/// Undo the C-style quoting git applies to unusual paths when
/// `core.quotePath` is on: `"caf\303\251"` becomes `café`. A path that is
/// not wrapped in double quotes is taken as it is.
fn unquote(path: &str) -> String {
    let Some(inner) = path.strip_prefix('"').and_then(|p| p.strip_suffix('"')) else {
        return path.to_string();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut chars = inner.bytes().peekable();
    while let Some(b) = chars.next() {
        if b != b'\\' {
            bytes.push(b);
            continue;
        }
        match chars.next() {
            Some(d @ b'0'..=b'7') => {
                let mut value = u32::from(d - b'0');
                for _ in 0..2 {
                    match chars.peek() {
                        Some(&o @ b'0'..=b'7') => {
                            value = value * 8 + u32::from(o - b'0');
                            chars.next();
                        }
                        _ => break,
                    }
                }
                bytes.push(value as u8);
            }
            Some(b'n') => bytes.push(b'\n'),
            Some(b't') => bytes.push(b'\t'),
            Some(other) => bytes.push(other),
            None => bytes.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `(name, url)` for each `(fetch)` line of `git remote -v`, in order.
///
/// Each remote prints twice, once for fetching and once for pushing, with
/// the name and URL separated by a tab and the URL and its role by a space.
/// The push URL can differ from the fetch one, but the fetch URL is where
/// the repository comes from, so that is the one that names it. A partial
/// clone's fetch line ends in its filter, `(fetch) [blob:none]`, and is a
/// fetch line all the same.
pub fn parse_remotes(remote_v: &str) -> Vec<(String, String)> {
    remote_v
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.trim_end().split_once('\t')?;
            let url = rest
                .strip_suffix(" (fetch)")
                .or_else(|| rest.rsplit_once(" (fetch) [").map(|(url, _)| url))?;
            Some((name.to_string(), url.to_string()))
        })
        .collect()
}

/// A root's remotes, `(name, url)` for each, as `git remote -v` lists
/// them. An error when the root is not inside a git checkout, which is
/// the first thing a caller with a directory from config finds out.
pub async fn remotes(git: &Git, root: &Path) -> Result<Vec<(String, String)>, Error> {
    let listing = git.run(Some(root), ["remote", "-v"], QUERY_TIMEOUT).await?;
    Ok(parse_remotes(&listing))
}

/// Canonical `RepoKey` from a remote URL on one of `hosts`, supporting
/// arbitrary subgroup nesting (`https://gitlab.example/a/b/c.git`,
/// `git@gitlab.example:a/b/c.git`, `ssh://git@gitlab.example:2222/a/b/c`).
pub fn repo_key_from_remote(url: &str, hosts: &[&str]) -> Option<RepoKey> {
    let url = url.trim();
    let (scheme, authority, path) = if let Some((scheme, rest)) = url.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let authority = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        (Some(scheme.to_ascii_lowercase()), authority, path)
    } else {
        // A colon inside a bracketed IPv6 literal belongs to the host. An
        // '@' inside the remote path is part of the repository name.
        let address = url
            .split_once('@')
            .filter(|(user, _)| !user.contains([':', '/']))
            .map_or(url, |(_, address)| address);
        let (host, path) = if address.starts_with('[') {
            let end = address.find(']')? + 1;
            (&address[..end], address[end..].strip_prefix(':')?)
        } else {
            address.split_once(':')?
        };
        (None, host, path)
    };
    let (default_port, ssh) = match scheme.as_deref() {
        Some("http") => (80, false),
        Some("https") => (443, false),
        Some("git") => (9418, false),
        None | Some("ssh" | "ssh+git" | "git+ssh") => (22, true),
        _ => return None,
    };
    let authority = RepoKey::normalize_host(authority).ok()?;
    let configured = |wanted: &str| {
        hosts
            .iter()
            .copied()
            .find(|host| RepoKey::normalize_host(host).is_ok_and(|configured| configured == wanted))
    };
    if scheme.is_none() {
        // Older Perch versions stored a ported forge as git@host:port:owner/repo.
        if let Some((port, path)) = path
            .split_once(':')
            .filter(|(port, _)| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
        {
            let host = configured(&format!("{authority}:{}", port.parse::<u16>().ok()?))?;
            return RepoKey::new(host, path).ok();
        }
    }
    let host = configured(&authority).or_else(|| {
        // An SSH transport can use a distinct port for an unported web
        // host. An explicit nondefault HTTP(S) port identifies its own forge.
        let explicit = authority
            .rsplit_once(':')
            .and_then(|(host, port)| Some((host, port.parse::<u16>().ok()?)));
        match explicit {
            Some((host, port)) if ssh || port == default_port => configured(host),
            None if !ssh => configured(&format!("{authority}:{default_port}")),
            _ => None,
        }
    })?;
    RepoKey::new(host, path).ok()
}

/// The preferred remote matching any configured forge host: `upstream`, then
/// `origin`, then the first other matching remote.
pub fn forge_remote(remotes: &[(String, String)], hosts: &[&str]) -> Option<(String, RepoKey)> {
    forge_remote_with(remotes, |url| repo_key_from_remote(url, hosts))
}

pub fn forge_remote_with(
    remotes: &[(String, String)],
    parse: impl Fn(&str) -> Option<RepoKey>,
) -> Option<(String, RepoKey)> {
    const PREFERRED: [&str; 2] = ["upstream", "origin"];
    let named = PREFERRED
        .iter()
        .filter_map(|preferred| remotes.iter().find(|(name, _)| name == preferred));
    let others = remotes
        .iter()
        .filter(|(name, _)| !PREFERRED.contains(&name.as_str()));
    named
        .chain(others)
        .find_map(|(name, url)| parse(url).map(|key| (name.clone(), key)))
}

/// The two-segment GitHub path of a remote on a configured forge.
pub fn repo_from_remote(url: &str, hosts: &[&str]) -> Option<String> {
    let key = repo_key_from_remote(url, hosts)?;
    (key.path().split('/').count() == 2).then(|| key.path().to_owned())
}

/// The remote that decides which repository a root is: `upstream` if it is
/// on GitHub, else `origin` if it is, else the first other GitHub remote.
/// `(remote name, owner/repo)`. A fork's `origin` is the reader's own copy;
/// its `upstream` is the repository the pull requests are on.
pub fn github_remote(remotes: &[(String, String)], hosts: &[&str]) -> Option<(String, String)> {
    const PREFERRED: [&str; 2] = ["upstream", "origin"];
    let named = PREFERRED
        .iter()
        .filter_map(|preferred| remotes.iter().find(|(name, _)| name == preferred));
    let others = remotes
        .iter()
        .filter(|(name, _)| !PREFERRED.contains(&name.as_str()));
    named
        .chain(others)
        .find_map(|(name, url)| repo_from_remote(url, hosts).map(|slug| (name.clone(), slug)))
}

/// Ask a root what it has checked out, and which repository it is.
///
/// A root that is not inside a git checkout is an error from the first
/// command. The preferred remote on a configured host supplies both
/// `repo` and `remote`. A root without a recognized remote leaves both unset.
/// The base branch is the remote's HEAD when a
/// clone or fetch recorded one, else the `base` given, else `main` or
/// `master`, whichever the root has; a root with none of those is an error,
/// since there would be nothing to diff a branch against. A branch is
/// diffed against the remote's copy of the base when the remote has one,
/// and against the base itself when it does not: a fork's `upstream`,
/// added by hand and not yet fetched, names the repository without having
/// a branch to diff against. Nothing here touches the network: remotes
/// come from the root's config and a remote HEAD from a ref already on
/// disk.
pub async fn scan_root(
    git: &Git,
    root: &Path,
    base: Option<&str>,
    parse: impl Fn(&str) -> Option<RepoKey>,
) -> Result<RootScan, Error> {
    let listing = git
        .run(
            Some(root),
            ["worktree", "list", "--porcelain"],
            QUERY_TIMEOUT,
        )
        .await?;
    let entries = parse_worktree_list(&listing);

    let (remote, repo) = forge_remote_with(&remotes(git, root).await?, parse).unzip();

    // The remote's HEAD is a branch the remote has by construction; a base
    // from anywhere else is checked against the remote before the diff is
    // pointed at it.
    let mut resolved = None;
    let mut remote_has_base = false;
    if let Some(remote) = &remote {
        resolved = remote_head(git, root, remote).await;
        remote_has_base = resolved.is_some();
    }
    if resolved.is_none() {
        resolved = base.map(str::to_string);
    }
    if resolved.is_none() {
        for candidate in ["main", "master"] {
            if has_ref(git, root, &format!("refs/heads/{candidate}")).await {
                resolved = Some(candidate.to_string());
                break;
            }
        }
    }
    let base = resolved.ok_or_else(|| Error::NoBase {
        root: root.to_path_buf(),
    })?;
    if let (Some(remote), false) = (&remote, remote_has_base) {
        remote_has_base = has_ref(git, root, &format!("refs/remotes/{remote}/{base}")).await;
    }
    let base_ref = match &remote {
        Some(remote) if remote_has_base => format!("{remote}/{base}"),
        _ => base.clone(),
    };

    Ok(RootScan {
        repo,
        remote,
        base,
        base_ref,
        entries,
    })
}

/// The branch `refs/remotes/<remote>/HEAD` points at, which `git clone` sets
/// and `git remote set-head` can. None when the remote has never been
/// fetched, or its HEAD was never recorded.
async fn remote_head(git: &Git, root: &Path, remote: &str) -> Option<String> {
    let prefix = format!("refs/remotes/{remote}/");
    git.run(
        Some(root),
        ["symbolic-ref", "--quiet", &format!("{prefix}HEAD")],
        QUERY_TIMEOUT,
    )
    .await
    .ok()
    .and_then(|target| {
        target
            .trim()
            .strip_prefix(prefix.as_str())
            .filter(|name| !name.is_empty())
            .map(str::to_string)
    })
}

/// Whether a ref, spelled in full, exists in the root's repository.
async fn has_ref(git: &Git, root: &Path, full_ref: &str) -> bool {
    git.run(
        Some(root),
        ["rev-parse", "--verify", "--quiet", full_ref],
        QUERY_TIMEOUT,
    )
    .await
    .is_ok()
}

/// Whether the repository at `dir` has a local branch named `branch`.
/// An error is git failing, not the answer no.
pub async fn branch_exists(git: &Git, dir: &Path, branch: &str) -> Result<bool, Error> {
    // A pattern also matches the refs below it, `<branch>/x`, so the
    // lines are compared whole.
    let full = format!("refs/heads/{branch}");
    let out = git
        .run(
            Some(dir),
            ["for-each-ref", "--format=%(refname)", full.as_str()],
            QUERY_TIMEOUT,
        )
        .await?;
    Ok(out.lines().any(|line| line.trim() == full))
}

/// The names `branch` was renamed from, newest first, as its reflog has
/// them: `git branch -m old new` moves `old`'s reflog to `new` and adds
/// `Branch: renamed refs/heads/old to refs/heads/new`. A branch made with
/// `checkout -b` and an old one deleted has no such line, which is how a
/// rename is told from a switch. Empty when the reflog is off.
pub async fn renamed_from(git: &Git, dir: &Path, branch: &str) -> Result<Vec<String>, Error> {
    let full = format!("refs/heads/{branch}");
    let out = git
        .run(
            Some(dir),
            ["reflog", "show", "--format=%gs", full.as_str(), "--"],
            QUERY_TIMEOUT,
        )
        .await?;
    Ok(parse_renames(&out))
}

fn parse_renames(reflog: &str) -> Vec<String> {
    const RENAMED: &str = "branch: renamed refs/heads/";
    reflog
        .lines()
        .filter_map(|line| {
            let head = line.get(..RENAMED.len())?;
            if !head.eq_ignore_ascii_case(RENAMED) {
                return None;
            }
            // Branch names have no spaces, so the first " to " ends the old.
            let (old, _) = line[RENAMED.len()..].split_once(" to refs/heads/")?;
            Some(old.to_string())
        })
        .collect()
}

/// A pull request's base commit as its forge last reported it, and whether
/// the pull request is still open.
#[derive(Clone, Copy, Debug)]
pub struct PullBase<'a> {
    pub sha: &'a str,
    pub open: bool,
}

impl<'a> PullBase<'a> {
    /// `None` when the forge gave no base commit.
    pub fn of(pr: &'a perch_core::PullRequest) -> Option<Self> {
        (!pr.base_sha.is_empty()).then(|| Self {
            sha: &pr.base_sha,
            open: !pr.merged && pr.is_open(),
        })
    }
}

/// The commit a root checkout's branch is diffed against, where `revs`
/// name its base branch as the checkout has it, best first and the local
/// branch last.
///
/// The reader's clone fetches when they say so, so neither `pull`'s commit
/// nor the remote's base is always the newer. A branch that merged a base
/// the clone has not fetched since needs `pull`'s, or the base's own new
/// commits show as its changes. A base merged locally that the forge has
/// not seen pushed needs the remote's, for the same reason: GitLab reports
/// the merge base of the last push, and a cached snapshot is as old as its
/// fetch. So `pull`'s commit is the one unless the pull request is open
/// and the remote's base is ahead of it. A merged or closed pull request
/// keeps `pull`'s, since the base has moved on without it, and so does one
/// whose base has diverged from the remote's. Where the clone lacks
/// `pull`'s commit, the first of `revs` that resolves is next.
pub async fn root_base(
    git: &Git,
    worktree: &Path,
    pull: Option<PullBase<'_>>,
    revs: &[String],
) -> Option<String> {
    let pull_sha = match pull {
        Some(pull) => commit(git, worktree, pull.sha).await,
        None => None,
    };
    if pull.is_some_and(|pull| !pull.open) && pull_sha.is_some() {
        return pull_sha;
    }
    let (local, remotes) = match revs.split_last() {
        Some((local, remotes)) => (Some(local), remotes),
        None => (None, &[][..]),
    };
    let mut remote_sha = None;
    for rev in remotes {
        remote_sha = commit(git, worktree, rev).await;
        if remote_sha.is_some() {
            break;
        }
    }
    match (pull_sha, remote_sha) {
        (Some(pull_sha), Some(remote_sha)) => {
            let behind = git
                .run(
                    Some(worktree),
                    ["merge-base", "--is-ancestor", &pull_sha, &remote_sha],
                    QUERY_TIMEOUT,
                )
                .await
                .is_ok();
            Some(if behind { remote_sha } else { pull_sha })
        }
        (Some(sha), None) | (None, Some(sha)) => Some(sha),
        (None, None) => commit(git, worktree, local?).await,
    }
}

/// The commit `rev` names, when the worktree has it. A full sha verifies
/// whether or not the object is here; `^{commit}` makes rev-parse look.
async fn commit(git: &Git, worktree: &Path, rev: &str) -> Option<String> {
    git.run(
        Some(worktree),
        [
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
        QUERY_TIMEOUT,
    )
    .await
    .ok()
    .map(|sha| sha.trim().to_string())
    .filter(|sha| !sha.is_empty())
}

/// Lines added and removed on a worktree's branch since it left `base_ref`:
/// `git diff base...HEAD`, summed over files. Binary files count for
/// nothing. The `+12 −3` a branch row shows.
pub async fn branch_churn(git: &Git, worktree: &Path, base_ref: &str) -> Result<(u32, u32), Error> {
    let out = git
        .run(
            Some(worktree),
            ["diff", "--numstat", &format!("{base_ref}...HEAD")],
            QUERY_TIMEOUT,
        )
        .await?;
    Ok(sum_numstat(&out))
}

fn sum_numstat(out: &str) -> (u32, u32) {
    out.lines().fold((0, 0), |(added, removed), line| {
        let mut fields = line.split('\t');
        let a = fields
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let r = fields
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        (added + a, removed + r)
    })
}

/// How a worktree's branch stands for a pull request against `base`, a
/// ref the worktree has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchReadiness {
    /// Commits on HEAD that `base` doesn't have.
    pub ahead: u32,
    /// Files `git status` lists: changed, staged or untracked. A pull
    /// request made now would leave them out.
    pub dirty_files: u32,
    /// The branch HEAD is on; `None` when it is detached.
    pub head_branch: Option<String>,
    /// Each commit's subject and body, oldest first, the newest fifty.
    pub commits: Vec<(String, String)>,
}

/// Read a worktree's [`BranchReadiness`]. Reads only.
pub async fn branch_readiness(
    git: &Git,
    worktree: &Path,
    base: &str,
) -> Result<BranchReadiness, Error> {
    let range = format!("{base}..HEAD");
    let (ahead_res, status_res, head_branch_res, log_res) = tokio::join!(
        git.run(
            Some(worktree),
            ["rev-list", "--count", &range],
            QUERY_TIMEOUT,
        ),
        crate::sandbox::status_entries(git, worktree),
        git.run(
            Some(worktree),
            ["symbolic-ref", "--quiet", "--short", "HEAD"],
            QUERY_TIMEOUT,
        ),
        git.run(
            Some(worktree),
            ["log", "-n", "50", "--format=%s%x1f%b%x1e", &range],
            QUERY_TIMEOUT,
        ),
    );
    let ahead = ahead_res?;
    let ahead = ahead
        .trim()
        .parse::<u32>()
        .map_err(|e| Error::Parse(format!("commit count {ahead:?}: {e}")))?;
    let dirty_files = status_res?.len() as u32;
    let head_branch = head_branch_res
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let log = log_res?;
    Ok(BranchReadiness {
        ahead,
        dirty_files,
        head_branch,
        commits: parse_subjects_and_bodies(&log),
    })
}

/// `git log --format=%s%x1f%b%x1e`, newest first, as (subject, body)
/// pairs oldest first.
fn parse_subjects_and_bodies(log: &str) -> Vec<(String, String)> {
    let mut commits: Vec<(String, String)> = log
        .split('\x1e')
        .filter_map(|record| {
            let record = record.trim_start_matches('\n');
            let (subject, body) = record.split_once('\x1f')?;
            Some((subject.trim().to_string(), body.trim().to_string()))
        })
        .collect();
    commits.reverse();
    commits
}

/// When the commit at a worktree's HEAD was made. The last activity of a
/// branch that has no pull request to carry an `updated_at`.
pub async fn head_commit_time(git: &Git, worktree: &Path) -> Result<jiff::Timestamp, Error> {
    let out = git
        .run(Some(worktree), ["log", "-1", "--format=%cI"], QUERY_TIMEOUT)
        .await?;
    let text = out.trim();
    text.parse::<jiff::Timestamp>()
        .map_err(|e| Error::Parse(format!("commit time {text:?}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured from git 2.50 on a checkout with a linked worktree on a
    // branch and one detached, followed by a bare repository's own listing.
    const LISTING: &str = "\
worktree /Users/t/Code/widgets
HEAD f8f0e6743e95f05fec95943dacbe0cdf586d82dd
branch refs/heads/main

worktree /Users/t/Code/widgets-detached
HEAD f8f0e6743e95f05fec95943dacbe0cdf586d82dd
detached

worktree /Users/t/Code/widgets-feature
HEAD 004b0093ac55cb81de58e4859227dd657a01ca14
branch refs/heads/feature/x
locked

worktree /Users/t/Code/widgets-gone
HEAD 004b0093ac55cb81de58e4859227dd657a01ca14
branch refs/heads/feature/gone
prunable gitdir file points to non-existent location
";

    const BARE_LISTING: &str = "\
worktree /Users/t/store/widgets.git
bare

worktree /Users/t/store/worktrees/topic
HEAD f8f0e6743e95f05fec95943dacbe0cdf586d82dd
branch refs/heads/topic

";

    #[test]
    fn the_first_stanza_is_the_main_worktree() {
        let entries = parse_worktree_list(LISTING);
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].path, PathBuf::from("/Users/t/Code/widgets"));
        assert!(entries[0].is_main);
        assert_eq!(entries[0].branch.as_deref(), Some("main"));
        assert_eq!(
            entries[0].head_sha,
            "f8f0e6743e95f05fec95943dacbe0cdf586d82dd"
        );
        assert!(entries[1..].iter().all(|e| !e.is_main));
    }

    #[test]
    fn branches_lose_their_refs_heads_prefix_and_keep_their_slashes() {
        let entries = parse_worktree_list(LISTING);
        assert_eq!(entries[2].branch.as_deref(), Some("feature/x"));
        assert_eq!(
            entries[2].head_sha,
            "004b0093ac55cb81de58e4859227dd657a01ca14"
        );
    }

    #[test]
    fn a_prunable_entry_says_so() {
        let entries = parse_worktree_list(LISTING);
        assert!(entries[3].prunable);
        assert_eq!(entries[3].branch.as_deref(), Some("feature/gone"));
        assert!(entries[..3].iter().all(|e| !e.prunable));
    }

    #[test]
    fn a_detached_head_has_no_branch() {
        let entries = parse_worktree_list(LISTING);
        assert_eq!(entries[1].branch, None);
        assert_eq!(
            entries[1].path,
            PathBuf::from("/Users/t/Code/widgets-detached")
        );
    }

    #[test]
    fn a_bare_stanza_is_not_a_checkout() {
        let entries = parse_worktree_list(BARE_LISTING);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].branch.as_deref(), Some("topic"));
        assert!(
            !entries[0].is_main,
            "a bare repository has no main worktree"
        );
    }

    #[test]
    fn an_empty_listing_is_no_entries() {
        assert!(parse_worktree_list("").is_empty());
        assert!(parse_worktree_list("\n\n").is_empty());
    }

    #[test]
    fn quoted_paths_are_unescaped() {
        let listing = "worktree \"/Users/t/caf\\303\\251 \\\"x\\\"\"\nHEAD abc\ndetached\n";
        let entries = parse_worktree_list(listing);
        assert_eq!(entries[0].path, PathBuf::from("/Users/t/café \"x\""));
        assert_eq!(unquote("/plain/path with space"), "/plain/path with space");
    }

    const GITHUB: &[&str] = &["github.com"];

    // Captured from git 2.50 on a fork: the reader's copy as origin, the
    // repository it was forked from as upstream, a push URL that differs
    // from its fetch URL, and a remote from a `--filter=blob:none` clone,
    // whose fetch line carries the filter.
    const REMOTE_V: &str = "\
origin\thttps://github.com/me/widgets.git (fetch)
origin\tgit@github.com:me/widgets.git (push)
upstream\thttps://github.com/acme/widgets.git (fetch)
upstream\thttps://github.com/acme/widgets.git (push)
mirror\thttps://gitlab.com/acme/widgets.git (fetch)
mirror\thttps://gitlab.com/acme/widgets.git (push)
partial\thttps://github.com/acme/partial.git (fetch) [blob:none]
partial\thttps://github.com/acme/partial.git (push)
";

    fn remotes(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, url)| (name.to_string(), url.to_string()))
            .collect()
    }

    #[test]
    fn parse_remotes_takes_the_fetch_lines_and_keeps_their_order() {
        assert_eq!(
            parse_remotes(REMOTE_V),
            remotes(&[
                ("origin", "https://github.com/me/widgets.git"),
                ("upstream", "https://github.com/acme/widgets.git"),
                ("mirror", "https://gitlab.com/acme/widgets.git"),
                ("partial", "https://github.com/acme/partial.git"),
            ])
        );
        assert!(parse_remotes("").is_empty());
    }

    #[test]
    fn github_remote_urls_in_every_shape_give_owner_and_repo() {
        for url in [
            "https://github.com/acme/widgets.git",
            "https://github.com/acme/widgets",
            "https://github.com/acme/widgets/",
            "https://x-access-token:abc@github.com/acme/widgets.git",
            "git@github.com:acme/widgets.git",
            "git@github.com:acme/widgets",
            "ssh://git@github.com/acme/widgets",
            "ssh://git@github.com:22/acme/widgets.git",
            "  https://github.com/acme/widgets.git\n",
        ] {
            assert_eq!(
                repo_from_remote(url, GITHUB).as_deref(),
                Some("acme/widgets"),
                "{url}"
            );
        }
    }

    #[test]
    fn dotted_repository_names_keep_their_dots() {
        assert_eq!(
            repo_from_remote("git@github.com:rust-lang/docs.rs.git", GITHUB).as_deref(),
            Some("rust-lang/docs.rs")
        );
    }

    #[test]
    fn remotes_that_are_not_a_repository_give_nothing() {
        for url in [
            "",
            "/Users/t/Code/widgets",
            "../widgets",
            "file:///Users/t/Code/widgets",
            "https://github.com/acme",
            "https://github.com/",
            "git@github.com:acme",
            "widgets",
        ] {
            assert_eq!(repo_from_remote(url, GITHUB), None, "{url:?}");
        }
    }

    #[test]
    fn a_remote_on_another_host_is_not_a_github_repository() {
        for url in [
            "https://gitlab.com/acme/widgets.git",
            "git@gitlab.com:acme/widgets.git",
            "ssh://git@gitlab.com/acme/widgets",
            "/Users/t/Code/acme/widgets",
        ] {
            assert_eq!(repo_from_remote(url, GITHUB), None, "{url}");
        }
    }

    #[test]
    fn a_configured_enterprise_host_counts_whatever_its_case() {
        let hosts = &["github.com", "github.acme.example"];
        assert_eq!(
            repo_from_remote("https://github.acme.example/acme/widgets.git", hosts).as_deref(),
            Some("acme/widgets")
        );
        assert_eq!(
            repo_from_remote("git@GitHub.Acme.Example:acme/widgets.git", hosts).as_deref(),
            Some("acme/widgets")
        );
        assert_eq!(
            repo_from_remote("https://GITHUB.COM/acme/widgets", hosts).as_deref(),
            Some("acme/widgets")
        );
        assert_eq!(
            repo_from_remote("https://github.acme.example/acme/widgets.git", GITHUB),
            None,
            "an enterprise host counts only when it is configured"
        );
    }

    #[test]
    fn a_user_and_default_port_match_the_configured_host() {
        for url in [
            "https://me@github.com/acme/widgets.git",
            "https://me:s3cret@github.com:443/acme/widgets.git",
            "ssh://git@github.com:22/acme/widgets",
            "ssh://github.com:22/acme/widgets",
            "me@github.com:acme/widgets.git",
        ] {
            assert_eq!(
                repo_from_remote(url, GITHUB).as_deref(),
                Some("acme/widgets"),
                "{url}"
            );
        }
        assert_eq!(
            repo_from_remote("https://github.com@evil.example/acme/widgets", GITHUB),
            None,
            "the user part is not the host"
        );
    }

    #[test]
    fn github_remote_prefers_upstream_then_origin_then_any_other() {
        let all = parse_remotes(REMOTE_V);
        assert_eq!(
            github_remote(&all, GITHUB),
            Some(("upstream".to_string(), "acme/widgets".to_string()))
        );

        let no_upstream = remotes(&[
            ("mirror", "https://github.com/mirror/widgets.git"),
            ("origin", "https://github.com/me/widgets.git"),
        ]);
        assert_eq!(
            github_remote(&no_upstream, GITHUB),
            Some(("origin".to_string(), "me/widgets".to_string())),
            "origin wins over another remote listed before it"
        );

        let upstream_elsewhere = remotes(&[
            ("upstream", "https://gitlab.com/acme/widgets.git"),
            ("origin", "/Users/t/Code/widgets"),
            ("fork", "https://github.com/them/widgets.git"),
            ("other", "https://github.com/other/widgets.git"),
        ]);
        assert_eq!(
            github_remote(&upstream_elsewhere, GITHUB),
            Some(("fork".to_string(), "them/widgets".to_string())),
            "a preferred name that is not on GitHub does not win"
        );
    }

    #[test]
    fn github_remote_is_nothing_when_no_remote_is_on_github() {
        let none = remotes(&[
            ("origin", "https://gitlab.com/acme/widgets.git"),
            ("backup", "/Volumes/backup/widgets.git"),
        ]);
        assert_eq!(github_remote(&none, GITHUB), None);
        assert_eq!(github_remote(&[], GITHUB), None);
    }

    #[test]
    fn numstat_sums_over_files_and_skips_binaries() {
        let out = "1\t0\ta.txt\n10\t3\tsrc/lib.rs\n-\t-\timage.png\n";
        assert_eq!(sum_numstat(out), (11, 3));
        assert_eq!(sum_numstat(""), (0, 0));
    }

    #[test]
    fn renames_are_read_from_a_branch_s_reflog_newest_first() {
        let reflog = "Branch: renamed refs/heads/t3/nice to refs/heads/nicer\n\
                      commit: c\n\
                      Branch: renamed refs/heads/t3/abc to refs/heads/t3/nice\n\
                      commit: renamed refs/heads/x to refs/heads/y\n\
                      branch: Created from HEAD\n";
        assert_eq!(parse_renames(reflog), ["t3/nice", "t3/abc"]);
        assert!(parse_renames("branch: Created from HEAD\n").is_empty());
        assert!(parse_renames("").is_empty());
    }
}
