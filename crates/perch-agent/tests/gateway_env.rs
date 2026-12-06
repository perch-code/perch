//! Tests for corporate AI gateway env passthrough and forge-token scrubbing.

use std::collections::BTreeMap;

use perch_agent::{
    apply_agent_env, is_hard_scrubbed_env, is_scrubbed_env, is_scrubbed_env_with_passthrough,
};
use tokio::process::Command;

#[test]
fn env_passthrough_allows_gateway_tokens_but_never_forge_tokens() {
    let passthrough = vec![
        "CF_AIG_TOKEN".to_string(),
        "LITELLM_API_KEY".to_string(),
        "AWS_SESSION_TOKEN".to_string(),
        // Even if someone lists a forge token, it stays unconditionally scrubbed.
        "GITHUB_TOKEN".to_string(),
        "GITLAB_TOKEN".to_string(),
        "GITLAB_ACCESS_TOKEN".to_string(),
        "PERCH_GIT_TOKEN".to_string(),
    ];

    // Default scrubbing blocks custom gateway tokens.
    assert!(is_scrubbed_env("CF_AIG_TOKEN"));
    assert!(is_scrubbed_env("LITELLM_API_KEY"));
    assert!(is_scrubbed_env("AWS_SESSION_TOKEN"));

    // Passthrough permits explicitly allowlisted gateway tokens.
    assert!(!is_scrubbed_env_with_passthrough(
        "CF_AIG_TOKEN",
        &passthrough
    ));
    assert!(!is_scrubbed_env_with_passthrough(
        "cf_aig_token",
        &passthrough
    ));
    assert!(!is_scrubbed_env_with_passthrough(
        "LITELLM_API_KEY",
        &passthrough
    ));
    assert!(!is_scrubbed_env_with_passthrough(
        "AWS_SESSION_TOKEN",
        &passthrough
    ));

    // Unlisted secrets remain scrubbed.
    assert!(is_scrubbed_env_with_passthrough(
        "RANDOM_SECRET",
        &passthrough
    ));

    // Forge tokens remain unconditionally scrubbed.
    for tok in [
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "GITLAB_TOKEN",
        "GITLAB_ACCESS_TOKEN",
        "PERCH_GIT_TOKEN",
    ] {
        assert!(is_hard_scrubbed_env(tok));
        assert!(is_scrubbed_env_with_passthrough(tok, &passthrough));
    }
}

#[tokio::test]
async fn apply_agent_env_injects_non_secret_gateway_url_and_blocks_forge_tokens() {
    let mut extra = BTreeMap::new();
    extra.insert(
        "ANTHROPIC_BASE_URL".into(),
        "https://gateway.internal.example/anthropic".into(),
    );
    extra.insert("GITLAB_TOKEN".into(), "should-never-appear".into());

    let mut cmd = Command::new("sh");
    cmd.args([
        "-c",
        "printf '%s|%s' \"$ANTHROPIC_BASE_URL\" \"$GITLAB_TOKEN\"",
    ]);
    apply_agent_env(&mut cmd, &[], &extra);

    let out = cmd.output().await.unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "https://gateway.internal.example/anthropic|"
    );
}

#[tokio::test]
async fn hard_scrub_applies_to_literals_commands_passthrough_and_prepared_children() {
    use perch_agent::{AgentEnvConfig, Backend};
    let cfg = AgentEnvConfig {
        env_passthrough: vec!["CORP_LOGIN".into(), "OPENCODE_API_KEY".into()],
        env: BTreeMap::from([
            ("Corp_Login".into(), "secret".into()),
            ("NODE_OPTIONS".into(), "from config".into()),
        ]),
        env_commands: BTreeMap::from([("corp_login".into(), vec!["never-execute-this".into()])]),
        hard_scrub: vec!["CORP_LOGIN".into(), "OPENCODE_API_KEY".into()],
        ..Default::default()
    };
    let resolved = cfg.resolve_async().await.unwrap();
    let mut cmd = Command::new("sh");
    cmd.env("Corp_Login", "existing")
        .env("OPENCODE_API_KEY", "existing")
        .args([
            "-c",
            r#"printf '%s|%s|%s' "$Corp_Login" "$OPENCODE_API_KEY" "$NODE_OPTIONS""#,
        ]);
    resolved.apply_for(Backend::OpenCode, &mut cmd);
    assert!(resolved.var_os("Corp_Login").is_none());
    assert_eq!(cmd.output().await.unwrap().stdout, b"||from config");
}

#[tokio::test]
async fn an_opencode_catalog_receives_the_explicit_gateway_key() {
    use perch_agent::{opencode_catalog_with_env, AgentEnvConfig};
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    const FIXTURE: &str = "PERCH_TEST_OPENCODE_CONFIG_PRECEDENCE";
    if std::env::var_os(FIXTURE).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "an_opencode_catalog_receives_the_explicit_gateway_key",
            ])
            .env(FIXTURE, "1")
            .env("PERCH_HOME", temp.path())
            .env("OPENCODE_API_KEY", "inherited")
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        return;
    }
    let binary = temp.path().join("mock-opencode");
    std::fs::write(
        &binary,
        "#!/bin/sh\n[ \"$OPENCODE_API_KEY\" = injected ] && echo gateway/model\n",
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let cfg = AgentEnvConfig {
        env: BTreeMap::from([("OPENCODE_API_KEY".into(), "injected".into())]),
        ..Default::default()
    };
    assert_eq!(
        opencode_catalog_with_env(&binary, &cfg.resolve_async().await.unwrap())
            .await
            .unwrap(),
        ["gateway/model"]
    );
}
