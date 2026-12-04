use super::{Ctx, Preparer, PullRequest, RepoKey};
use perch_core::GitProtocol;
use perch_git::{Error, GitTlsPaths, HttpsCredentials, RemoteTransport};

impl Ctx {
    /// Snapshot the route before running credential commands. A reload while a
    /// command runs must not install its answer on another account's route.
    pub(super) async fn transport_for_repo(
        &self,
        repo: &RepoKey,
    ) -> Result<RemoteTransport, String> {
        self.transport_for_provider(repo, None).await
    }

    pub(super) async fn transport_for_provider(
        &self,
        repo: &RepoKey,
        explicit: Option<&perch_core::ForgeId>,
    ) -> Result<RemoteTransport, String> {
        let state = self.forge_connections();
        let cfg = match explicit {
            Some(id) => state
                .config
                .resolved_forges()
                .into_iter()
                .find(|p| &p.id == id && p.connection.host == repo.host()),
            None => state.config.forge_for_repo(repo),
        }
        .ok_or_else(|| format!("No forge configured for {repo}"))?;
        let forge = state.registry.by_id(&cfg.id);
        let ambient = crate::forges::uses_public_session(
            &state.config,
            cfg.connection.kind,
            &cfg.connection.host,
            &cfg.id,
        );
        let (clone_url, username) = match forge.as_ref() {
            Some(f) if f.id() == &cfg.id => (
                f.clone_url(repo, cfg.connection.git_protocol),
                f.git_credential_username().map(|s| s.into_owned()),
            ),
            None if ambient => (
                perch_forge::GitRemoteUrls::new(
                    &cfg.connection.host,
                    cfg.connection.web_base_path.as_deref(),
                    cfg.connection.ssh_user.as_deref(),
                    cfg.connection.ssh_port,
                )
                .ok_or_else(|| format!("Invalid Git endpoint for {repo}"))?
                .clone_url(repo, cfg.connection.git_protocol, ""),
                Some("x-access-token".into()),
            ),
            _ => return Err(format!("The configured forge for {repo} is unavailable")),
        };
        let mut transport = RemoteTransport {
            clone_url,
            https_auth: None,
            tls: None,
            extra_headers: Vec::new(),
        };
        if cfg.connection.git_protocol == GitProtocol::Https {
            if let Some(forge) = forge {
                let credentials = forge
                    .git_http_credentials()
                    .await
                    .map_err(|e| e.to_string())?;
                transport.https_auth = credentials.token.map(|secret| {
                    let token = secret.expose().to_owned();
                    match username {
                        Some(username) => HttpsCredentials::Basic { username, token },
                        None => HttpsCredentials::Bearer { token },
                    }
                });
                transport.extra_headers = credentials
                    .access_headers
                    .into_iter()
                    .map(|(k, v)| (k, v.expose().to_owned()))
                    .collect();
            }
            transport.tls = cfg.connection.tls.map(|t| GitTlsPaths {
                ca_bundle: t.ca_cert,
                client_cert: t.client_cert,
                client_key: t.client_key,
            });
        }
        self.with_current_forges(&state, || transport)
            .ok_or_else(|| format!("The forge for {repo} changed while preparing Git"))
    }

    /// Only resolve credentials when a managed partial clone actually lacks a blob.
    /// Already-downloaded history remains usable offline.
    pub(super) async fn hydrate_managed_trees(
        &self,
        repo: &RepoKey,
        bare: &std::path::Path,
        revisions: &[&str],
    ) -> Result<(), Error> {
        if let Some(missing) = self.preparer.missing_blobs(bare, revisions).await? {
            self.preparer_for_repo(repo)
                .await
                .map_err(Error::Parse)?
                .fetch_missing_blobs(bare, missing, |_| {})
                .await?;
        }
        Ok(())
    }

    pub(super) async fn preparer_for_repo(&self, repo: &RepoKey) -> Result<Preparer, String> {
        let transport = self.transport_for_repo(repo).await?;
        self.preparer
            .with_transport(repo, transport)
            .map_err(|e| e.to_string())
    }

    pub(super) async fn preparer_for_change(
        &self,
        clone: &RepoKey,
        pr: &PullRequest,
    ) -> Result<Preparer, Error> {
        let state = self.forge_connections();
        let (upstream, spec) = self.change_fetch_spec(clone, pr)?;
        let mut prep = self.preparer_for_repo(clone).await.map_err(Error::Parse)?;
        if upstream != *clone {
            let transport = self
                .transport_for_repo(&upstream)
                .await
                .map_err(Error::Parse)?;
            prep = prep.with_source_transport(&upstream, transport)?;
        }
        if let Some(source) = spec
            .source_repo()
            .filter(|s| **s != upstream && *s != clone)
        {
            let transport = self
                .transport_for_repo(source)
                .await
                .map_err(Error::Parse)?;
            prep = prep.with_source_transport(source, transport)?;
        }
        self.with_current_forges(&state, || prep).ok_or_else(|| {
            Error::Parse(format!("The forge for {clone} changed while preparing Git"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::tests::{ctx, nowhere};

    #[tokio::test]
    async fn configured_bitbucket_tokens_select_the_dialects_git_authentication() {
        let temp = tempfile::tempdir().unwrap();
        let api = nowhere();
        let (ctx, _) = ctx(temp.path(), &api, &[]);
        let cfg = perch_core::Config::parse(&format!(
            "[forge.providers.dc]\nkind='bitbucket_data_center'\nhost='dc.example'\ngit_protocol='https'\napi_url='{api}'\n[forge.providers.dc.auth]\ntoken='dc-test'\n[forge.providers.cloud]\nkind='bitbucket_cloud'\nhost='bitbucket.org'\ngit_protocol='https'\napi_url='{api}'\n[forge.providers.cloud.auth]\ntoken='cloud-test'"
        )).unwrap();
        ctx.replace_config(cfg);
        let dc = ctx
            .transport_for_repo(&RepoKey::new("dc.example", "TEAM/repo").unwrap())
            .await
            .unwrap();
        assert!(
            matches!(dc.https_auth, Some(HttpsCredentials::Bearer { token }) if token == "dc-test")
        );
        let cloud = ctx
            .transport_for_repo(&RepoKey::new("bitbucket.org", "team/repo").unwrap())
            .await
            .unwrap();
        assert!(
            matches!(cloud.https_auth, Some(HttpsCredentials::Basic { username, token }) if username == "x-token-auth" && token == "cloud-test")
        );
    }
}
