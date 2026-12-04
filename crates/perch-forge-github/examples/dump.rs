//! Print one page of notifications. Smoke test for the client.
//!
//!     cargo run -p perch-forge-github --example dump

use perch_forge::Forge;
use perch_forge_github::{Config, GitHubForge, GITHUB_COM};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = Config::load();
    let forge_cfg = config
        .forge_for_host(GITHUB_COM)
        .ok_or_else(|| anyhow::anyhow!("no github.com forge configured"))?;
    let forge = GitHubForge::from_config(&forge_cfg)?;
    let creds = forge.git_http_credentials().await?;
    if creds.token.is_none() {
        anyhow::bail!("no token: set GITHUB_TOKEN or run `gh auth login`");
    }
    if let Some(source) = forge.credential_source() {
        eprintln!("token source: {source}");
    }

    let result = forge.client().list_threads().await?;

    eprintln!("threads: {}", result.threads.len());
    eprintln!("poll interval: {:?}", result.poll_interval);

    for t in result.threads.iter().take(12) {
        eprintln!(
            "  {} {:<24} {:>7} {:<18} {}",
            if t.unread { "●" } else { " " },
            t.repository.key,
            t.number_hint().map(|n| format!("#{n}")).unwrap_or_default(),
            t.reason.label(),
            t.subject.title
        );
    }

    Ok(())
}
