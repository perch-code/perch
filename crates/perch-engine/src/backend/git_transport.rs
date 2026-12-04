use super::{Ctx, Preparer, PullRequest, RepoKey};
use perch_git::{Error, RemoteTransport};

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
        let forge = state
            .registry
            .by_id(&cfg.id)
            .filter(|f| f.id() == &cfg.id)
            .ok_or_else(|| format!("The configured forge for {repo} is unavailable"))?;
        let transport =
            crate::forges::remote_transport_for_forge(forge.as_ref(), &cfg, repo).await?;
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
    use perch_git::HttpsCredentials;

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
