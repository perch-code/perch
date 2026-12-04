use perch_core::ForgeKind;
use perch_forge_conformance::assert_transport_contract;
use perch_forge_github::GitHubForge;

#[tokio::test]
async fn github_transport() {
    assert_transport_contract(ForgeKind::GitHub, "/api/user", GitHubForge::from_config).await;
}
