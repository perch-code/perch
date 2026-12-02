//! Where clones and worktrees live on disk.
//!
//! One bare clone per repository, one worktree per branch. Objects
//! are shared between worktrees, so a second pull request from the same
//! repository costs a fetch rather than a clone, and one worktree can stay
//! indexed by a language server while another is prepared.

use std::path::{Path, PathBuf};

use perch_core::{RepoKey, GITHUB_COM};

/// A repository coordinate, supporting both legacy two-segment GitHub
/// `owner/repo` names and canonical `<host>/<group>/[sub/.../]<repo>` names
/// for self-hosted GitLab and Bitbucket.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoId {
    host: Option<String>,
    pub owner: String,
    pub repo: String,
}

impl RepoId {
    pub fn new(owner: impl Into<String>, repo: impl Into<String>) -> Self {
        Self {
            host: None,
            owner: owner.into(),
            repo: repo.into(),
        }
    }

    /// Parse `owner/repo` (GitHub) or `<host>/<group>/[sub/.../]<repo>`
    /// (GitLab, Bitbucket, GHE).
    pub fn parse(full_name: &str) -> Option<Self> {
        if let Some((first, rest)) = full_name.split_once('/') {
            if first.contains('.') && rest.contains('/') {
                let key = RepoKey::parse_canonical(full_name).ok()?;
                let ns = key.namespace()?.to_string();
                let leaf = key.leaf_name().to_string();
                let host = if key.host() == GITHUB_COM {
                    None
                } else {
                    Some(key.host().to_string())
                };
                return Some(Self {
                    host,
                    owner: ns,
                    repo: leaf,
                });
            }
        }
        let (owner, repo) = full_name.split_once('/')?;
        if owner.is_empty() || repo.is_empty() || repo.contains('/') {
            return None;
        }
        Some(Self::new(owner, repo))
    }

    pub fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    pub fn repo_key(&self) -> Option<RepoKey> {
        let host = self.host.as_deref().unwrap_or(GITHUB_COM);
        RepoKey::new(host, &format!("{}/{}", self.owner, self.repo)).ok()
    }

    pub fn full_name(&self) -> String {
        match &self.host {
            Some(host) => format!("{host}/{}/{}", self.owner, self.repo),
            None => format!("{}/{}", self.owner, self.repo),
        }
    }

    pub fn clone_url(&self) -> String {
        match &self.host {
            Some(host) => format!("git@{host}:{}/{}.git", self.owner, self.repo),
            None => format!("https://github.com/{}/{}.git", self.owner, self.repo),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
    worktrees_dir: Option<PathBuf>,
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            worktrees_dir: None,
        }
    }

    pub fn with_worktrees_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.worktrees_dir = dir;
        self
    }

    /// An explicit worktree directory may also be used by other tools.
    pub fn has_custom_worktrees_dir(&self) -> bool {
        self.worktrees_dir.is_some()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Bare clone directory for a repository.
    pub fn bare_path(&self, id: &RepoId) -> PathBuf {
        if id.host().is_some() {
            if let Some(key) = id.repo_key() {
                return self.bare_path_for_key(&key);
            }
        }
        self.root
            .join("repos")
            .join("github.com")
            .join(sanitize(&id.owner))
            .join(format!("{}.git", sanitize(&id.repo)))
    }

    /// Worktree directory for one branch of a repository.
    ///
    /// Keyed by branch, not by commit. A worktree is a place work happens,
    /// and a branch is what work sits on: when the pull request's head moves,
    /// the same directory follows it, rather than a new directory appearing
    /// beside a stale one. The `/` in a branch name becomes `-` so the whole
    /// key is one path segment.
    pub fn worktree_path(&self, id: &RepoId, branch: &str) -> PathBuf {
        if id.host().is_some() {
            if let Some(key) = id.repo_key() {
                return self.worktree_path_for_key(&key, branch);
            }
        }
        self.worktrees_dir().join(format!(
            "{}__{}__{}",
            sanitize(&id.owner),
            sanitize(&id.repo),
            sanitize(&branch.replace('/', "-"))
        ))
    }

    pub fn worktrees_dir(&self) -> PathBuf {
        self.worktrees_dir
            .clone()
            .unwrap_or_else(|| self.root.join("worktrees"))
    }

    /// The home checkout of a repository: a worktree kept on the default
    /// branch, where the agent runs for an issue and where new branches are
    /// cut from. One per repository, apart from the pull request worktrees
    /// so that neither the fortnight rule nor the archive code can see it.
    pub fn home_path(&self, id: &RepoId) -> PathBuf {
        if id.host().is_some() {
            if let Some(key) = id.repo_key() {
                return self.home_path_for_key(&key);
            }
        }
        self.root
            .join("homes")
            .join(format!("{}__{}", sanitize(&id.owner), sanitize(&id.repo)))
    }

    pub fn homes_dir(&self) -> PathBuf {
        self.root.join("homes")
    }

    pub fn has_bare_clone(&self, id: &RepoId) -> bool {
        self.bare_path(id).join("HEAD").is_file()
    }

    /// Bare clone directory for a canonical `RepoKey`, nesting arbitrary
    /// subgroup segments under `<root>/repos/<host>/...`.
    pub fn bare_path_for_key(&self, key: &RepoKey) -> PathBuf {
        let mut path = self.root.join("repos").join(sanitize(key.host()));
        let segments: Vec<&str> = key.path().split('/').collect();
        for seg in &segments[..segments.len().saturating_sub(1)] {
            path = path.join(sanitize(seg));
        }
        let leaf = segments.last().copied().unwrap_or(key.path());
        path.join(format!("{}.git", sanitize(leaf)))
    }

    /// Worktree directory for one branch of a canonical `RepoKey`.
    ///
    /// For `github.com` repositories, reuses an existing legacy
    /// `<owner>__<repo>__<branch>` directory if one is already on disk.
    pub fn worktree_path_for_key(&self, key: &RepoKey, branch: &str) -> PathBuf {
        if key.host() == GITHUB_COM {
            if let Some(id) = RepoId::parse(key.path()) {
                let legacy = self.worktree_path(&id, branch);
                if legacy.exists() {
                    return legacy;
                }
            }
        }
        self.worktrees_dir().join(format!(
            "{}__{}",
            key.fs_slug(),
            sanitize(&branch.replace('/', "-"))
        ))
    }

    /// Home checkout directory for a canonical `RepoKey`, reusing an existing
    /// legacy `<owner>__<repo>` directory on `github.com` when present.
    pub fn home_path_for_key(&self, key: &RepoKey) -> PathBuf {
        if key.host() == GITHUB_COM {
            if let Some(id) = RepoId::parse(key.path()) {
                let legacy = self.home_path(&id);
                if legacy.exists() {
                    return legacy;
                }
            }
        }
        self.root.join("homes").join(key.fs_slug())
    }

    pub fn has_bare_clone_for_key(&self, key: &RepoKey) -> bool {
        self.bare_path_for_key(key).join("HEAD").is_file()
    }
}

/// Keep a path segment to characters that are safe on every filesystem.
///
/// GitHub names are already restricted, but a hostile or malformed value must
/// never be able to escape the store with `..` or a separator.
fn sanitize(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    let mut previous_dot = false;

    for c in segment.chars() {
        let mapped = if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
            c
        } else {
            '-'
        };
        // A single dot is kept, because repository names contain them
        // (`docs.rs`). A run of two is the traversal sequence, so the run
        // collapses to a separator instead.
        if mapped == '.' && previous_dot {
            out.pop();
            out.push('-');
            previous_dot = false;
            continue;
        }
        previous_dot = mapped == '.';
        out.push(mapped);
    }

    let trimmed = out.trim_matches('.');
    if trimmed.is_empty() {
        "-".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_names_round_trip() {
        let id = RepoId::parse("slatedb/slatedb").unwrap();
        assert_eq!(id.owner, "slatedb");
        assert_eq!(id.repo, "slatedb");
        assert_eq!(id.full_name(), "slatedb/slatedb");
    }

    #[test]
    fn malformed_full_names_are_rejected() {
        assert!(RepoId::parse("noslash").is_none());
        assert!(RepoId::parse("/repo").is_none());
        assert!(RepoId::parse("owner/").is_none());
        assert!(RepoId::parse("a/b/c").is_none());
    }

    #[test]
    fn paths_are_nested_under_the_store_root() {
        let store = Store::new("/tmp/perch");
        let id = RepoId::new("slatedb", "slatedb");
        assert_eq!(
            store.bare_path(&id),
            PathBuf::from("/tmp/perch/repos/github.com/slatedb/slatedb.git")
        );
    }

    #[test]
    fn worktrees_are_keyed_by_branch() {
        let store = Store::new("/tmp/perch");
        let id = RepoId::new("slatedb", "slatedb");
        let path = store.worktree_path(&id, "perch/pr-2091");
        assert_eq!(
            path,
            PathBuf::from("/tmp/perch/worktrees/slatedb__slatedb__perch-pr-2091"),
            "the branch's slash becomes a dash so the key is one segment"
        );
        // The same branch always lands in the same directory, whatever the
        // head is, which is what lets a moved pull request keep its checkout.
        assert_eq!(path, store.worktree_path(&id, "perch/pr-2091"));
        assert_ne!(path, store.worktree_path(&id, "perch/pr-2092"));
    }

    #[test]
    fn homes_live_apart_from_the_worktrees() {
        let store = Store::new("/tmp/perch");
        let id = RepoId::new("slatedb", "slatedb");
        assert_eq!(
            store.home_path(&id),
            PathBuf::from("/tmp/perch/homes/slatedb__slatedb")
        );
        assert!(
            !store.home_path(&id).starts_with(store.worktrees_dir()),
            "a home under the worktrees directory would be archived like one"
        );
    }

    #[test]
    fn traversal_cannot_escape_the_store() {
        let store = Store::new("/tmp/perch");
        let id = RepoId::new("../../etc", "passwd");
        let path = store.bare_path(&id);
        assert!(!path.to_string_lossy().contains(".."));
        assert!(path.starts_with("/tmp/perch"));
    }

    #[test]
    fn separators_in_a_branch_cannot_escape_the_worktree_directory() {
        let store = Store::new("/tmp/perch");
        let id = RepoId::new("a", "b");
        let path = store.worktree_path(&id, "../../../etc");
        assert!(path.starts_with("/tmp/perch/worktrees"));
        assert!(!path.to_string_lossy().contains(".."));
    }

    #[test]
    fn dotted_repository_names_survive_sanitising() {
        let store = Store::new("/tmp/perch");
        let id = RepoId::new("rust-lang", "docs.rs");
        assert!(store
            .bare_path(&id)
            .to_string_lossy()
            .ends_with("docs.rs.git"));
    }

    #[test]
    fn clone_urls_carry_no_credentials() {
        let id = RepoId::new("slatedb", "slatedb");
        let url = id.clone_url();
        assert_eq!(url, "https://github.com/slatedb/slatedb.git");
        assert!(!url.contains('@'), "a token must never ride in the URL");
    }
}
