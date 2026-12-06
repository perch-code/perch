//! Engine-owned tokens, kept separately from editable configuration.
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::config_edit::{ProviderEdit, ProviderScope};
use crate::{ForgeId, Setting};

/// A secret accepted by a Settings write. Returned snapshots contain only account IDs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WriteOnlyToken(String);

impl WriteOnlyToken {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for WriteOnlyToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for WriteOnlyToken {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    token: WriteOnlyToken,
}

#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Credentials {
    #[serde(default)]
    forge: BTreeMap<ForgeId, Entry>,
}

fn check_file(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => Err(io::Error::other("refusing a symbolic link")),
        Ok(meta) if !meta.is_file() => Err(io::Error::other("expected a regular file")),
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

impl Credentials {
    pub(crate) fn read(path: &Path) -> Result<Self, String> {
        Self::read_file(path).map_err(|e| format!("Cannot read credentials.toml: {e}"))
    }

    fn read_file(path: &Path) -> io::Result<Self> {
        check_file(path)?;
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let mut file = match options.open(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            other => other?,
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("expected a regular file"));
        }
        let mut text = Zeroizing::new(String::new());
        file.read_to_string(&mut text)?;
        // TOML errors may quote an entire token-bearing line.
        let mut stored: Self = toml::from_str(&text)
            .map_err(|_| io::Error::other("invalid credentials file format"))?;
        stored
            .forge
            .retain(|_, entry| !entry.token.expose().trim().is_empty());
        if stored
            .forge
            .values()
            .any(|entry| entry.token.expose().len() > 64 * 1024)
        {
            return Err(io::Error::other("credential exceeds 64 KiB"));
        }
        Ok(stored)
    }

    pub(crate) fn get(&self, id: &ForgeId) -> Option<&WriteOnlyToken> {
        self.forge.get(id).map(|entry| &entry.token)
    }

    pub(crate) fn edited(&self, changes: &[Setting]) -> Result<Self, String> {
        let mut edited = self.clone();
        // A new declaration must never inherit a stale entry for a deleted account.
        for change in changes {
            if let Setting::Provider {
                scope: ProviderScope::Forge,
                id,
                edit: ProviderEdit::Remove | ProviderEdit::Add(_),
            } = change
            {
                if let Ok(id) = ForgeId::new(id) {
                    edited.forge.remove(&id);
                }
            }
        }
        for change in changes {
            if let Setting::ForgeToken { id, token } = change {
                if let Some(token) = token {
                    let value = token.expose().trim();
                    if value.is_empty() || value.len() > 64 * 1024 {
                        return Err("Enter a non-empty token of at most 64 KiB".into());
                    }
                    edited.forge.insert(
                        id.clone(),
                        Entry {
                            token: WriteOnlyToken::new(value),
                        },
                    );
                } else {
                    edited.forge.remove(id);
                }
            }
        }
        Ok(edited)
    }

    /// Stage the complete replacement before touching config.toml. The caller
    /// holds the settings write lock until both renames have completed.
    pub(crate) fn stage(&self, path: &Path) -> io::Result<tempfile::NamedTempFile> {
        check_file(path)?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        let text = Zeroizing::new(
            toml::to_string(self).map_err(|_| io::Error::other("cannot encode credentials"))?,
        );
        temp.write_all(text.as_bytes())?;
        temp.as_file().sync_all()?;
        Ok(temp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_edit::{ProviderFields, ProviderValue};
    use crate::{write_settings, Config};

    fn provider(id: &str, edit: ProviderEdit) -> Setting {
        Setting::Provider {
            scope: ProviderScope::Forge,
            id: id.into(),
            edit,
        }
    }

    fn add(id: &str, host: &str) -> Setting {
        provider(
            id,
            ProviderEdit::Add(ProviderFields::from([
                ("kind".into(), Some(ProviderValue::Text("gitlab".into()))),
                ("host".into(), Some(ProviderValue::Text(host.into()))),
            ])),
        )
    }

    fn token(id: &str, value: Option<&str>) -> Setting {
        Setting::ForgeToken {
            id: ForgeId::new(id).unwrap(),
            token: value.map(WriteOnlyToken::new),
        }
    }

    #[test]
    fn settings_write_and_reload_private_tokens_without_returning_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let secrets = path.with_file_name("credentials.toml");
        fs::write(&secrets, "[forge.orphan]\ntoken='unused'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&secrets, fs::Permissions::from_mode(0o644)).unwrap();
        }
        let changes = [
            token("Lab", Some("private-value")),
            add("Lab", "gitlab.com"),
        ];
        write_settings(&path, &changes, &[]).unwrap();
        let config = Config::read(&path).unwrap();
        let forges = config.resolved_forges();
        let lab = forges.iter().find(|f| f.id.as_str() == "lab").unwrap();
        assert_eq!(
            lab.connection.auth.saved_token.as_ref().unwrap().expose(),
            "private-value"
        );
        assert!(!lab.connection.ambient_discovery);
        assert!(forges.iter().all(|f| f.id.as_str() != "orphan"));
        let client = config.to_client_config();
        assert_eq!(
            client.forge.saved_token_accounts.iter().collect::<Vec<_>>(),
            [&lab.id]
        );
        assert!(client.forge.providers["lab"]
            .connection
            .auth
            .saved_token
            .is_none());
        for value in [
            fs::read_to_string(&path).unwrap(),
            serde_json::to_string(&client).unwrap(),
            format!("{config:?}"),
            format!("{changes:?}"),
        ] {
            assert!(!value.contains("private-value"));
        }
        assert!(format!("{changes:?}").contains("[REDACTED]"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                secrets.metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        write_settings(&path, &[add("other", "gitlab.com")], &[]).unwrap();
        let config = Config::read(&path).unwrap();
        assert!(
            config
                .resolved_forges()
                .iter()
                .find(|f| f.id.as_str() == "other")
                .unwrap()
                .connection
                .ambient_discovery
        );
        write_settings(&path, &[provider("LAB", ProviderEdit::Remove)], &[]).unwrap();
        assert!(!fs::read_to_string(&secrets)
            .unwrap()
            .contains("private-value"));
    }

    #[test]
    fn unrelated_engine_edits_return_resolved_auth_and_client_edits_leave_it_on_the_engine() {
        use crate::config_edit::write_client_settings;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let changes = [add("lab", "gitlab.com"), token("lab", Some("saved"))];
        write_settings(&path, &changes, &[]).unwrap();
        let written = write_settings(&path, &[Setting::PollIntervalSecs(Some(50))], &[]).unwrap();
        assert_eq!(
            written.config.forge.providers["lab"]
                .connection
                .auth
                .saved_token
                .as_ref()
                .unwrap()
                .expose(),
            "saved"
        );
        let store = path.with_file_name("credentials.toml");
        fs::write(&store, "invalid fixture").unwrap();
        write_client_settings(&path, &[Setting::Zoom(Some(1.2))]).unwrap();
        assert_eq!(fs::read_to_string(&store).unwrap(), "invalid fixture");
        assert!(write_client_settings(&path, &changes).is_err());
        let written = write_settings(&path, &[Setting::PollIntervalSecs(Some(55))], &[]).unwrap();
        assert!(written
            .warnings
            .iter()
            .any(|w| w.contains("credentials.toml")));
        assert!(written
            .warnings
            .iter()
            .all(|w| !w.contains("invalid fixture")));
        assert!(
            !written
                .config
                .forge_by_id("lab")
                .unwrap()
                .connection
                .ambient_discovery
        );
    }

    #[test]
    fn clear_and_replacement_remove_the_legacy_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let store = path.with_file_name("credentials.toml");
        let original =
            "[forge.providers.Lab]\nkind='gitlab'\nhost='gitlab.com'\nauth.token='old-value'\n";
        for change in [Some("new-value"), None] {
            fs::write(&path, original).unwrap();
            let config = Config::read(&path).unwrap();
            assert!(config
                .to_client_config()
                .forge
                .config_token_accounts
                .contains(&ForgeId::new("lab").unwrap()));
            write_settings(&path, &[token("lab", change)], &[]).unwrap();
            assert!(!fs::read_to_string(&path).unwrap().contains("old-value"));
            let stored = Credentials::read(&store).unwrap();
            assert_eq!(
                stored
                    .get(&ForgeId::new("lab").unwrap())
                    .map(WriteOnlyToken::expose),
                change
            );
        }
    }

    #[test]
    fn invalid_provider_and_unknown_id_do_not_change_either_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let secrets = path.with_file_name("credentials.toml");
        for changes in [
            vec![add("lab", "bad host"), token("lab", Some("fail"))],
            vec![token("unknown", Some("fail"))],
        ] {
            assert!(write_settings(&path, &changes, &[]).is_err());
            assert!(!path.exists());
            assert!(!secrets.exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn credentials_symlinks_are_never_read_or_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let store = path.with_file_name("credentials.toml");
        let target = dir.path().join("other");
        write_settings(&path, &[add("lab", "gitlab.com")], &[]).unwrap();
        let content = "[forge.lab]\ntoken='other-secret'\n";
        fs::write(&target, content).unwrap();
        std::os::unix::fs::symlink(&target, &store).unwrap();
        let loaded = Config::read_loaded(&path).unwrap();
        assert!(loaded
            .warnings
            .iter()
            .any(|w| w.contains("refusing a symbolic link")));
        let lab = loaded
            .config
            .resolved_forges()
            .into_iter()
            .find(|f| f.id.as_str() == "lab")
            .unwrap();
        assert!(lab.connection.auth.saved_token.is_none());
        assert!(!lab.connection.ambient_discovery);
        assert!(write_settings(&path, &[token("lab", Some("replacement"))], &[]).is_err());
        assert!(store.is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), content);
    }
}
