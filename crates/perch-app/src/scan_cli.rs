//! `perch --scan [root...]`
//!
//! Prints what the root scan finds: for each `[[repo]]` root in config,
//! or for the directories given instead, the repository its forge remote
//! names and which remote that was, its base branch, and every worktree
//! with its path, branch, head and the lines it has added and removed
//! against the base. Reads only; nothing is written to the cache or to
//! disk. How the scan is checked without a window.

use std::path::Path;

use perch_git::cmd::Git;
use perch_git::{branch_churn, scan_root, WorktreeEntry};

pub fn run(args: &[String]) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(scan(args));
}

async fn scan(args: &[String]) {
    let git = Git::new(None);

    let drivers = perch_forges::default_drivers();
    let (config, warnings) = if args.is_empty() {
        let loaded = crate::repos::load_resolved_loaded_async(&drivers).await;
        (loaded.config, loaded.warnings)
    } else {
        (perch_core::Config::load_with(drivers.as_ref()), Vec::new())
    };
    let (registry, _) = perch_engine::forges::build_registry(&config, &drivers);
    if !args.is_empty() {
        for root in args {
            print_root(&git, Path::new(root), None, &registry).await;
        }
        return;
    }

    for warning in &warnings {
        eprintln!("warning: {warning}");
    }
    if config.repo.is_empty() {
        eprintln!("no [[repo]] entries in config.toml");
        return;
    }

    for repo in &config.repo {
        let root = repo.root_path();
        println!(
            "repo {} ({})",
            repo.display_name(),
            repo.identity().map_or_else(
                || "unresolved".to_string(),
                |id| id.display_name().to_owned()
            )
        );
        match root {
            Some(root) => print_root(&git, &root, repo.base.as_deref(), &registry).await,
            None => println!("  no root"),
        }
    }
}

/// One root, its worktrees indented under it. A root that cannot be
/// scanned prints why and the next one is tried, as the app's scan will.
async fn print_root(
    git: &Git,
    root: &Path,
    base: Option<&str>,
    registry: &perch_forge::ForgeRegistry,
) {
    println!("  root {}", root.display());
    let scan = match scan_root(git, root, base, |url| {
        perch_engine::repos::remote_key(registry, url)
    })
    .await
    {
        Ok(scan) => scan,
        Err(e) => {
            println!("    error: {e}");
            return;
        }
    };

    match (&scan.repo, &scan.remote) {
        (Some(repo), Some(remote)) => {
            println!(
                "    repo {repo} (remote {remote}), base {}, diffed against {}",
                scan.base, scan.base_ref
            )
        }
        _ => println!("    no configured forge remote (local), base {}", scan.base),
    }
    for entry in &scan.entries {
        println!(
            "    {}",
            describe(git, entry, &scan.base, &scan.base_ref).await
        );
    }
}

async fn describe(git: &Git, entry: &WorktreeEntry, base: &str, base_ref: &str) -> String {
    let head = entry.head_sha.get(..7).unwrap_or(&entry.head_sha);
    let main = if entry.is_main {
        " [main worktree]"
    } else {
        ""
    };

    match entry.branch.as_deref() {
        None => format!("{}  (detached)  {head}{main}", entry.path.display()),
        Some(branch) if entry.prunable || !entry.path.join(".git").exists() => {
            format!(
                "{}  {branch}  {head}  (gone, not an item){main}",
                entry.path.display()
            )
        }
        Some(branch) if branch == base => {
            format!(
                "{}  {branch}  {head}  (base branch, not an item){main}",
                entry.path.display()
            )
        }
        Some(branch) => {
            let churn = match branch_churn(git, &entry.path, base_ref).await {
                Ok((added, removed)) => format!("+{added} \u{2212}{removed}"),
                Err(e) => format!("churn unavailable: {e}"),
            };
            format!("{}  {branch}  {head}  {churn}{main}", entry.path.display())
        }
    }
}
