//! Opt-in tests for the local targets in dev/bitbucket-cloud and dev/bitbucket-dc.
use std::{env, fs, path::Path};

use perch_core::{ForgeConfig, ItemKind, RepoKey, Side, SubjectKey};
use perch_forge::{DiffAnchor, Forge};
use perch_forge_bitbucket::BitbucketForge;
use perch_forge_conformance::{
    assert_core_read_contract, assert_discussion_write_contract, assert_url_and_identity_contract,
};
use serde_json::json;

fn fixture(
    kind: &str,
    port: u16,
    path: &str,
    state: &Path,
    ca: &str,
) -> (BitbucketForge, SubjectKey) {
    let host = format!("127.0.0.1:{port}");
    let token = fs::read_to_string(state.join("token")).expect("start and seed the local fixture");
    let config: ForgeConfig = serde_json::from_value(json!({
        "id": "local", "kind": kind, "host": host,
        "tls": {"ca_cert": state.join(ca)},
        "auth": {"token": token.trim()},
    }))
    .unwrap();
    let repo = RepoKey::new(&host, path).unwrap();
    (
        BitbucketForge::from_config(&config).unwrap(),
        SubjectKey::new(repo, ItemKind::PullRequest, 1),
    )
}

async fn check_reads(forge: &BitbucketForge, key: &SubjectKey) {
    assert_url_and_identity_contract(forge, &key.repo, key.number);
    assert_core_read_contract(forge, key).await;
    let pull = forge.fetch_change_request(key).await.unwrap();
    assert_eq!(pull.base_ref, "main");
    assert_eq!(pull.head_sha.len(), 40);
    let checks = forge
        .ci()
        .unwrap()
        .fetch_checks(key, &pull.head_sha)
        .await
        .unwrap();
    assert_eq!(checks.state, perch_core::CheckState::Passing);
}

#[tokio::test]
#[ignore = "requires the seeded local Atlassian Bitbucket instance"]
async fn dc_reads() {
    let state = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dev/bitbucket-dc/.state");
    let (forge, key) = fixture(
        "bitbucket_data_center",
        7990,
        "PERCH/demo",
        &state,
        "ca.pem",
    );
    check_reads(&forge, &key).await;
}

#[tokio::test]
#[ignore = "adds comments to the seeded local Bitbucket Cloud fixture"]
async fn cloud_reads_and_writes() {
    let state = env::var_os("PERCH_CLOUD_STATE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dev/bitbucket-cloud/.state")
        });
    let port = env::var("PERCH_CLOUD_PORT").map_or(18443, |v| v.parse().expect("port"));
    let (forge, key) = fixture("bitbucket_cloud", port, "perch/demo", &state, "tls/ca.pem");
    check_reads(&forge, &key).await;
    let pull = forge.fetch_change_request(&key).await.unwrap();
    let anchor = DiffAnchor {
        path: "perch.txt".into(),
        old_path: None,
        side: Side::Right,
        line: Some(2),
        start_line: None,
        start_side: None,
        opposite_line: None,
        start_opposite_line: None,
        commit_sha: pull.head_sha,
        diff_refs: None,
    };
    assert_discussion_write_contract(&forge, &key, anchor).await;
}
