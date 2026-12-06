//! Network settings for a single repository, supplied by its owning account.
use std::{ffi::OsString, path::PathBuf};

use perch_core::RepoKey;
use tokio::process::Command;
use url::Url;

use crate::Error;

#[derive(Clone)]
pub enum HttpsCredentials {
    Basic { username: String, token: String },
    Bearer { token: String },
}

#[derive(Clone, Debug, Default)]
pub struct GitTlsPaths {
    pub ca_bundle: Option<PathBuf>,
    pub client_cert: Option<PathBuf>,
    pub client_key: Option<PathBuf>,
}

#[derive(Clone)]
pub struct RemoteTransport {
    pub clone_url: String,
    pub https_auth: Option<HttpsCredentials>,
    pub tls: Option<GitTlsPaths>,
    pub extra_headers: Vec<(String, String)>,
}

pub(crate) struct Endpoint {
    pub(crate) transport: RemoteTransport,
    http: Option<Url>,
}

const HELPER: &str = r#"!f() { [ "$1" = get ] || return 0; while IFS='=' read -r key value; do case "$key" in protocol) p=$value;; host) h=$value;; path) r=$value;; esac; done; [ "$p" = "$PERCH_GIT_PROTOCOL" ] && [ "$h" = "$PERCH_GIT_HOST" ] && [ "$r" = "$PERCH_GIT_PATH" ] || return 0; if [ -n "$PERCH_GIT_USER" ]; then printf 'username=%s\n' "$PERCH_GIT_USER"; fi; printf 'password=%s\n' "$PERCH_GIT_TOKEN"; }; f"#;

impl Endpoint {
    pub fn new(repo: &RepoKey, mut transport: RemoteTransport) -> Result<Self, Error> {
        let bad = || Error::Parse(format!("invalid Git transport for {repo}"));
        let raw = &transport.clone_url;
        if repo.is_local()
            || raw.is_empty()
            || raw.starts_with('-')
            || raw.contains(['\r', '\n', '\0', '\\', '?', '#'])
        {
            return Err(bad());
        }
        // Convert the scp spelling into an SSH URL only for validation. Git
        // needs the original to retain its relative-path semantics.
        let scp;
        let input = if raw.contains("://") {
            raw
        } else {
            let (user, rest) = raw.split_once('@').ok_or_else(bad)?;
            if user.is_empty()
                || !user
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            {
                return Err(bad());
            }
            let (host, path) = if rest.starts_with('[') {
                let (host, path) = rest.split_once("]:").ok_or_else(bad)?;
                (format!("{host}]"), path)
            } else {
                let (host, path) = rest.split_once(':').ok_or_else(bad)?;
                (host.to_string(), path)
            };
            scp = format!("ssh://{user}@{host}/{path}");
            &scp
        };
        let url = Url::parse(input).map_err(|_| bad())?;
        let http = matches!(url.scheme(), "https" | "http");
        let identity =
            Url::parse(&format!("{}://{}/", url.scheme(), repo.host())).map_err(|_| bad())?;
        if (!http && url.scheme() != "ssh")
            || url.host() != identity.host()
            || url.password().is_some()
            || (http
                && (!url.username().is_empty()
                    || url.port_or_known_default() != identity.port_or_known_default()))
        {
            return Err(bad());
        }
        let path = percent_encoding::percent_decode_str(url.path())
            .decode_utf8()
            .map_err(|_| bad())?;
        let path = path.trim_start_matches('/').trim_end_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let actual = path.to_ascii_lowercase();
        let expected = repo.path().to_ascii_lowercase();
        if !actual
            .strip_suffix(&expected)
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('/'))
        {
            return Err(bad());
        }
        if !http
            && (transport.https_auth.is_some()
                || !transport.extra_headers.is_empty()
                || transport.tls.is_some())
        {
            return Err(bad());
        }
        if transport.https_auth.as_ref().is_some_and(|credentials| {
            let (username, token) = match credentials {
                HttpsCredentials::Basic { username, token } => (Some(username), token),
                HttpsCredentials::Bearer { token } => (None, token),
            };
            token.is_empty()
                || token.contains(['\r', '\n', '\0'])
                || username.is_some_and(|name| name.is_empty() || name.contains(['\r', '\n', '\0']))
        }) {
            return Err(bad());
        }
        if transport
            .tls
            .as_ref()
            .is_some_and(|t| t.client_cert.is_some() != t.client_key.is_some())
        {
            return Err(bad());
        }
        if transport.extra_headers.iter().any(|(n, v)| {
            n.is_empty()
                || !n
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
                || v.bytes().any(|b| (b < 32 && b != b'\t') || b == 127)
        }) {
            return Err(bad());
        }
        if http {
            // The URL parser canonicalizes default ports and the host. Use
            // the same spelling in Git's request and its credential helper.
            transport.clone_url = url.as_str().trim_end_matches('/').to_owned();
        }
        Ok(Self {
            transport,
            http: http.then_some(url),
        })
    }

    pub fn is_http(&self) -> bool {
        self.http.is_some()
    }

    /// Only selected network commands receive these values. URL-specific
    /// HTTP settings also constrain Git's subprocesses (including git-lfs).
    pub fn apply(&self, cmd: &mut Command) {
        cmd.env_remove("GIT_CONFIG_PARAMETERS");
        cmd.env_remove("GIT_TRACE_CURL");
        cmd.env_remove("GIT_CURL_VERBOSE");
        let mut configs: Vec<(String, OsString)> = vec![
            ("credential.helper".into(), "".into()),
            ("core.hooksPath".into(), "/dev/null".into()),
        ];
        if let Some(url) = &self.http {
            cmd.env("GIT_ALLOW_PROTOCOL", url.scheme());
            let scope = url.as_str().trim_end_matches('/');
            let key = |field: &str| format!("http.{scope}.{field}");
            configs.push((key("followRedirects"), "false".into()));
            configs.push((key("extraHeader"), "".into()));
            if let Some(tls) = &self.transport.tls {
                for (name, value) in [
                    ("sslCAInfo", &tls.ca_bundle),
                    ("sslCert", &tls.client_cert),
                    ("sslKey", &tls.client_key),
                ] {
                    if let Some(path) = value {
                        configs.push((key(name), path.as_os_str().to_owned()))
                    }
                }
            }
            for (name, value) in &self.transport.extra_headers {
                configs.push((key("extraHeader"), format!("{name}: {value}").into()));
            }
            if let Some(HttpsCredentials::Bearer { token }) = &self.transport.https_auth {
                configs.push((
                    key("extraHeader"),
                    format!("Authorization: Bearer {token}").into(),
                ));
            }
            if let Some(HttpsCredentials::Basic { username, token }) = &self.transport.https_auth {
                let host = &url[url::Position::BeforeHost..url::Position::AfterPort];
                let path = percent_encoding::percent_decode_str(url.path().trim_matches('/'))
                    .decode_utf8_lossy();
                cmd.env("PERCH_GIT_PROTOCOL", url.scheme())
                    .env("PERCH_GIT_HOST", host)
                    .env("PERCH_GIT_PATH", path.as_ref())
                    .env("PERCH_GIT_TOKEN", token)
                    .env("PERCH_GIT_USER", username);
                configs.push(("credential.useHttpPath".into(), "true".into()));
                configs.push((format!("credential.{scope}.helper"), "".into()));
                configs.push((format!("credential.{scope}.helper"), HELPER.into()));
            }
        } else {
            cmd.env("GIT_ALLOW_PROTOCOL", "ssh");
        }
        cmd.env("GIT_CONFIG_COUNT", configs.len().to_string());
        for (i, (key, value)) in configs.into_iter().enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{i}"), key)
                .env(format!("GIT_CONFIG_VALUE_{i}"), value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn managed_commands_override_repository_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let initialized = Command::new("git")
            .args(["init", "--bare"])
            .current_dir(dir.path())
            .output()
            .await
            .unwrap();
        assert!(initialized.status.success());
        let configured = Command::new("git")
            .args(["config", "core.hooksPath", "custom-hooks"])
            .current_dir(dir.path())
            .status()
            .await
            .unwrap();
        assert!(configured.success());
        let key = RepoKey::new("forge.example", "org/repo").unwrap();
        let endpoint = Endpoint::new(
            &key,
            RemoteTransport {
                clone_url: "https://forge.example/org/repo.git".into(),
                https_auth: None,
                tls: None,
                extra_headers: vec![],
            },
        )
        .unwrap();
        let mut command = Command::new("git");
        command
            .current_dir(dir.path())
            .args(["config", "--get", "core.hooksPath"]);
        endpoint.apply(&mut command);
        let result = command.output().await.unwrap();
        assert!(result.status.success());
        assert_eq!(
            String::from_utf8(result.stdout).unwrap().trim(),
            "/dev/null"
        );
    }

    #[test]
    fn ssh_supports_custom_ports_and_ipv6_without_http_secrets() {
        let key = RepoKey::new("[::1]:8443", "g/project").unwrap();
        let plain = |url: &str| RemoteTransport {
            clone_url: url.to_string(),
            https_auth: None,
            tls: None,
            extra_headers: vec![],
        };
        for remote in [
            "ssh://git@[::1]:2345/g/project.git",
            "git@[::1]:g/project.git",
        ] {
            let endpoint = Endpoint::new(&key, plain(remote)).unwrap();
            assert!(endpoint.http.is_none());
        }
        for remote in [
            "ssh://git@[::2]:2345/g/project.git",
            "https://[::1]/g/project.git",
            "https://[::1]:8443/other/project.git",
            "https://user:pass@[::1]:8443/g/project.git",
            "ext::other g/project.git",
            "https://[::1]:8443/g/project.git?secret",
        ] {
            assert!(Endpoint::new(&key, plain(remote)).is_err());
        }
    }
}
