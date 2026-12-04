use perch_core::ForgeKind;
use perch_forge_conformance::assert_transport_contract;
use perch_forge_gitlab::GitLabForge;

#[tokio::test]
async fn gitlab_transport() {
    assert_transport_contract(ForgeKind::GitLab, "/api/user", GitLabForge::from_config).await;
}
