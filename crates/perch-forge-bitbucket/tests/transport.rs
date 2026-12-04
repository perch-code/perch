use perch_core::ForgeKind;
use perch_forge_bitbucket::BitbucketForge;
use perch_forge_conformance::assert_transport_contract;

#[tokio::test]
async fn bitbucket_cloud_transport() {
    assert_transport_contract(
        ForgeKind::BitbucketCloud,
        "/api/user",
        BitbucketForge::from_config,
    )
    .await;
}
#[tokio::test]
async fn bitbucket_data_center_transport() {
    assert_transport_contract(
        ForgeKind::BitbucketDataCenter,
        "/api/plugins/servlet/applinks/whoami",
        BitbucketForge::from_config,
    )
    .await;
}
