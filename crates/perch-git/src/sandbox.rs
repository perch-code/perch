//! Filtering Linux bubblewrap (`bwrap`) sandbox mount-point placeholders.
//!
//! On Linux, Claude Code's and Codex's sandboxes block creation of
//! non-existent `denyWrite` / read-only paths inside a writable worktree
//! by bind-mounting `/dev/null` onto them (`bwrap --ro-bind /dev/null
//! <path>`). Because the target does not exist on disk, `bwrap` creates a
//! 0-byte, read-only (`0444`, masked by umask) regular file on the host
//! filesystem as the mount point, then the agent removes it when the
//! command exits.
//!
//! While a sandboxed command is running — or permanently if the agent is
//! killed before cleanup — git sees those placeholder files as untracked
//! additions in the worktree. Every worktree query and commit helper
//! passes untracked entries through this module so placeholders never
//! flash in the file rail, flip a clean tree dirty, or get swept into a
//! snapshot or commit.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::Path;

use crate::cmd::Git;
use crate::Error;

const QUERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Git's empty-blob object IDs (SHA-1 and SHA-256).
pub(crate) const EMPTY_BLOB_SHA1: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
pub(crate) const EMPTY_BLOB_SHA256: &str =
    "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813";

/// Whether this host uses Linux's bubblewrap sandbox, which materializes
/// 0-byte read-only mount points on the host filesystem.
pub(crate) const BWRAP_HOST: bool = cfg!(target_os = "linux");

/// File and directory names that Perch, Claude Code, or Codex protect in
/// a Linux `bwrap` sandbox and that `bwrap` may materialize as 0-byte
/// read-only regular files when absent from the worktree.
const PLACEHOLDER_NAMES: &[&str] = &[
    // Perch's `WORK_PROTECTED` (kept in sync by a test in `perch-engine`).
    ".git",
    ".claude",
    ".codex",
    ".mcp.json",
    ".agents",
    ".agent",
    "_agents",
    "_agent",
    ".gemini",
    ".opencode",
    "opencode.json",
    "opencode.jsonc",
    // Claude Code's built-in sandbox `DANGEROUS_FILES` and
    // `DANGEROUS_DIRECTORIES`.
    ".gitconfig",
    ".gitmodules",
    ".bashrc",
    ".bash_profile",
    ".zshrc",
    ".zprofile",
    ".profile",
    ".ripgreprc",
    ".vscode",
    ".idea",
    // Codex's built-in protected paths.
    ".aws",
];

/// Whether `rel_path` (with `/` separators) has a name that a Linux
/// `bwrap` sandbox can materialize as a mount-point placeholder: any of
/// [`PLACEHOLDER_NAMES`] at any depth, or a direct child of `.claude/`
/// (such as `.claude/commands` or `.claude/agents`).
pub fn is_placeholder_name(rel_path: &str) -> bool {
    let trimmed = rel_path.trim_end_matches('/');
    if trimmed.is_empty() {
        return false;
    }
    let mut parts = trimmed.rsplit('/');
    let Some(name) = parts.next() else {
        return false;
    };
    PLACEHOLDER_NAMES.contains(&name) || parts.next() == Some(".claude")
}

/// Whether `rel_path` (with a trailing `/`, as `git status` reports an
/// untracked directory) is a directory whose direct children may be
/// `bwrap` placeholders.
fn is_placeholder_container_dir(rel_path: &str) -> bool {
    let Some(dir) = rel_path.strip_suffix('/') else {
        return false;
    };
    dir == ".claude" || dir.ends_with("/.claude")
}

/// Whether `meta` (from `symlink_metadata`, not following symlinks) has
/// the exact shape of a `bwrap` `/dev/null` mount point: a 0-byte regular
/// file with no write bits set (`0444`, masked by umask) and a single
/// hard link.
#[cfg(unix)]
pub(crate) fn is_placeholder_metadata(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.file_type().is_file() && meta.len() == 0 && (meta.mode() & 0o222) == 0 && meta.nlink() == 1
}

#[cfg(not(unix))]
pub(crate) fn is_placeholder_metadata(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Whether `rel_path` under `worktree` is a Linux `bwrap` mount-point
/// placeholder. Always `false` on non-Linux hosts.
pub fn is_sandbox_placeholder(worktree: &Path, rel_path: &str) -> bool {
    is_sandbox_placeholder_when(worktree, rel_path, BWRAP_HOST)
}

fn is_sandbox_placeholder_when(worktree: &Path, rel_path: &str, enabled: bool) -> bool {
    if !enabled || !is_placeholder_name(rel_path) {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(worktree.join(rel_path)) else {
        return false;
    };
    is_placeholder_metadata(&meta)
}

/// Whether an untracked file path returned by git should be ignored:
/// either it already vanished on disk (e.g., `bwrap` cleaned it up right
/// after git listed it), or on Linux it is a `bwrap` mount-point
/// placeholder.
pub(crate) fn skip_untracked_file(worktree: &Path, rel_path: &str) -> bool {
    skip_untracked_file_when(worktree, rel_path, BWRAP_HOST)
}

fn skip_untracked_file_when(worktree: &Path, rel_path: &str, filter_placeholders: bool) -> bool {
    match std::fs::symlink_metadata(worktree.join(rel_path)) {
        Ok(meta) => {
            filter_placeholders && is_placeholder_name(rel_path) && is_placeholder_metadata(&meta)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

/// Whether a git blob SHA is the empty blob.
pub(crate) fn is_empty_blob(sha: &str) -> bool {
    sha == EMPTY_BLOB_SHA1 || sha == EMPTY_BLOB_SHA256
}

/// Git pathspec excluding `rel_path` literally from the repository root.
pub fn exclude_pathspec(rel_path: &str) -> String {
    format!(":(top,exclude,literal){rel_path}")
}

/// One parsed entry from `git status --porcelain -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusEntry {
    /// Index against `HEAD`, or `?` for untracked.
    pub x: char,
    /// Working tree against the index, or `?` for untracked.
    pub y: char,
    /// Path relative to the worktree root (the new path for renames and
    /// copies).
    pub path: String,
    /// Original path for renames (`R`) and copies (`C`).
    pub orig_path: Option<String>,
}

impl StatusEntry {
    /// Format as `git status --short` prints it.
    pub fn short_line(&self) -> String {
        match &self.orig_path {
            Some(orig) => format!("{}{} {} -> {}", self.x, self.y, orig, self.path),
            None => format!("{}{} {}", self.x, self.y, self.path),
        }
    }

    pub fn is_untracked(&self) -> bool {
        self.x == '?' && self.y == '?'
    }
}

/// Parse `git status --porcelain -z` output, skipping ignored (`!!`)
/// entries.
pub fn parse_status_z(porcelain: &str) -> Vec<StatusEntry> {
    let mut entries = Vec::new();
    let mut fields = porcelain.split('\0');
    while let Some(record) = fields.next() {
        if record.is_empty() {
            continue;
        }
        let mut chars = record.chars();
        let (Some(x), Some(y), Some(' ')) = (chars.next(), chars.next(), chars.next()) else {
            continue;
        };
        let path = chars.as_str().to_string();
        let orig_path = if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            fields.next().map(str::to_string)
        } else {
            None
        };
        if x == '!' {
            continue;
        }
        entries.push(StatusEntry {
            x,
            y,
            path,
            orig_path,
        });
    }
    entries
}

/// Uncommitted entries in `worktree`, omitting Linux `bwrap` sandbox
/// mount-point placeholders and untracked files that vanished before they
/// could be inspected.
pub async fn status_entries(git: &Git, worktree: &Path) -> Result<Vec<StatusEntry>, Error> {
    status_entries_when(git, worktree, BWRAP_HOST).await
}

async fn status_entries_when(
    git: &Git,
    worktree: &Path,
    filter_placeholders: bool,
) -> Result<Vec<StatusEntry>, Error> {
    let out = git
        .run(
            Some(worktree),
            ["status", "--porcelain", "-z", "--untracked-files=normal"],
            QUERY_TIMEOUT,
        )
        .await?;
    let raw = parse_status_z(&out);
    let mut kept = Vec::with_capacity(raw.len());
    for entry in raw {
        if entry.is_untracked() {
            if entry.path.ends_with('/') {
                if filter_placeholders && is_placeholder_container_dir(&entry.path) {
                    let listed = git
                        .run(
                            Some(worktree),
                            [
                                "ls-files",
                                "--others",
                                "--exclude-standard",
                                "-z",
                                "--",
                                entry.path.as_str(),
                            ],
                            QUERY_TIMEOUT,
                        )
                        .await?;
                    if listed
                        .split('\0')
                        .filter(|p| !p.is_empty())
                        .all(|p| skip_untracked_file_when(worktree, p, filter_placeholders))
                    {
                        continue;
                    }
                }
            } else if skip_untracked_file_when(worktree, &entry.path, filter_placeholders) {
                continue;
            }
        }
        kept.push(entry);
    }
    Ok(kept)
}

/// Untracked Linux `bwrap` sandbox placeholder paths currently present in
/// `worktree`. Always empty on non-Linux hosts without running git.
pub async fn untracked_sandbox_placeholders(
    git: &Git,
    worktree: &Path,
) -> Result<Vec<String>, Error> {
    untracked_sandbox_placeholders_env_when(git, worktree, &[], BWRAP_HOST).await
}

pub(crate) async fn untracked_sandbox_placeholders_env(
    git: &Git,
    worktree: &Path,
    env: &[(&str, &OsStr)],
) -> Result<Vec<String>, Error> {
    untracked_sandbox_placeholders_env_when(git, worktree, env, BWRAP_HOST).await
}

async fn untracked_sandbox_placeholders_env_when(
    git: &Git,
    worktree: &Path,
    env: &[(&str, &OsStr)],
    enabled: bool,
) -> Result<Vec<String>, Error> {
    if !enabled {
        return Ok(Vec::new());
    }
    let out = git
        .run_env(
            Some(worktree),
            ["ls-files", "--others", "--exclude-standard", "-z"],
            env,
            QUERY_TIMEOUT,
        )
        .await?;
    Ok(out
        .split('\0')
        .filter(|p| !p.is_empty() && is_sandbox_placeholder_when(worktree, p, enabled))
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn make_placeholder(root: &Path, rel: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    }

    #[test]
    fn placeholder_names_match_protected_and_claude_defaults() {
        for name in [
            ".agent",
            ".agents",
            ".bash_profile",
            ".bashrc",
            ".codex",
            ".gemini",
            ".gitconfig",
            ".gitmodules",
            ".mcp.json",
            ".opencode",
            ".profile",
            ".ripgreprc",
            ".zprofile",
            ".zshrc",
            "_agent",
            "_agents",
            "opencode.json",
            "opencode.jsonc",
            ".claude",
            ".vscode",
            ".idea",
            ".aws",
            ".claude/commands",
            ".claude/agents",
            ".claude/settings.local.json",
            "sub/.bashrc",
            "sub/.claude/commands",
        ] {
            assert!(is_placeholder_name(name), "{name} should match");
        }
        for other in [
            "README.md",
            "src/lib.rs",
            ".gitignore",
            ".claude/skills/foo.md",
            "Cargo.toml",
            "",
            "/",
        ] {
            assert!(!is_placeholder_name(other), "{other} should not match");
        }
    }

    #[cfg(unix)]
    #[test]
    fn placeholder_check_requires_zero_byte_readonly_single_link_regular_file() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let dir = tempfile::tempdir().unwrap();

        // Real bwrap placeholder: 0-byte, 0444, regular file, known name.
        make_placeholder(dir.path(), ".bashrc");
        make_placeholder(dir.path(), ".claude/commands");
        assert!(is_sandbox_placeholder_when(dir.path(), ".bashrc", true));
        assert!(is_sandbox_placeholder_when(
            dir.path(),
            ".claude/commands",
            true
        ));
        assert!(
            !is_sandbox_placeholder_when(dir.path(), ".bashrc", false),
            "disabled on non-Linux hosts"
        );

        // Writable empty file of the same name is kept.
        std::fs::write(dir.path().join(".zshrc"), "").unwrap();
        assert!(!is_sandbox_placeholder_when(dir.path(), ".zshrc", true));

        // Non-empty read-only file of the same name is kept.
        let non_empty = dir.path().join(".profile");
        std::fs::write(&non_empty, "export FOO=1\n").unwrap();
        std::fs::set_permissions(&non_empty, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert!(!is_sandbox_placeholder_when(dir.path(), ".profile", true));

        // Unknown 0-byte read-only file is kept.
        make_placeholder(dir.path(), "notes.txt");
        assert!(!is_sandbox_placeholder_when(dir.path(), "notes.txt", true));

        // Symlink to a placeholder is kept.
        symlink(".bashrc", dir.path().join(".ripgreprc")).unwrap();
        assert!(!is_sandbox_placeholder_when(dir.path(), ".ripgreprc", true));

        // Hard-linked 0-byte read-only file (nlink == 2) is kept.
        make_placeholder(dir.path(), ".gitconfig");
        std::fs::hard_link(dir.path().join(".gitconfig"), dir.path().join("other")).unwrap();
        assert!(!is_sandbox_placeholder_when(dir.path(), ".gitconfig", true));

        // Missing file is not a placeholder.
        assert!(!is_sandbox_placeholder_when(
            dir.path(),
            ".gitmodules",
            true
        ));
    }

    #[test]
    fn parse_status_z_handles_renames_spaces_untracked_and_ignored() {
        let raw = " M a.txt\0R  new name.txt\0old name.txt\0?? space file.txt\0!! target/\0";
        let got = parse_status_z(raw);
        assert_eq!(
            got,
            vec![
                StatusEntry {
                    x: ' ',
                    y: 'M',
                    path: "a.txt".into(),
                    orig_path: None,
                },
                StatusEntry {
                    x: 'R',
                    y: ' ',
                    path: "new name.txt".into(),
                    orig_path: Some("old name.txt".into()),
                },
                StatusEntry {
                    x: '?',
                    y: '?',
                    path: "space file.txt".into(),
                    orig_path: None,
                },
            ]
        );
        assert_eq!(got[0].short_line(), " M a.txt");
        assert_eq!(got[1].short_line(), "R  old name.txt -> new name.txt");
        assert_eq!(got[2].short_line(), "?? space file.txt");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn status_entries_filters_placeholders_including_claude_dir() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@t"]);
        run(&["config", "user.name", "t"]);
        std::fs::write(dir.path().join("a.txt"), "hi\n").unwrap();
        run(&["add", "a.txt"]);
        run(&["commit", "-q", "-m", "init"]);

        make_placeholder(dir.path(), ".bashrc");
        make_placeholder(dir.path(), ".codex");
        make_placeholder(dir.path(), "opencode.jsonc");
        make_placeholder(dir.path(), ".claude/commands");

        let git = Git::new(None);
        let filtered = status_entries_when(&git, dir.path(), true).await.unwrap();
        assert!(
            filtered.is_empty(),
            "placeholders alone must not dirty status: {filtered:?}"
        );

        let unfiltered = status_entries_when(&git, dir.path(), false).await.unwrap();
        assert_eq!(
            unfiltered.len(),
            4,
            "all four visible when filtering is off"
        );

        // Adding a real file under .claude/ makes `.claude/` visible again.
        std::fs::write(dir.path().join(".claude/settings.json"), "{}\n").unwrap();
        let with_real = status_entries_when(&git, dir.path(), true).await.unwrap();
        assert_eq!(with_real.len(), 1);
        assert_eq!(with_real[0].path, ".claude/");

        // Cleaning up read-only files so tempdir drops cleanly.
        for rel in [".bashrc", ".codex", "opencode.jsonc", ".claude/commands"] {
            let _ = std::fs::remove_file(dir.path().join(rel));
        }
    }
}
