//! Exercise both public accounts in a fresh process, with a controlled login
//! shell and deliberately conflicting GitLab environment variables.
#![cfg(unix)]
use perch_core::{ForgeAuthConfig, ForgeId};
use perch_http::TokenProvider;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn executable(path: &Path, script: &str) {
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

// Isolate process-wide environment and login-shell caches from the test runner.
fn child(test: &str) -> std::process::Command {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", test, "--nocapture"]);
    command
}

#[tokio::test]
async fn ambient_glab_only_uses_the_requested_hosts_stored_credentials() {
    const CHILD: &str = "PERCH_TEST_AMBIENT_GL_HOST_DIR";
    let Ok(dir) = std::env::var(CHILD) else {
        let dir = tempfile::tempdir().unwrap();
        let status = child("ambient_glab_only_uses_the_requested_hosts_stored_credentials")
            .env(CHILD, dir.path())
            .env("GITLAB_TOKEN", "wrong-host-token")
            .env("GITLAB_ACCESS_TOKEN", "wrong-access-token")
            .env("OAUTH_TOKEN", "wrong-oauth-token")
            .env("GITLAB_HOST", "wrong.example")
            .env("GITLAB_API_HOST", "wrong-api.example")
            .env("GITLAB_REPO", "wrong/repo")
            .env("NO_PROMPT", "1")
            .env("PROMPT_DISABLED", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    };
    let public_env = TokenProvider::new(
        ForgeId::new("gitlab").unwrap(),
        ForgeAuthConfig {
            token_env: vec!["GITLAB_TOKEN".into(), "GITLAB_ACCESS_TOKEN".into()],
            ..Default::default()
        },
    )
    .with_ambient_discovery(true, false);
    assert!(public_env.resolve().await.unwrap().is_none());
    let dir = Path::new(&dir);
    let glab = dir.join("glab");
    executable(
        &glab,
        r#"#!/bin/sh
set -eu
[ "$GLAB_NO_PROMPT" = 1 ] && [ "$GLAB_CHECK_UPDATE" = false ] || exit 1
[ -z "${NO_PROMPT+x}${PROMPT_DISABLED+x}" ] || exit 1
if [ "$*" = 'config get token' ]; then printf '%s' "$GITLAB_TOKEN"; exit; fi
[ "$GLAB_SEND_TELEMETRY" = false ] && [ "$GLAB_ENABLE_CI_AUTOLOGIN" = false ] || exit 1
[ -z "${GITLAB_TOKEN+x}${GITLAB_ACCESS_TOKEN+x}${OAUTH_TOKEN+x}${GITLAB_HOST+x}${GITLAB_API_HOST+x}${GITLAB_REPO+x}" ] || exit 1
case "$*" in
    'auth git-credential get')
        [ -f "$PERCH_TEST_AMBIENT_GL_HOST_DIR/modern" ] || exit 1
        cat >/dev/null
        printf 'password=keyring-token\n' ;;
    'config get token --host corp.example') cat "$PERCH_TEST_AMBIENT_GL_HOST_DIR/token" ;;
    *) exit 1 ;;
esac
"#,
    );
    let config = ForgeAuthConfig {
        token_command: vec![
            glab.to_str().unwrap().into(),
            "config".into(),
            "get".into(),
            "token".into(),
            "--host".into(),
            "corp.example".into(),
        ],
        ..Default::default()
    };
    // Explicit commands also need clean stdout, and keep their configured environment.
    let mut explicit = config.clone();
    explicit.token_command.truncate(4);
    let public = TokenProvider::new(ForgeId::new("public").unwrap(), explicit);
    assert_eq!(
        public.resolve().await.unwrap().unwrap().expose(),
        "wrong-host-token"
    );
    let corp = TokenProvider::new(ForgeId::new("corp").unwrap(), config.clone())
        .with_ambient_discovery(true, false);
    for empty in ["", "null", "\"null\"", "  \n"] {
        std::fs::write(dir.join("token"), empty).unwrap();
        assert!(corp.resolve().await.unwrap().is_none());
    }
    std::fs::write(dir.join("token"), "corp-token").unwrap();
    assert_eq!(
        corp.resolve().await.unwrap().unwrap().expose(),
        "corp-token"
    );
    std::fs::write(dir.join("modern"), "").unwrap();
    let corp = TokenProvider::new(ForgeId::new("corp").unwrap(), config)
        .with_ambient_discovery(true, false);
    assert_eq!(
        corp.resolve().await.unwrap().unwrap().expose(),
        "keyring-token"
    );
}

#[tokio::test]
async fn public_accounts_share_one_login_shell() {
    const CHILD: &str = "PERCH_TEST_SHELL_DIR";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let shell = dir.path().join("shell");
        executable(
            &shell,
            r#"#!/bin/sh
echo shell >> "$PERCH_TEST_SHELL_DIR/calls"
while [ ! -f "$PERCH_TEST_SHELL_DIR/go" ]; do sleep 0.01; done
export GH_TOKEN=github-from-shell
export GITLAB_TOKEN=gitlab-from-shell
/bin/sh -c "$4"
"#,
        );
        let status = child("public_accounts_share_one_login_shell")
            .env(CHILD, dir.path())
            .env_remove("GITLAB_HOST")
            .env("SHELL", shell)
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN")
            .env_remove("GITLAB_TOKEN")
            .env_remove("GITLAB_ACCESS_TOKEN")
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("calls")).unwrap(),
            "shell\n"
        );
        return;
    }
    let public = |id, vars: [&str; 2]| {
        TokenProvider::new(
            ForgeId::new(id).unwrap(),
            ForgeAuthConfig {
                token_env: vars.map(String::from).into(),
                ..Default::default()
            },
        )
        .with_ambient_discovery(true, true)
    };
    let first = public("startup", ["GITHUB_TOKEN", "GH_TOKEN"]);
    let cancelled = tokio::spawn(async move { first.resolve().await });
    let dir = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !dir.join("calls").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    cancelled.abort();
    assert!(cancelled.await.unwrap_err().is_cancelled());
    std::fs::write(dir.join("go"), "").unwrap();

    let github = public("github", ["GITHUB_TOKEN", "GH_TOKEN"]);
    let gitlab = public("gitlab", ["GITLAB_TOKEN", "GITLAB_ACCESS_TOKEN"]);
    let (gh, gl) = tokio::join!(github.resolve(), gitlab.resolve());
    assert_eq!(gh.unwrap().unwrap().expose(), "github-from-shell");
    assert_eq!(gl.unwrap().unwrap().expose(), "gitlab-from-shell");
}

#[tokio::test]
async fn host_scoped_gh_uses_only_the_enterprise_hosts_stored_credentials() {
    const CHILD: &str = "PERCH_TEST_AMBIENT_GH_HOST_DIR";
    let Ok(dir) = std::env::var(CHILD) else {
        let dir = tempfile::tempdir().unwrap();
        let status = child("host_scoped_gh_uses_only_the_enterprise_hosts_stored_credentials")
            .env(CHILD, dir.path())
            .env("GITHUB_TOKEN", "public-token")
            .env("GH_TOKEN", "public-token")
            .env("GH_HOST", "other.example")
            .env("GH_ENTERPRISE_TOKEN", "other-enterprise")
            .env("GITHUB_ENTERPRISE_TOKEN", "other-enterprise")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    };
    let gh = Path::new(&dir).join("gh");
    executable(
        &gh,
        r#"#!/bin/sh
[ "$*" = 'auth token --hostname corp.example' ] || exit 1
[ -z "${GITHUB_TOKEN+x}${GH_TOKEN+x}${GH_HOST+x}${GH_ENTERPRISE_TOKEN+x}${GITHUB_ENTERPRISE_TOKEN+x}" ] || exit 1
echo stored-corp-token
"#,
    );
    let mut auth =
        perch_core::Config::parse("[forge.providers.work]\nkind='github'\nhost='corp.example'")
            .unwrap()
            .forge_by_id("work")
            .unwrap()
            .connection
            .auth;
    auth.token_command[0] = gh.to_str().unwrap().into();
    for ambient in [true, false] {
        let corp = TokenProvider::new(ForgeId::new("work").unwrap(), auth.clone())
            .with_ambient_discovery(ambient, false);
        assert_eq!(
            corp.resolve().await.unwrap().unwrap().expose(),
            "stored-corp-token"
        );
    }
}

#[tokio::test]
async fn explicit_sources_precede_saved_tokens_and_legacy_tokens_are_last() {
    use perch_core::WriteOnlyToken;
    let mut config = ForgeAuthConfig {
        token_env: vec!["PATH".into()],
        token_command: vec!["printf".into(), "command-value".into()],
        saved_token: Some(WriteOnlyToken::new("stored-value")),
        token: Some("legacy-value".into()),
        ..Default::default()
    };
    let path = std::env::var("PATH").unwrap();
    for (expected_source, expected_value) in [
        ("PATH", path.as_str()),
        ("printf", "command-value"),
        ("saved token", "stored-value"),
        ("config.toml", "legacy-value"),
    ] {
        let provider = TokenProvider::new(ForgeId::new("lab").unwrap(), config.clone());
        assert_eq!(
            provider.resolve().await.unwrap().unwrap().expose(),
            expected_value
        );
        assert_eq!(
            provider.credential_source().as_deref(),
            Some(expected_source)
        );
        match expected_source {
            "PATH" => config.token_env.clear(),
            "printf" => config.token_command = vec!["missing-perch-helper".into()],
            "saved token" => config.saved_token = None,
            _ => {}
        }
    }
}

#[tokio::test]
async fn login_shell_with_self_managed_gitlab_host_keeps_its_token_local() {
    const CHILD: &str = "PERCH_TEST_SHELL_PRIVATE_GITLAB";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let shell = dir.path().join("shell");
        executable(
            &shell,
            r#"#!/bin/sh
export GITLAB_HOST=corp.example GITLAB_TOKEN=self-hosted
/bin/sh -c "$4"
"#,
        );
        assert!(
            child("login_shell_with_self_managed_gitlab_host_keeps_its_token_local")
                .env(CHILD, "1")
                .env("SHELL", shell)
                .env_remove("GITLAB_TOKEN")
                .env_remove("GITLAB_HOST")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let public = TokenProvider::new(
        ForgeId::new("gitlab").unwrap(),
        ForgeAuthConfig {
            token_env: vec!["GITLAB_TOKEN".into()],
            ..Default::default()
        },
    )
    .with_ambient_discovery(true, true);
    assert!(public.resolve().await.unwrap().is_none());
}
