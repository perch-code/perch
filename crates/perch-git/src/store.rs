//! Where clones and worktrees live on disk.
//!
//! One bare clone per repository, one worktree per branch. Objects
//! are shared between worktrees, so a second pull request from the same
//! repository costs a fetch rather than a clone, and one worktree can stay
//! indexed by a language server while another is prepared.

use std::path::{Path, PathBuf};

use perch_core::{RepoKey, GITHUB_COM};

/// Default transport until the repository supplies a configured clone URL.
pub fn default_clone_url(key: &RepoKey) -> Result<String, crate::Error> {
    if key.is_local() {
        return Err(crate::Error::Io(format!(
            "local repository {key} has no clone URL"
        )));
    }
    if key.host() == GITHUB_COM {
        return Ok(format!("https://{GITHUB_COM}/{}.git", key.path()));
    }
    if key.host().contains(':') {
        return Ok(format!("ssh://git@{}/{}.git", key.host(), key.path()));
    }
    Ok(format!("git@{}:{}.git", key.host(), key.path()))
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
    pub fn bare_path(&self, key: &RepoKey) -> PathBuf {
        let root = self.root.join("repos");
        let components = if let Some((owner, repo)) = legacy_parts(key) {
            vec![
                GITHUB_COM.to_owned(),
                sanitize(owner),
                format!("{}.git", sanitize(repo)),
            ]
        } else if key.is_local() {
            // The legacy layout folded punctuation to hyphens. Keep names
            // that would collide there in a separate, encoded local directory.
            vec![key.host().to_owned(), format!("{}.git", key.fs_slug())]
        } else {
            let mut parts = vec![bare_component(key.host())];
            if let Some(namespace) = key.namespace() {
                // The original local-only layout reserves github.com/local/.
                if key.host() == GITHUB_COM && namespace.eq_ignore_ascii_case("local") {
                    parts.push("%6cocal".to_owned());
                } else {
                    parts.extend(namespace.split('/').map(bare_component));
                }
            }
            parts.push(format!("{}.git", bare_component(key.leaf_name())));
            parts
        };
        let expected = components.iter().fold(root.clone(), |p, part| p.join(part));
        if expected.join("HEAD").is_file() {
            return expected;
        }
        // On case-sensitive filesystems a previous release may have used the
        // forge's display casing. Search whole paths: two historical projects
        // may have created alternate spellings of the same namespace.
        if let Some(bare) = existing_bare(&root, &components) {
            return bare;
        }
        if key.host() != GITHUB_COM && !key.is_local() {
            // Older releases mapped ports, Unicode and punctuation to hyphens.
            // This mapping is lossy, so confirm the origin before reusing it.
            let mut old = vec![sanitize(key.host())];
            old.extend(key.path().split('/').map(sanitize));
            old.last_mut()
                .expect("a repository path has a leaf")
                .push_str(".git");
            if !old
                .iter()
                .zip(&components)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
            {
                if let Some(bare) =
                    existing_bare(&root, &old).filter(|p| legacy_origin_matches(p, key))
                {
                    return bare;
                }
            }
        }
        expected
    }

    pub fn worktree_path(&self, key: &RepoKey, branch: &str) -> PathBuf {
        let worktrees = self.worktrees_dir();
        let expected = worktrees.join(format!(
            "{}__{}",
            checkout_slug(key),
            sanitize(&branch.replace('/', "-"))
        ));
        if expected.join(".git").exists() {
            return expected;
        }
        worktrees
            .read_dir()
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| Self::matches_worktree_name(key, branch, name))
                    && entry.path().join(".git").exists()
            })
            .map(|entry| entry.path())
            .min()
            .unwrap_or(expected)
    }

    pub(crate) fn matches_worktree_name(key: &RepoKey, branch: &str, name: &str) -> bool {
        let suffix = format!("__{}", sanitize(&branch.replace('/', "-")));
        name.strip_suffix(&suffix).is_some_and(|slug| {
            slug.eq_ignore_ascii_case(&checkout_slug(key)) || old_forge_slug_matches(slug, key)
        })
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
    pub fn home_path(&self, key: &RepoKey) -> PathBuf {
        let slug = checkout_slug(key);
        let homes = self.homes_dir();
        let expected = homes.join(&slug);
        if expected.join(".git").exists() {
            return expected;
        }
        // Older homes kept display casing and the full unbounded slug. These
        // checkouts can have local edits, and there is no item row for a home.
        let existing = homes
            .read_dir()
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let filename = entry.file_name();
                let name = filename.to_str()?;
                let same = name.eq_ignore_ascii_case(&slug) || old_forge_slug_matches(name, key);
                (same && entry.path().join(".git").exists()).then(|| entry.path())
            })
            .min();
        existing.unwrap_or(expected)
    }

    pub fn homes_dir(&self) -> PathBuf {
        self.root.join("homes")
    }

    pub fn has_bare_clone(&self, key: &RepoKey) -> bool {
        self.bare_path(key).join("HEAD").is_file()
    }
}

fn legacy_parts(key: &RepoKey) -> Option<(&str, &str)> {
    if key.is_local() {
        return (sanitize(key.path()) == key.path()).then(|| ("local", key.path()));
    }
    if key.host() == GITHUB_COM {
        return key
            .path()
            .split_once('/')
            .filter(|(owner, name)| !owner.eq_ignore_ascii_case("local") && !name.contains('/'));
    }
    None
}

fn checkout_slug(key: &RepoKey) -> String {
    if let Some((owner, repo)) = legacy_parts(key) {
        return format!("{}__{}", sanitize(owner), sanitize(repo));
    }
    key.fs_slug()
}

/// V1 forge slugs percent-encoded both sides of the double underscore.
fn old_forge_slug_matches(name: &str, key: &RepoKey) -> bool {
    if key.is_local() || legacy_parts(key).is_some() {
        return false;
    }
    let Some((host, path)) = name.split_once("__") else {
        return false;
    };
    let (Ok(host), Ok(path)) = (
        percent_encoding::percent_decode_str(host).decode_utf8(),
        percent_encoding::percent_decode_str(path).decode_utf8(),
    ) else {
        return false;
    };
    host.eq_ignore_ascii_case(key.host()) && path.eq_ignore_ascii_case(key.path())
}

/// Escape reserved bytes. A subgroup named project.git must never be a
/// directory inside the adjacent project's bare clone.
fn bare_component(part: &str) -> String {
    let mut result = String::new();
    for byte in part.to_ascii_lowercase().bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            result.push(byte as char);
        } else {
            use std::fmt::Write;
            write!(result, "%{byte:02x}").unwrap();
        }
    }
    if let Some(prefix) = result.strip_suffix(".git") {
        return format!("{prefix}%2egit");
    }
    result
}

/// Only used for a clone in a legacy location that could represent several
/// repositories. Read Git's local config without consulting user includes.
fn legacy_origin_matches(bare: &Path, key: &RepoKey) -> bool {
    let Ok(output) = std::process::Command::new("git")
        .args(["config", "--no-includes", "--file"])
        .arg(bare.join("config"))
        .args(["--get", "remote.origin.url"])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let Ok(origin) = std::str::from_utf8(&output.stdout) else {
        return false;
    };
    let origin = origin.trim_end();
    // Include the scp spelling emitted by previous releases for ported hosts.
    [
        format!("git@{}:{}.git", key.host(), key.path()),
        format!("ssh://git@{}/{}.git", key.host(), key.path()),
        format!("https://{}/{}.git", key.host(), key.path()),
    ]
    .iter()
    .any(|candidate| candidate.eq_ignore_ascii_case(origin))
}

/// Prefer the exact spelling and then a deterministic case-insensitive match.
fn existing_bare(parent: &Path, components: &[String]) -> Option<PathBuf> {
    let Some((component, rest)) = components.split_first() else {
        return parent.join("HEAD").is_file().then(|| parent.to_path_buf());
    };
    let exact = parent.join(component);
    if exact.is_dir() {
        if let Some(found) = existing_bare(&exact, rest) {
            return Some(found);
        }
    }
    let mut alternatives: Vec<_> = parent
        .read_dir()
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            (name != component && name.eq_ignore_ascii_case(component)).then(|| entry.path())
        })
        .collect();
    alternatives.sort();
    alternatives
        .into_iter()
        .find_map(|path| existing_bare(&path, rest))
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
    fn paths_are_nested_under_the_store_root() {
        let store = Store::new("/tmp/perch");
        let id = RepoKey::github("slatedb/slatedb").unwrap();
        assert_eq!(
            store.bare_path(&id),
            PathBuf::from("/tmp/perch/repos/github.com/slatedb/slatedb.git")
        );
    }

    #[test]
    fn nested_dotless_forges_reuse_existing_clones_before_creating_lowercase_paths() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let key = RepoKey::new("gitlab", "Group.Team/Sub/App").unwrap();
        assert_eq!(
            store.bare_path(&key),
            dir.path().join("repos/gitlab/group.team/sub/app.git")
        );
        let mixed = dir.path().join("repos/GitLab/Group.TEAM/Sub/APP.git");
        std::fs::create_dir_all(&mixed).unwrap();
        std::fs::write(mixed.join("HEAD"), "ref: refs/heads/main").unwrap();
        assert_eq!(store.bare_path(&key), mixed);
        assert!(store.has_bare_clone(&key));
        assert_eq!(
            store.worktree_path(&key, "feature/a"),
            store
                .worktrees_dir()
                .join(format!("{}__feature-a", key.fs_slug()))
        );
    }

    #[test]
    fn a_sanitized_legacy_clone_is_reused_only_for_its_recorded_origin() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let old = dir.path().join("repos/forge.example-8443/Group/Lib-A.git");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("HEAD"), "ref: refs/heads/main").unwrap();
        std::fs::write(
            old.join("config"),
            "[remote \"origin\"]\nurl = git@forge.example:8443:Group/Lib+A.git\n",
        )
        .unwrap();
        let key = RepoKey::new("forge.example:8443", "group/lib+a").unwrap();
        let other = RepoKey::new("forge.example:8443", "group/lib-a").unwrap();
        assert_eq!(store.bare_path(&key), old);
        assert_ne!(store.bare_path(&other), old);
    }

    #[test]
    fn public_and_local_layouts_survive_without_legacy_probe_directories() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        for key in [
            RepoKey::github("Acme/App").unwrap(),
            RepoKey::new("github.com", "Acme/App").unwrap(),
        ] {
            assert_eq!(
                store.worktree_path(&key, "main"),
                dir.path().join("worktrees/Acme__App__main")
            );
            assert_eq!(store.home_path(&key), dir.path().join("homes/Acme__App"));
        }
        let local = RepoKey::local("Notes").unwrap();
        assert_eq!(
            store.worktree_path(&local, "main"),
            dir.path().join("worktrees/local__Notes__main")
        );
        let mixed = dir.path().join("repos/github.com/Acme/App.git");
        std::fs::create_dir_all(&mixed).unwrap();
        std::fs::write(mixed.join("HEAD"), "ref: refs/heads/main").unwrap();
        assert_eq!(
            store.bare_path(&RepoKey::github("acme/app").unwrap()),
            mixed
        );
    }

    #[test]
    fn local_names_with_punctuation_keep_distinct_clones_homes_and_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let names = [
            "My-Repo",
            "My Repo",
            "My#Repo",
            "My%Repo",
            "My%20Repo",
            "My✓Repo",
            ".My-Repo",
            "My Repo.git",
            "My-Repo.git",
        ];
        let mut used = std::collections::HashSet::new();
        for name in names {
            let key = RepoKey::local(name).unwrap();
            let folded = RepoKey::local(&name.to_ascii_lowercase()).unwrap();
            for (path, marker) in [
                (store.bare_path(&key), "HEAD"),
                (store.home_path(&key), ".git"),
                (store.worktree_path(&key, "main"), ".git"),
            ] {
                assert!(
                    used.insert(path.clone()),
                    "{name} reused {}",
                    path.display()
                );
                std::fs::create_dir_all(&path).unwrap();
                std::fs::write(path.join(marker), "test").unwrap();
            }
            assert_eq!(store.bare_path(&folded), store.bare_path(&key));
            assert_eq!(store.home_path(&folded), store.home_path(&key));
            assert_eq!(
                store.worktree_path(&folded, "main"),
                store.worktree_path(&key, "main")
            );
        }
    }

    #[test]
    fn a_github_organization_named_local_never_opens_the_local_only_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let local = RepoKey::local("Notes").unwrap();
        let hosted = RepoKey::github("LOCAL/Notes").unwrap();
        let local_bare = dir.path().join("repos/github.com/local/Notes.git");
        std::fs::create_dir_all(&local_bare).unwrap();
        std::fs::write(local_bare.join("HEAD"), "ref: refs/heads/main").unwrap();
        // Even an origin pointing at a public mirror does not transfer a local
        // checkout's identity to the public organization.
        std::fs::write(
            local_bare.join("config"),
            "[remote \"origin\"]\nurl = https://github.com/local/Notes.git\n",
        )
        .unwrap();
        for path in [store.worktree_path(&local, "main"), store.home_path(&local)] {
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join(".git"), "gitdir: /local").unwrap();
        }
        let hosted_bare = store.bare_path(&hosted);
        assert_ne!(hosted_bare, local_bare);
        assert_eq!(store.bare_path(&local), local_bare);
        assert_ne!(
            store.worktree_path(&local, "main"),
            store.worktree_path(&hosted, "main")
        );
        assert_ne!(store.home_path(&local), store.home_path(&hosted));
        assert!(!store.has_bare_clone(&hosted));
    }

    #[test]
    fn mixed_case_and_unbounded_homes_are_reused() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let project = "Mixed".repeat(25);
        let key = RepoKey::new("gitlab", &format!("Org/{project}")).unwrap();
        let previous = store.homes_dir().join(format!("gitlab__Org%2F{project}"));
        std::fs::create_dir_all(&previous).unwrap();
        std::fs::write(previous.join(".git"), "gitdir: /test").unwrap();
        assert_eq!(store.home_path(&key), previous);
        let public = store.homes_dir().join("Acme__App");
        std::fs::create_dir_all(&public).unwrap();
        std::fs::write(public.join(".git"), "gitdir: /test").unwrap();
        assert_eq!(
            store.home_path(&RepoKey::github("acme/app").unwrap()),
            public
        );
    }

    #[test]
    fn a_git_suffixed_subgroup_cannot_nest_inside_another_clone() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let leaf = store.bare_path(&RepoKey::new("gitlab", "org/full").unwrap());
        let child = store.bare_path(&RepoKey::new("gitlab", "org/full.GIT/service").unwrap());
        let literal = store.bare_path(&RepoKey::new("gitlab", "org/full%2egit/service").unwrap());
        assert!(!child.starts_with(leaf));
        assert_ne!(child, literal);
    }

    #[test]
    fn worktrees_are_keyed_by_branch() {
        let store = Store::new("/tmp/perch");
        let id = RepoKey::github("slatedb/slatedb").unwrap();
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
        let id = RepoKey::github("slatedb/slatedb").unwrap();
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
    fn separators_in_a_branch_cannot_escape_the_worktree_directory() {
        let store = Store::new("/tmp/perch");
        let id = RepoKey::github("a/b").unwrap();
        let path = store.worktree_path(&id, "../../../etc");
        assert!(path.starts_with("/tmp/perch/worktrees"));
        assert!(!path.to_string_lossy().contains(".."));
    }

    #[test]
    fn dotted_repository_names_survive_sanitising() {
        let store = Store::new("/tmp/perch");
        let id = RepoKey::github("rust-lang/docs.rs").unwrap();
        assert!(store
            .bare_path(&id)
            .to_string_lossy()
            .ends_with("docs.rs.git"));
    }

    #[test]
    fn clone_urls_carry_no_credentials() {
        let id = RepoKey::github("slatedb/slatedb").unwrap();
        let url = default_clone_url(&id).unwrap();
        assert_eq!(url, "https://github.com/slatedb/slatedb.git");
        assert!(!url.contains('@'), "a token must never ride in the URL");
    }
}
