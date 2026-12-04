//! Multi-forge registry construction and repository identity resolution for
//! `perch-engine`.

use std::sync::Arc;
use std::time::Duration;

use perch_core::{Config, ForgeKind, RepoKey, GITHUB_COM};
use perch_forge::{Forge, ForgeAuthStatus, ForgeCapabilities, ForgeRegistry, ForgeSummary};
use perch_forge_bitbucket::BitbucketForge;
use perch_forge_github::GitHub;
use perch_forge_github::GitHubForge;
use perch_forge_gitlab::GitLabForge;

/// Construct a `ForgeRegistry` and wire-safe `ForgeSummary` list from the
/// active `Config` and optional authenticated GitHub client.
pub fn build_registry(
    config: &Config,
    github: Option<Arc<GitHub>>,
) -> (ForgeRegistry, Vec<ForgeSummary>) {
    rebuild_registry(config, github, &ForgeRegistry::new(), None, false)
}

pub(crate) fn rebuild_registry(
    config: &Config,
    github: Option<Arc<GitHub>>,
    previous: &ForgeRegistry,
    previous_public: Option<&perch_core::ForgeId>,
    reload_external_inputs: bool,
) -> (ForgeRegistry, Vec<ForgeSummary>) {
    let providers = config.resolved_forges();
    let routes = perch_core::ForgeRoutes::new(&providers, config);
    let mut registry = ForgeRegistry::with_routes(routes);
    let mut summaries = Vec::new();

    for forge_cfg in providers {
        // Keep login-shell discovery for a public provider using the defaults.
        let public = uses_public_session(
            config,
            forge_cfg.connection.kind,
            &forge_cfg.connection.host,
            &forge_cfg.id,
        );
        let has_external_inputs = forge_cfg.connection.tls.is_some()
            || forge_cfg.connection.access.is_some()
            || !forge_cfg.connection.auth.token_command.is_empty()
            || !forge_cfg.connection.auth.token_env.is_empty();
        let reusable = if public {
            github.is_some()
                && previous_public == Some(&forge_cfg.id)
                && previous.reusable(&forge_cfg).is_some()
        } else {
            previous_public != Some(&forge_cfg.id)
                && !(reload_external_inputs && has_external_inputs)
                && previous.reusable(&forge_cfg).is_some()
        };
        let registered: Result<Option<Arc<dyn Forge>>, perch_forge::ForgeError> =
            match forge_cfg.connection.kind {
                ForgeKind::GitHub if missing_public_auth(&forge_cfg) => Ok(None),
                _ if reusable => Ok(previous.by_id(&forge_cfg.id)),
                ForgeKind::GitHub if public => github
                    .as_ref()
                    .map(|client| {
                        GitHubForge::with_client(&forge_cfg, client.clone())
                            .map(|forge| Arc::new(forge) as Arc<dyn Forge>)
                    })
                    .transpose(),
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
                let capabilities = forge.capabilities();
                let version = forge.credential_version();
                let viewer = previous
                    .verified_login(&forge_cfg.id)
                    .filter(|_| {
                        reusable && version.is_some() && forge.credential_version() == version
                    })
                    .map(str::to_owned);
                let status = ForgeAuthStatus::Connected { viewer };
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

/// The legacy session also provides Finder/login-shell credential discovery.
pub(crate) fn uses_public_session(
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

fn missing_public_auth(provider: &perch_core::ForgeConfig) -> bool {
    provider.connection.host == GITHUB_COM && provider.connection.auth == Default::default()
}

/// Select the GitHub client used by standalone commands for a repository.
pub fn github_for_cli(
    config: &Config,
    repo: &RepoKey,
) -> Result<(Arc<GitHub>, Option<String>), String> {
    let provider = config
        .forge_for_repo(repo)
        .filter(|p| p.connection.kind == ForgeKind::GitHub && !missing_public_auth(p))
        .ok_or_else(|| format!("A GitHub account must be configured for {repo}"))?;
    if uses_public_session(
        config,
        provider.connection.kind,
        &provider.connection.host,
        &provider.id,
    ) {
        let token = perch_forge_github::resolve_token(config).ok_or("No GitHub token available")?;
        let github = GitHub::new(&token.value).map_err(|e| e.to_string())?;
        let forge = GitHubForge::new(provider.id, provider.connection.host, Arc::new(github));
        Ok((
            forge.client().clone(),
            single_public_account(config).then_some(token.value),
        ))
    } else {
        let forge = GitHubForge::from_config(&provider).map_err(|e| e.to_string())?;
        Ok((forge.client().clone(), None))
    }
}

/// Whether the provider selected for github.com uses the legacy token resolver.
pub(crate) fn public_session_enabled(config: &Config) -> bool {
    config
        .resolved_forges()
        .iter()
        .any(|f| uses_public_session(config, f.connection.kind, &f.connection.host, &f.id))
}

// The legacy Git helper is scoped only by host. Keep it off a host that
// needs per-repository account selection until git requests have a transport.
pub(crate) fn single_public_account(config: &Config) -> bool {
    perch_core::ForgeRoutes::new(&config.resolved_forges(), config).single_provider(GITHUB_COM)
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
    let capabilities = forge.capabilities();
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
        Err(perch_forge::ForgeError::Unauthorized { .. }) => ForgeAuthStatus::Unauthorized,
        Err(perch_forge::ForgeError::AccessExpired { remediation, .. }) => {
            ForgeAuthStatus::AccessExpired { remediation }
        }
        Err(err) => ForgeAuthStatus::Error {
            message: err.to_string(),
        },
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

/// Resolve either a legacy GitHub `"owner/repo"` identity or a canonical
/// `"<host>/<path>"` identity into a `RepoKey`.
pub fn resolve_repo_key(config: &Config, repo_identity: &str) -> Option<RepoKey> {
    let key = RepoKey::parse_identity(repo_identity).ok()?;
    (key.is_local()
        || config
            .configured_hosts()
            .iter()
            .any(|host| host == key.host()))
    .then_some(key)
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
            assert_eq!(public_session_enabled(&cfg), choose_default);
            assert!(!single_public_account(&cfg));
            assert!(!loaded.warnings.is_empty());
            let public = Arc::new(GitHub::new("legacy").unwrap());
            let (registry, summaries) = build_registry(&cfg, Some(public));
            for id in ["a", "b"] {
                let expected = chosen == Some(id);
                let key = RepoKey::github(&format!("owned-{id}/project")).unwrap();
                let owner = cfg.forge_for_repo(&key).unwrap();
                assert_eq!(owner.id.as_str(), id);
                assert_eq!(
                    owner.connection.auth.token.as_deref(),
                    expected.then_some("legacy")
                );
                assert_eq!(registry.for_repo(&key).is_some(), expected);
                assert_eq!(
                    uses_public_session(
                        &cfg,
                        owner.connection.kind,
                        &owner.connection.host,
                        &owner.id
                    ),
                    expected
                );
                if !expected {
                    assert!(github_for_cli(&cfg, &key).is_err());
                    assert!(summaries.iter().any(
                        |s| s.id == owner.id && s.auth_status == ForgeAuthStatus::Unconfigured
                    ));
                }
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
            assert!(!public_session_enabled(&cfg));
            assert!(!single_public_account(&cfg));
            assert!(github_for_cli(&cfg, &RepoKey::github("public/project").unwrap()).is_err());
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
        let (registry, summaries) = build_registry(&config, None);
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
        let (registry, _) = build_registry(&config, None);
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
        let (first, _) = build_registry(&config, None);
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
        let (second, _) = rebuild_registry(&config, None, &first, None, false);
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
        let (third, _) = rebuild_registry(&config, None, &second, None, false);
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
        let (no_default, _) = rebuild_registry(&config, None, &third, None, false);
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
        let (registry, _) = build_registry(&config, None);
        assert!(
            forge_for_repo_identity(&registry, &config, "unknown.example/team/project").is_none()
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
        let (registry, summaries) = build_registry(&config, None);
        assert!(registry.by_host(GITHUB_COM).is_none());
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

        let gh = Arc::new(GitHub::with_base_uri("tok", "http://127.0.0.1:1").unwrap());
        let (registry, summaries) = build_registry(&config, Some(gh));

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
        let (_registry, summaries) = build_registry(&config, None);
        let summary_ids: Vec<_> = summaries.iter().map(|s| s.id.clone()).collect();
        assert_eq!(summary_ids, expected_ids);
        assert!(summaries.iter().any(|s| {
            s.id.as_str() == "gh-public" && s.auth_status == ForgeAuthStatus::Unconfigured
        }));
        assert!(summaries.iter().any(|s| {
            s.id.as_str() == "lab-broken" && matches!(s.auth_status, ForgeAuthStatus::Error { .. })
        }));
    }
}
