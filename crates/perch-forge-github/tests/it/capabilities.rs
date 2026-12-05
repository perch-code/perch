//! What the app assumes of GitHub before the engine describes a forge.

use perch_core::Config;
use perch_forge::ForgeCapabilities;
use perch_forge_github::GitHubForge;

/// `ForgeCapabilities::github_defaults` stands in for the adapter's own
/// capabilities until the engine reports them, so it must be exactly what
/// the adapter reports, on github.com and on GitHub Enterprise alike.
#[test]
fn github_defaults_are_what_the_adapter_reports() {
    for host in ["github.com", "ghe.example.com"] {
        let config = Config::parse(&format!(
            "[forge.providers.gh]\nkind='github'\nhost='{host}'\n\
             [forge.providers.gh.auth]\ntoken='fixture'"
        ))
        .unwrap();
        let forge = GitHubForge::from_config(&config.forge_by_id("gh").unwrap()).unwrap();
        assert_eq!(
            perch_forge::capabilities(&forge),
            ForgeCapabilities::github_defaults(),
            "{host}"
        );
    }
}
