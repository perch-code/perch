//! Run with dev/github/fixture up followed by dev/github/fixture smoke.
use std::{
    env, fs,
    path::{Path, PathBuf},
};

use perch_core::{ForgeConfig, ItemKind, RepoKey, SubjectKey};
use perch_forge::Forge;
use perch_forge_github::GitHubForge;
use serde_json::json;

#[tokio::test]
#[ignore = "requires the seeded fullsend-ai emulator"]
async fn github_and_enterprise_read_and_write_a_pull_request() -> anyhow::Result<()> {
    let state = env::var_os("PERCH_GITHUB_FIXTURE")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dev/github/.local"));
    let number = fs::read_to_string(state.join("pr-number"))?
        .trim()
        .parse()?;
    for host in ["localhost:19443", "github.com"] {
        let mut config = json!({
            "id": "emulator", "kind": "github", "host": host,
            "auth": { "token": "ghp_admin_default_token" },
            "tls": { "ca_cert": state.join("ca.pem") }
        });
        if host == "github.com" {
            config["api_url"] = json!("https://localhost:19444");
            config["graphql_url"] = json!("https://localhost:19444/graphql");
        }
        let config: ForgeConfig = serde_json::from_value(config)?;
        let forge = GitHubForge::from_config(&config)?;
        let repo = RepoKey::new(host, "admin/perch-fixture")?;
        let key = SubjectKey::new(repo.clone(), ItemKind::PullRequest, number);

        assert_eq!(forge.viewer().await?.login, "admin");
        let pull = forge.fetch_change_request(&key).await?;
        assert_eq!(pull.repo, repo);
        assert_eq!(pull.base_ref, "main");
        assert_eq!(pull.head_ref, "perch-feature");
        forge
            .client()
            .fetch_review_thread_states(&repo, number)
            .await?;

        let original = forge.fetch_discussion(&key).await?.body;
        let edited = format!("{original}\nPerch smoke test");
        forge.update_change_request(&key, &edited).await?;
        let read_back = forge.fetch_discussion(&key).await;
        forge.update_change_request(&key, &original).await?;
        assert_eq!(read_back?.body, edited);
    }
    Ok(())
}
