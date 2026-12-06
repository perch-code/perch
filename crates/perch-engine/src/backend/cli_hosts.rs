//! Engine-side suggestions from gh and glab's active configuration directories.
//! Only hostnames and the optional account display name are retained.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use perch_core::{Config, ForgeKind, RepoKey};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedCliHost {
    pub kind: ForgeKind,
    pub host: String,
    pub cli: String,
    pub user: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Account {
    Configured {
        #[serde(default)]
        user: yaml_serde::Value,
    },
    Other(serde::de::IgnoredAny),
}

type Hosts = BTreeMap<String, Account>;

#[derive(Deserialize)]
struct GlabConfig {
    hosts: Option<Hosts>,
}

fn config_dir(var: &str, cli: &str) -> Option<PathBuf> {
    let env_path = |name| {
        std::env::var_os(name)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    env_path(var).or_else(|| {
        env_path("XDG_CONFIG_HOME")
            .or_else(|| env_path("HOME").map(|p| p.join(".config")))
            .map(|p| p.join(cli))
    })
}

pub(super) fn paths() -> [Option<PathBuf>; 2] {
    let gh = config_dir("GH_CONFIG_DIR", "gh").map(|p| p.join("hosts.yml"));
    let glab = config_dir("GLAB_CONFIG_DIR", "glab-cli").map(|p| p.join("config.yml"));
    [gh, glab]
}

fn read_config<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let meta = path.metadata().ok()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let file = File::open(path).ok()?.take(LIMIT + 1);
    // A parser error can contain source text and must never reach logs or the UI.
    yaml_serde::from_reader(file).ok()
}

pub(super) fn discover(config: &Config, paths: &[Option<PathBuf>; 2]) -> Vec<DetectedCliHost> {
    let [gh, glab] = paths.each_ref().map(|path| path.as_deref());
    let configured = config
        .configured_hosts()
        .into_iter()
        .chain(config.github_host.iter().cloned())
        .chain(
            ForgeKind::SELECTABLE
                .iter()
                .filter_map(|kind| kind.cli_auth().map(|auth| auth.public_host.to_owned())),
        )
        .filter_map(|host| RepoKey::normalize_host(&host).ok())
        .collect::<BTreeSet<_>>();
    let mut found = Vec::new();
    for &kind in ForgeKind::SELECTABLE {
        let Some(cli) = kind
            .cli_auth()
            .and_then(|auth| auth.token_command.first().copied())
        else {
            continue;
        };
        let hosts = match cli {
            "gh" => gh.and_then(read_config::<Hosts>),
            "glab" => glab
                .and_then(read_config::<GlabConfig>)
                .and_then(|c| c.hosts),
            _ => None,
        };
        let Some(hosts) = hosts else { continue };
        let mut seen = configured.clone();
        for (key, account) in hosts {
            let Account::Configured { user } = account else {
                continue;
            };
            let Ok(host) = RepoKey::normalize_host(&key) else {
                continue;
            };
            if host == "local" || !seen.insert(host.clone()) {
                continue;
            }
            found.push(DetectedCliHost {
                kind,
                host,
                cli: cli.into(),
                user: user
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned),
            });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_host_suggestions_from_cli_files() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("hosts.yml");
        let glab = dir.path().join("config.yml");
        std::fs::write(
            &gh,
            r#"
GitHub.com: {user: public}
legacy.example: {user: legacy}
local: {}
'not/a/host': {user: invalid}
"GHE.example:9443":
    user: alice
    oauth_token: SECRET_A
    users:
        alice:
            oauth_token: SECRET_B
"#,
        )
        .unwrap();
        std::fs::write(
            &glab,
            r#"
editor: vim
hosts:
    gitlab.com: {}
    code.example:
        user: bob
        token: SECRET_C
    other.example:
        token: SECRET_D
    declared.example: {}
"#,
        )
        .unwrap();
        let mut config = Config::parse(
            r#"
github_host = "legacy.example"
[forge.providers.office]
kind = "gitlab"
host = "declared.example"
"#,
        )
        .unwrap();
        // Compare the normalized spelling on both sides, including legacy config.
        config.github_host = Some("LEGACY.Example.".into());
        let paths = [Some(gh.clone()), Some(glab)];
        let hosts = discover(&config, &paths);
        assert_eq!(
            hosts
                .iter()
                .map(|h| (h.host.as_str(), h.cli.as_str(), h.user.as_deref()))
                .collect::<Vec<_>>(),
            [
                ("ghe.example:9443", "gh", Some("alice")),
                ("code.example", "glab", Some("bob")),
                ("other.example", "glab", None),
            ]
        );
        assert!(!serde_json::to_string(&hosts).unwrap().contains("SECRET"));
        std::fs::write(&gh, "[broken YAML").unwrap();
        assert_eq!(discover(&config, &paths), hosts[1..]);
    }

    #[test]
    fn malformed_account_entries_do_not_hide_other_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("hosts.yml");
        let glab = dir.path().join("config.yml");
        let accounts = "\
empty.example:
list.example: [other]
scalar.example: false
anonymous.example: { user: [old, name] }
numeric.example: { user: 12 }
ok.example: { user: alice }";
        std::fs::write(&gh, accounts).unwrap();
        let indented = accounts
            .lines()
            .map(|s| format!("  {s}\n"))
            .collect::<String>();
        std::fs::write(&glab, format!("hosts:\n{indented}")).unwrap();
        let paths = [Some(gh), Some(glab.clone())];
        let config = Config::default();
        let found = discover(&config, &paths);
        for cli in ["gh", "glab"] {
            assert_eq!(
                found
                    .iter()
                    .filter(|h| h.cli == cli)
                    .map(|h| (h.host.as_str(), h.user.as_deref()))
                    .collect::<Vec<_>>(),
                [
                    ("anonymous.example", None),
                    ("numeric.example", None),
                    ("ok.example", Some("alice"))
                ]
            );
        }
        for contents in ["editor: vim", "hosts: null"] {
            std::fs::write(&glab, contents).unwrap();
            assert!(read_config::<GlabConfig>(&glab).unwrap().hosts.is_none());
        }
    }
}
