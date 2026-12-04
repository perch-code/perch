//! Multi-forge registry construction and repository identity resolution for
//! `perch-engine`.

use std::sync::Arc;
use std::time::Duration;

use perch_core::{Config, ForgeKind, GitProtocol, RepoKey, GITHUB_COM};
use perch_forge::{Forge, ForgeAuthStatus, ForgeCapabilities, ForgeRegistry, ForgeSummary};
use perch_forge_bitbucket::BitbucketForge;
use perch_forge_github::GitHubForge;
use perch_forge_gitlab::GitLabForge;

/// Construct a `ForgeRegistry` and wire-safe `ForgeSummary` list from the
/// active `Config`.
pub fn build_registry(config: &Config) -> (ForgeRegistry, Vec<ForgeSummary>) {
    rebuild_registry(config, &ForgeRegistry::new(), false)
}

pub(crate) fn rebuild_registry(
    config: &Config,
    previous: &ForgeRegistry,
    reload_external_inputs: bool,
) -> (ForgeRegistry, Vec<ForgeSummary>) {
    rebuild_registry_inner(config, previous, reload_external_inputs, |_| {})
}

#[cfg(test)]
pub(crate) fn rebuild_registry_with(
    config: &Config,
    previous: &ForgeRegistry,
    reload_external_inputs: bool,
    adjust: impl FnMut(&mut perch_core::ForgeConfig),
) -> (ForgeRegistry, Vec<ForgeSummary>) {
    rebuild_registry_inner(config, previous, reload_external_inputs, adjust)
}

fn rebuild_registry_inner(
    config: &Config,
    previous: &ForgeRegistry,
    reload_external_inputs: bool,
    mut adjust: impl FnMut(&mut perch_core::ForgeConfig),
) -> (ForgeRegistry, Vec<ForgeSummary>) {
    let providers = config.resolved_forges();
    let routes = perch_core::ForgeRoutes::new(&providers, config);
    let mut registry = ForgeRegistry::with_routes(routes);
    let mut summaries = Vec::new();

    for mut forge_cfg in providers {
        adjust(&mut forge_cfg);
        let has_external_inputs = forge_cfg.connection.tls.is_some()
            || forge_cfg.connection.access.is_some()
            || !forge_cfg.connection.auth.token_command.is_empty()
            || !forge_cfg.connection.auth.token_env.is_empty();
        let reusable = !(reload_external_inputs && has_external_inputs)
            && previous.reusable(&forge_cfg).is_some();
        let registered: Result<Option<Arc<dyn Forge>>, perch_forge::ForgeError> =
            match forge_cfg.connection.kind {
                ForgeKind::GitHub
                    if !forge_cfg.connection.ambient_discovery
                        && forge_cfg.connection.host == GITHUB_COM
                        && forge_cfg.connection.auth == Default::default() =>
                {
                    Ok(None)
                }
                _ if reusable => Ok(previous.by_id(&forge_cfg.id)),
                ForgeKind::GitHub => GitHubForge::from_config(&forge_cfg)
                    .map(|f| Some(Arc::new(f) as Arc<dyn Forge>)),
                ForgeKind::GitLab => GitLabForge::from_config(&forge_cfg)
                    .map(|f| Some(Arc::new(f) as Arc<dyn Forge>)),
                ForgeKind::BitbucketCloud | ForgeKind::BitbucketDataCenter => {
                    BitbucketForge::from_config(&forge_cfg)
                        .map(|f| Some(Arc::new(f) as Arc<dyn Forge>))
                }
                ForgeKind::Local => continue,
            };
        let (capabilities, auth_status) = match registered {
            Ok(Some(forge)) => {
                let version = forge.credential_version();
                let viewer = previous
                    .verified_login(&forge_cfg.id)
                    .filter(|_| {
                        reusable && version.is_some() && forge.credential_version() == version
                    })
                    .map(str::to_owned);
                let status = if viewer.is_some() || !forge_cfg.connection.ambient_discovery {
                    ForgeAuthStatus::Connected { viewer }
                } else {
                    // Ambient accounts wait for a live viewer probe before claiming Connected.
                    ForgeAuthStatus::Unconfigured
                };
                let confirmed_unconfigured = reusable
                    && previous.summaries().iter().any(|s| {
                        s.id == forge_cfg.id
                            && s.auth_status == ForgeAuthStatus::Unconfigured
                            && s.capabilities.is_empty()
                    });
                let capabilities = if confirmed_unconfigured {
                    perch_forge::ForgeCapabilities::empty()
                } else {
                    forge.capabilities()
                };
                registry.register_configured(&forge_cfg, forge);
                registry.record_verification(&forge_cfg.id, &status, version);
                (capabilities, status)
            }
            Ok(None) => (ForgeCapabilities::empty(), ForgeAuthStatus::Unconfigured),
            Err(err) => (
                ForgeCapabilities::empty(),
                ForgeAuthStatus::Error {
                    message: err.to_string(),
                },
            ),
        };
        let viewer_identity = previous.summaries().iter()
            .find(|s| s.id == forge_cfg.id && reusable && matches!(&auth_status, ForgeAuthStatus::Connected { viewer: Some(login) } if s.viewer_identity.as_ref().is_some_and(|v| &v.login == login)))
            .and_then(|s| s.viewer_identity.clone());
        let plain_http = forge_cfg.connection.uses_plain_http();
        summaries.push(ForgeSummary {
            viewer_identity,
            id: forge_cfg.id,
            experimental: forge_cfg.connection.kind.experimental(),
            kind: forge_cfg.connection.kind,
            host: forge_cfg.connection.host,
            web_base_path: forge_cfg.connection.web_base_path,
            plain_http,
            capabilities,
            auth_status,
        });
    }

    registry.set_summaries(summaries.clone());
    (registry, summaries)
}

/// Exact pure-config predicate matching the historical unscoped public
/// `github.com` notification/history cache key format until Plan 1.
pub(crate) fn legacy_unscoped_public_github(
    config: &Config,
    kind: ForgeKind,
    host: &str,
    id: &perch_core::ForgeId,
) -> bool {
    kind == ForgeKind::GitHub
        && host.eq_ignore_ascii_case(GITHUB_COM)
        && config
            .public_auth_provider()
            .is_some_and(|ambient| id.as_str().eq_ignore_ascii_case(ambient))
        && config.forge.providers.get(id.as_str()).is_none_or(|p| {
            p.connection.auth == perch_core::ForgeAuthConfig::default()
                && p.connection.api_url.is_none()
                && p.connection.graphql_url.is_none()
                && p.connection.tls.is_none()
                && p.connection.access.is_none()
                && p.connection.connect_timeout_secs.is_none()
                && p.connection.request_timeout_secs.is_none()
        })
}

/// Build the Git transport for an explicitly selected forge account.
pub async fn remote_transport_for_forge(
    forge: &dyn Forge,
    cfg: &perch_core::ForgeConfig,
    repo: &RepoKey,
) -> Result<perch_git::RemoteTransport, String> {
    let clone_url = forge.clone_url(repo, cfg.connection.git_protocol);
    let username = forge.git_credential_username().map(|s| s.into_owned());
    let mut transport = perch_git::RemoteTransport {
        clone_url,
        https_auth: None,
        tls: None,
        extra_headers: Vec::new(),
    };
    if cfg.connection.git_protocol == GitProtocol::Https {
        let credentials = forge
            .git_http_credentials()
            .await
            .map_err(|e| e.to_string())?;
        transport.https_auth = credentials.token.map(|secret| {
            let token = secret.expose().to_owned();
            match username {
                Some(username) => perch_git::HttpsCredentials::Basic { username, token },
                None => perch_git::HttpsCredentials::Bearer { token },
            }
        });
        transport.extra_headers = credentials
            .access_headers
            .into_iter()
            .map(|(k, v)| (k, v.expose().to_owned()))
            .collect();
        transport.tls = cfg.connection.tls.as_ref().map(|t| perch_git::GitTlsPaths {
            ca_bundle: t.ca_cert.clone(),
            client_cert: t.client_cert.clone(),
            client_key: t.client_key.clone(),
        });
    }
    Ok(transport)
}

/// Select the `Forge` and Git transport used by standalone CLI commands for a repository.
pub async fn cli_forge_for_repo(
    config: &Config,
    repo: &RepoKey,
) -> Result<(Arc<dyn Forge>, perch_git::RemoteTransport), String> {
    let (registry, _) = build_registry(config);
    let cfg = config
        .forge_for_repo(repo)
        .ok_or_else(|| format!("No forge account configured for {repo}"))?;
    let forge = registry
        .by_id(&cfg.id)
        .filter(|f| f.id() == &cfg.id)
        .ok_or_else(|| format!("Forge account {} is unavailable for {repo}", cfg.id))?;
    let transport = remote_transport_for_forge(forge.as_ref(), &cfg, repo).await?;
    Ok((forge, transport))
}

/// Probe every registered forge's `viewer()` endpoint to produce live
/// `ForgeSummary` statuses (`Connected { viewer }`, `Unauthorized`,
/// `AccessExpired`, or `Error`).
pub async fn probe_forge_summaries(
    registry: &ForgeRegistry,
    summaries: Vec<ForgeSummary>,
) -> Vec<ForgeSummary> {
    let mut summaries = summaries;
    let mut probes = tokio::task::JoinSet::new();
    for (index, summary) in summaries.iter().enumerate() {
        if !matches!(summary.auth_status, ForgeAuthStatus::Connected { .. }) {
            continue;
        }
        let Some(forge) = registry.by_id(&summary.id).filter(|f| {
            f.id() == &summary.id && f.kind() == summary.kind && f.host() == summary.host
        }) else {
            continue;
        };
        probes.spawn(async move { (index, probe_viewer(forge.as_ref()).await) });
    }
    while let Some(probe) = probes.join_next().await {
        let Ok((index, result)) = probe else {
            continue;
        };
        summaries[index].capabilities = result.capabilities;
        summaries[index].viewer_identity = result.viewer;
        summaries[index].auth_status = result.status;
    }
    summaries
}

pub(crate) struct ViewerProbe {
    pub viewer: Option<perch_forge::ViewerIdentity>,
    pub status: ForgeAuthStatus,
    pub capabilities: perch_forge::ForgeCapabilities,
    pub version: Option<perch_forge::CredentialVersion>,
    pub observed_version: Option<perch_forge::CredentialVersion>,
    pub retry_after: Option<Duration>,
}

pub(crate) async fn probe_viewer(forge: &dyn Forge) -> ViewerProbe {
    let mut before = forge.credential_version();
    let mut result = forge.viewer().await;
    if result.is_ok() && (before.is_none() || before != forge.credential_version()) {
        // A 401 or proxy refresh may have rotated credentials in flight.
        before = forge.credential_version();
        result = forge.viewer().await;
    }
    let observed_version = forge.credential_version();
    let verified = before.filter(|v| result.is_ok() && Some(*v) == observed_version);
    if verified.is_some() {
        forge.probe_capabilities().await;
    }
    let retry_after = match &result {
        Ok(_) if verified.is_none() => Some(Duration::from_secs(1)),
        Err(perch_forge::ForgeError::Network(_)) => Some(Duration::from_secs(1)),
        Err(perch_forge::ForgeError::Status { status, .. }) if *status >= 500 => {
            Some(Duration::from_secs(1))
        }
        Err(perch_forge::ForgeError::RateLimited {
            retry_after_secs,
            reset_epoch,
            ..
        }) => {
            let until_reset = reset_epoch
                .map(|t| t.saturating_sub(jiff::Timestamp::now().as_second()).max(0) as u64);
            Some(Duration::from_secs(
                retry_after_secs.or(until_reset).unwrap_or(60).max(1),
            ))
        }
        _ => None,
    };
    let viewer = verified.and_then(|_| result.as_ref().ok().cloned());
    let status = match result {
        Ok(viewer) => ForgeAuthStatus::Connected {
            viewer: (!viewer.login.is_empty()).then_some(viewer.login),
        },
        Err(perch_forge::ForgeError::Unconfigured { .. }) => ForgeAuthStatus::Unconfigured,
        Err(perch_forge::ForgeError::Unauthorized { .. }) => ForgeAuthStatus::Unauthorized,
        Err(perch_forge::ForgeError::AccessExpired { remediation, .. }) => {
            ForgeAuthStatus::AccessExpired { remediation }
        }
        Err(err) => ForgeAuthStatus::Error {
            message: err.to_string(),
        },
    };
    let capabilities = if matches!(status, ForgeAuthStatus::Unconfigured) {
        perch_forge::ForgeCapabilities::empty()
    } else {
        forge.capabilities()
    };
    ViewerProbe {
        viewer,
        status,
        capabilities,
        version: verified,
        observed_version,
        retry_after,
    }
}

/// Resolve a user-supplied or canonical repository identity against the
/// configured forge hosts, failing closed when the host is unconfigured or
/// does not permit nested repository paths.
pub fn resolve_repo_key(config: &Config, repo_identity: &str) -> Option<RepoKey> {
    perch_core::parse_user_repo_input(repo_identity, &config.host_specs()).ok()
}

/// Look up the owning `Forge` and canonical `RepoKey` for a repository identity.
pub fn forge_for_repo_identity(
    registry: &ForgeRegistry,
    config: &Config,
    repo_identity: &str,
) -> Option<(Arc<dyn Forge>, RepoKey)> {
    let key = resolve_repo_key(config, repo_identity)?;
    let forge = registry.for_repo(&key)?;
    Some((forge, key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::ItemKind;

    #[test]
    fn only_the_selected_empty_auth_public_account_gets_the_legacy_credential() {
        for choose_default in [true, false] {
            let loaded = Config::parse_loaded(&format!(
                r#"
                token = "legacy"
                [forge.providers.a]
                kind = "github"
                host = "github.com"
                owners = ["owned-a"]
                default = {choose_default}
                [forge.providers.b]
                kind = "github"
                host = "github.com"
                owners = ["owned-b"]
            "#
            ))
            .unwrap();
            let cfg = loaded.config;
            let chosen = choose_default.then_some("a");
            assert_eq!(cfg.public_auth_provider(), chosen);
            assert!(!loaded.warnings.is_empty());
            let (registry, summaries) = build_registry(&cfg);
            for id in ["a", "b"] {
                let expected = chosen == Some(id);
                let key = RepoKey::github(&format!("owned-{id}/project")).unwrap();
                let owner = cfg.forge_for_repo(&key).unwrap();
                assert_eq!(owner.id.as_str(), id);
                assert_eq!(
                    owner.connection.auth.token.as_deref(),
                    expected.then_some("legacy")
                );
                assert_eq!(owner.connection.ambient_discovery, expected);
                assert_eq!(owner.connection.login_shell_fallback, expected);
                assert_eq!(registry.for_repo(&key).is_some(), expected);
                assert_eq!(
                    legacy_unscoped_public_github(
                        &cfg,
                        owner.connection.kind,
                        &owner.connection.host,
                        &owner.id
                    ),
                    expected
                );
                assert!(summaries.iter().any(|s| {
                    s.id == owner.id && s.auth_status == ForgeAuthStatus::Unconfigured
                }));
            }
        }
    }

    #[test]
    fn skipped_public_accounts_cannot_turn_a_sibling_into_the_ambient_account() {
        for extra in ["", "default = true"] {
            let cfg = Config::parse(&format!(
                r#"
                [forge.providers.public]
                kind = "github"
                host = "github.com"
                owners = ["public"]
                [forge.providers.rejected]
                kind = "github"
                host = "github.com"
                ssh_port = 0
                {extra}
            "#
            ))
            .unwrap();
            assert!(cfg.public_auth_provider().is_none());
            let (registry, summaries) = build_registry(&cfg);
            assert!(registry
                .for_repo(&RepoKey::github("public/project").unwrap())
                .is_none());
            assert!(summaries.iter().any(|s| {
                s.id.as_str() == "public" && s.auth_status == ForgeAuthStatus::Unconfigured
            }));
        }
        let cfg = Config::parse(
            r#"
            [forge.providers.public]
            kind = "github"
            host = "github.com"
            [forge.providers.work]
            kind = "github"
            host = "github.com"
            [forge.providers.work.auth]
            token = "private"
        "#,
        )
        .unwrap();
        assert_eq!(cfg.public_auth_provider(), Some("public"));
        let client = cfg.to_client_config();
        assert!(client.forge.providers["work"]
            .connection
            .auth
            .token
            .is_none());
        let providers = cfg.resolved_forges();
        let routes = perch_core::ForgeRoutes::new(&providers, &cfg);
        let wire_routes: perch_core::ForgeRoutes =
            serde_json::from_value(serde_json::to_value(&routes).unwrap()).unwrap();
        assert_eq!(wire_routes, routes);
    }

    fn two_accounts() -> Config {
        Config::parse(
            r#"
            [forge.providers.personal]
            kind = "github"
            host = "github.com"
            default = true
            [forge.providers.personal.auth]
            token = "personal"

            [forge.providers.work]
            kind = "github"
            host = "github.com"
            owners = ["Company"]
            [forge.providers.work.auth]
            token = "work"

            [[repo]]
            forge = "personal"
            path = "company/exception"
        "#,
        )
        .unwrap()
    }

    #[test]
    fn shared_host_routes_repo_urls_and_legacy_slugs_to_the_same_account() {
        let config = two_accounts();
        let (registry, summaries) = build_registry(&config);
        assert_eq!(registry.hosts(), ["github.com"]);
        assert_eq!(registry.summaries(), summaries);
        for (slug, expected) in [
            ("Company/exception", "personal"),
            ("cOMpAnY/Tools", "work"),
            ("other/repo", "personal"),
        ] {
            let repo = RepoKey::github(slug).unwrap();
            assert_eq!(registry.for_repo(&repo).unwrap().id().as_str(), expected);
            assert_eq!(config.forge_for_repo(&repo).unwrap().id.as_str(), expected);
            assert_eq!(
                forge_for_repo_identity(&registry, &config, slug)
                    .unwrap()
                    .0
                    .id()
                    .as_str(),
                expected
            );
            assert_eq!(
                registry
                    .parse_remote_url(&format!("git@github.com:{slug}.git"))
                    .unwrap()
                    .0
                    .id()
                    .as_str(),
                expected
            );
            assert_eq!(
                registry
                    .parse_web_url(&format!("https://github.com/{slug}/pull/2"))
                    .unwrap()
                    .0
                    .id()
                    .as_str(),
                expected
            );
        }
        assert_eq!(
            registry.by_host("github.com").unwrap().id().as_str(),
            "personal"
        );
    }

    #[test]
    fn an_unavailable_owner_cannot_fall_back_to_another_account_on_its_host() {
        let mut config = two_accounts();
        config
            .forge
            .providers
            .get_mut("work")
            .unwrap()
            .connection
            .api_url = Some("invalid-url".into());
        let (registry, _) = build_registry(&config);
        assert!(registry
            .summaries()
            .iter()
            .any(|s| s.id.as_str() == "work"
                && matches!(s.auth_status, ForgeAuthStatus::Error { .. })));
        assert!(registry
            .for_repo(&RepoKey::github("company/tools").unwrap())
            .is_none());
        assert!(registry
            .parse_web_url("https://github.com/company/tools/issues/1")
            .is_none());
        assert!(registry
            .for_repo(&RepoKey::github("other/repo").unwrap())
            .is_some());
    }

    #[test]
    fn reloading_routes_reuses_connections_until_credentials_or_transport_change() {
        let mut config = two_accounts();
        let (first, _) = build_registry(&config);
        let work = config.forge_by_id("work").unwrap().id;
        let personal = config.forge_by_id("personal").unwrap().id;
        config
            .forge
            .providers
            .get_mut("work")
            .unwrap()
            .routing
            .owners
            .push("new-org".into());
        let (second, _) = rebuild_registry(&config, &first, false);
        assert!(Arc::ptr_eq(
            &first.by_id(&work).unwrap(),
            &second
                .for_repo(&RepoKey::github("new-org/repo").unwrap())
                .unwrap()
        ));
        config
            .forge
            .providers
            .get_mut("work")
            .unwrap()
            .connection
            .auth
            .token = Some("rotated".into());
        let (third, _) = rebuild_registry(&config, &second, false);
        assert!(!Arc::ptr_eq(
            &second.by_id(&work).unwrap(),
            &third.by_id(&work).unwrap()
        ));
        assert!(Arc::ptr_eq(
            &first.by_id(&personal).unwrap(),
            &third.by_id(&personal).unwrap()
        ));
        config
            .forge
            .providers
            .get_mut("personal")
            .unwrap()
            .routing
            .default = false;
        let (no_default, _) = rebuild_registry(&config, &third, false);
        assert!(no_default
            .for_repo(&RepoKey::github("unknown/repo").unwrap())
            .is_none());
        assert!(no_default.by_host("github.com").is_none());
    }

    #[test]
    fn an_unknown_host_cannot_fall_through_to_a_configured_public_account() {
        let config = Config::parse(
            r#"
            [forge.providers.personal]
            kind = "github"
            host = "github.com"
            [forge.providers.personal.auth]
            token = "configured-account"
        "#,
        )
        .unwrap();
        let (registry, _) = build_registry(&config);
        assert!(
            forge_for_repo_identity(&registry, &config, "unknown.example/team/project").is_none()
        );
        assert!(
            forge_for_repo_identity(&registry, &config, "group/sub/repo").is_none(),
            "must fail closed and never treat group as a host"
        );
        assert!(
            forge_for_repo_identity(&registry, &config, "github.com/group/sub/repo").is_none(),
            "github.com rejects nested paths"
        );
        assert_eq!(
            forge_for_repo_identity(&registry, &config, "team/project")
                .unwrap()
                .1
                .host(),
            GITHUB_COM
        );
    }

    #[test]
    fn enterprise_hosts_have_independent_clients_without_a_public_session() {
        let config = Config::parse(
            r#"
            github_host = "legacy.example"
            [forge.providers.work]
            kind = "github"
            host = "github.internal"
        "#,
        )
        .unwrap();
        let (registry, summaries) = build_registry(&config);
        assert!(registry.by_host(GITHUB_COM).is_some());
        assert!(summaries
            .iter()
            .any(|s| s.host == GITHUB_COM && s.auth_status == ForgeAuthStatus::Unconfigured));
        for host in ["github.internal", "legacy.example"] {
            assert_eq!(registry.by_host(host).unwrap().kind(), ForgeKind::GitHub);
            let summary = summaries.iter().find(|s| s.host == host).unwrap();
            assert!(summary.capabilities.contains(ForgeCapabilities::REACTIONS));
        }
    }

    #[tokio::test]
    async fn mixed_forge_config_builds_registry_for_github_gitlab_and_bitbucket() {
        let config = Config::parse(
            r#"
            [forge.providers.work-gitlab]
            kind = "gitlab"
            host = "gitlab.internal.example"
            git_protocol = "ssh"

            [forge.providers.bb-cloud]
            kind = "bitbucket_cloud"
            host = "bitbucket.org"

            [[repo]]
            github = "perch-code/perch"

            [[repo]]
            forge = "work-gitlab"
            path = "org/storage/r2/blob-gateway-worker"

            [[repo]]
            forge = "bb-cloud"
            path = "my-ws/service"
            "#,
        )
        .unwrap();

        let (registry, summaries) = build_registry(&config);

        assert_eq!(registry.len(), 3);
        assert_eq!(summaries.len(), 3);

        // Legacy 2-segment GitHub identity resolves to github.com.
        let (gh_forge, gh_key) =
            forge_for_repo_identity(&registry, &config, "perch-code/perch").unwrap();
        assert_eq!(gh_forge.kind(), ForgeKind::GitHub);
        assert_eq!(gh_key.canonical(), "github.com/perch-code/perch");

        // Nested 4-segment GitLab identity resolves to work-gitlab.
        let (gl_forge, gl_key) = forge_for_repo_identity(
            &registry,
            &config,
            "gitlab.internal.example/org/storage/r2/blob-gateway-worker",
        )
        .unwrap();
        assert_eq!(gl_forge.kind(), ForgeKind::GitLab);
        assert_eq!(gl_key.path(), "org/storage/r2/blob-gateway-worker");
        assert!(gl_forge.notifications().is_some());

        // Bitbucket Cloud identity resolves to bb-cloud with degraded capabilities.
        let (bb_forge, bb_key) =
            forge_for_repo_identity(&registry, &config, "bitbucket.org/my-ws/service").unwrap();
        assert_eq!(bb_forge.kind(), ForgeKind::BitbucketCloud);
        assert_eq!(bb_key.path(), "my-ws/service");
        assert!(bb_forge.notifications().is_none());
        assert!(bb_forge.reactions().is_none());

        // Browser URL parsing dispatches cleanly across all three forges.
        let (f1, u1) = registry
            .parse_web_url("https://github.com/perch-code/perch/pull/12")
            .unwrap();
        assert_eq!(f1.kind(), ForgeKind::GitHub);
        assert_eq!(u1.subject.number, 12);
        assert_eq!(u1.subject.kind, ItemKind::PullRequest);

        let (f2, u2) = registry
            .parse_web_url(
                "https://gitlab.internal.example/org/storage/r2/blob-gateway-worker/-/merge_requests/42",
            )
            .unwrap();
        assert_eq!(f2.kind(), ForgeKind::GitLab);
        assert_eq!(u2.subject.number, 42);
        assert_eq!(u2.subject.repo.path(), "org/storage/r2/blob-gateway-worker");

        let (f3, u3) = registry
            .parse_web_url("https://bitbucket.org/my-ws/service/pull-requests/9")
            .unwrap();
        assert_eq!(f3.kind(), ForgeKind::BitbucketCloud);
        assert_eq!(u3.subject.number, 9);
    }

    #[test]
    fn build_registry_emits_summary_for_every_non_local_resolved_provider() {
        let config = Config::parse(
            r#"
            [forge.providers.gh-public]
            kind = "github"
            host = "github.com"

            [forge.providers.lab-broken]
            kind = "gitlab"
            host = "gitlab.example"
            api_url = "not-a-valid-url"

            [forge.providers.bb-cloud]
            kind = "bitbucket_cloud"
            host = "bitbucket.org"

            [forge.providers.notes]
            kind = "local"
            host = "local"
        "#,
        )
        .unwrap();
        let expected_ids: Vec<_> = config
            .resolved_forges()
            .into_iter()
            .filter(|p| p.connection.kind != ForgeKind::Local)
            .map(|p| p.id)
            .collect();
        let (_registry, summaries) = build_registry(&config);
        let summary_ids: Vec<_> = summaries.iter().map(|s| s.id.clone()).collect();
        assert_eq!(summary_ids, expected_ids);
        assert!(summaries.iter().any(|s| {
            s.id.as_str() == "gh-public" && s.auth_status == ForgeAuthStatus::Unconfigured
        }));
        assert!(summaries.iter().any(|s| {
            s.id.as_str() == "lab-broken" && matches!(s.auth_status, ForgeAuthStatus::Error { .. })
        }));
    }

    #[test]
    fn legacy_unscoped_public_github_matches_historical_predicate_conditions() {
        let id = perch_core::ForgeId::new("github").unwrap();
        let plain = Config::default();
        assert!(legacy_unscoped_public_github(
            &plain,
            ForgeKind::GitHub,
            GITHUB_COM,
            &id
        ));

        for setting in [
            "api_url = \"https://custom.example\"",
            "graphql_url = \"https://custom.example/graphql\"",
            "connect_timeout_secs = 5",
            "request_timeout_secs = 15",
            "[forge.providers.github.tls]\nca_cert = \"/tmp/ca.pem\"",
            "[forge.providers.github.access]\nheader_name = \"X-Access\"\nheader_command = [\"echo\", \"ok\"]",
        ] {
            let cfg = Config::parse(&format!(
                "[forge.providers.github]\nkind = \"github\"\nhost = \"github.com\"\n{setting}\n"
            ))
            .unwrap();
            assert!(
                !legacy_unscoped_public_github(&cfg, ForgeKind::GitHub, GITHUB_COM, &id),
                "expected false for {setting}"
            );
        }
    }

    #[tokio::test]
    async fn tokenless_ambient_github_starts_unconfigured_and_probes_unconfigured_without_http() {
        let cfg = Config::default();
        let (_registry, summaries) = build_registry(&cfg);
        let github_summary = summaries
            .iter()
            .find(|s| s.id.as_str() == "github")
            .unwrap();
        assert_eq!(github_summary.auth_status, ForgeAuthStatus::Unconfigured);
        assert!(!matches!(
            github_summary.auth_status,
            ForgeAuthStatus::Connected { .. }
        ));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = hits.clone();
        let server = tokio::spawn(async move {
            while listener.accept().await.is_ok() {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let adjust = |forge_cfg: &mut perch_core::ForgeConfig| {
            if forge_cfg.id.as_str() == "github" {
                forge_cfg.connection.api_url = Some(format!("http://{addr}"));
                forge_cfg.connection.graphql_url = Some(format!("http://{addr}/graphql"));
                forge_cfg.connection.login_shell_fallback = false;
                forge_cfg.connection.auth = perch_core::ForgeAuthConfig::default();
            }
        };
        let (mut test_registry, mut test_summaries) =
            rebuild_registry_with(&cfg, &ForgeRegistry::new(), false, adjust);
        assert_eq!(test_summaries[0].auth_status, ForgeAuthStatus::Unconfigured);
        let forge = test_registry.by_id(&github_summary.id).unwrap();
        let probe = probe_viewer(forge.as_ref()).await;
        assert_eq!(probe.status, ForgeAuthStatus::Unconfigured);
        assert!(probe.capabilities.is_empty());
        assert!(probe.retry_after.is_none());
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);

        test_summaries[0].capabilities = probe.capabilities;
        test_registry.set_summaries(test_summaries);
        let (_, reloaded_summaries) = rebuild_registry_with(&cfg, &test_registry, false, adjust);
        assert!(reloaded_summaries[0].capabilities.is_empty());
        server.abort();
    }
}
