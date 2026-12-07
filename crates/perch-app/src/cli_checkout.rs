//! Resolve a terminal review target and fetch the same ref the desktop review uses.

use perch_core::{Config, ItemKind, PullRequest, RepoKey};
use perch_engine::context_cli::{parse_target_configured, Target};
use perch_forge::{Forge, ForgeDriverRegistry};
use perch_git::{Checkout, Preparer};

pub async fn target(
    input: &str,
    config: &Config,
    drivers: &ForgeDriverRegistry,
) -> Result<Target, String> {
    let (registry, _) = perch_engine::forges::build_registry(config, drivers);
    let expanded;
    let mut input = input.trim();
    let checkout = if input.starts_with('#') || input.contains('!') {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        let remotes = perch_git::remotes(&perch_git::cmd::Git::new(None), &cwd)
            .await
            .unwrap_or_default();
        perch_git::forge_remote_with(&remotes, |url| {
            perch_engine::repos::remote_key(&registry, url)
        })
        .map(|(_, repo)| repo)
    } else {
        None
    };
    if input.starts_with(['!', '#']) {
        let repo = checkout
            .clone()
            .or_else(|| {
                let repos = config.declared_repos();
                let mut repos = repos.iter().filter(|r| !r.identity.is_local());
                let first = repos.next()?;
                repos.next().is_none().then(|| first.identity.clone())
            })
            .ok_or("Specify the repository for this number")?;
        expanded = format!("{repo}{input}");
        input = &expanded;
    }
    parse_target_configured(input, &registry, config, checkout.as_ref())?.ok_or_else(|| {
        "Expected a forge issue or change request URL, repository#N, or GitLab project!N".into()
    })
}

pub async fn checkout(
    config: &Config,
    drivers: &ForgeDriverRegistry,
    forge: &dyn Forge,
    preparer: &Preparer,
    repo: &RepoKey,
    pr: &PullRequest,
) -> Result<Checkout, String> {
    let spec = forge
        .change_ref_for_pull(repo, pr)
        .map_err(|e| e.to_string())?;
    let preparer = if let Some(source) = spec.source_repo().filter(|source| *source != repo) {
        let transport = perch_engine::forges::cli_forge_for_repo(config, drivers, source)
            .await
            .map(|(_, transport)| transport);
        preparer
            .with_source_transport_result(source, transport)
            .map_err(|e| e.to_string())?
    } else {
        preparer.clone()
    };
    let legacy = format!("perch/pr-{}", pr.number);
    let saved = (forge.kind() == perch_core::ForgeKind::GitLab
        && preparer
            .branch_taken(&preparer.store().bare_path(repo), repo, &legacy, &[])
            .await)
        .then_some(legacy.as_str());
    let branch =
        perch_engine::backend::change_checkout_branch(Some(forge.kind()), pr.number, saved);
    preparer
        .prepare_change_after(
            repo,
            pr.number,
            &spec,
            &pr.base_ref,
            &branch,
            None,
            None,
            |_| {},
        )
        .await
        .map_err(|e| e.to_string())
}

pub async fn subject_kind(
    forge: &dyn Forge,
    repo: &RepoKey,
    number: u64,
    kind: Option<ItemKind>,
) -> Result<ItemKind, String> {
    match kind {
        Some(kind) => Ok(kind),
        None => forge
            .subject_kind(repo, number)
            .await
            .map_err(|e| e.to_string()),
    }
}
