//! Multi-forge registry construction and repository identity resolution for
//! `perch-engine`.

use std::sync::Arc;

use perch_core::{Config, ForgeKind, RepoKey, GITHUB_COM};
use perch_forge::{Forge, ForgeAuthStatus, ForgeCapabilities, ForgeRegistry, ForgeSummary};
use perch_forge_bitbucket::BitbucketForge;
use perch_forge_github::GitHubForge;
use perch_forge_gitlab::GitLabForge;
use perch_github::GitHub;

/// Construct a `ForgeRegistry` and wire-safe `ForgeSummary` list from the
/// active `Config` and optional authenticated GitHub client.
pub fn build_registry(
    config: &Config,
    github: Option<Arc<GitHub>>,
) -> (ForgeRegistry, Vec<ForgeSummary>) {
    let mut registry = ForgeRegistry::new();
    let mut summaries = Vec::new();

    for forge_cfg in config.resolved_forges() {
        // Keep login-shell discovery for a public provider using the defaults.
        let registered: Result<Option<Arc<dyn Forge>>, perch_forge::ForgeError> = match forge_cfg
            .kind
        {
            ForgeKind::GitHub
                if uses_public_session(config, forge_cfg.kind, &forge_cfg.host, &forge_cfg.id) =>
            {
                Ok(github.as_ref().map(|client| {
                    Arc::new(GitHubForge::new(
                        forge_cfg.id.clone(),
                        forge_cfg.host.clone(),
                        client.clone(),
                    )) as Arc<dyn Forge>
                }))
            }
            ForgeKind::GitHub => {
                GitHubForge::from_config(&forge_cfg).map(|f| Some(Arc::new(f) as Arc<dyn Forge>))
            }
            ForgeKind::GitLab => {
                GitLabForge::from_config(&forge_cfg).map(|f| Some(Arc::new(f) as Arc<dyn Forge>))
            }
            ForgeKind::BitbucketCloud | ForgeKind::BitbucketDataCenter => {
                BitbucketForge::from_config(&forge_cfg).map(|f| Some(Arc::new(f) as Arc<dyn Forge>))
            }
            ForgeKind::Local => continue,
        };
        let (capabilities, auth_status) = match registered {
            Ok(Some(forge)) => {
                let capabilities = forge.capabilities();
                registry.register(forge);
                (capabilities, ForgeAuthStatus::Connected { viewer: None })
            }
            Ok(None) => (ForgeCapabilities::empty(), ForgeAuthStatus::Unconfigured),
            Err(err) => (
                ForgeCapabilities::empty(),
                ForgeAuthStatus::Error {
                    message: err.to_string(),
                },
            ),
        };
        summaries.push(ForgeSummary {
            id: forge_cfg.id,
            kind: forge_cfg.kind,
            host: forge_cfg.host,
            capabilities,
            auth_status,
        });
    }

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
        && config.forge.providers.get(id.as_str()).is_none_or(|p| {
            p.auth == perch_core::ForgeAuthConfig::default()
                && p.api_url.is_none()
                && p.graphql_url.is_none()
                && p.tls.is_none()
                && p.access.is_none()
                && p.connect_timeout_secs.is_none()
                && p.request_timeout_secs.is_none()
        })
}

/// Whether the provider selected for github.com uses the legacy token resolver.
pub(crate) fn public_session_enabled(config: &Config) -> bool {
    config
        .forge_for_host(GITHUB_COM)
        .is_some_and(|f| uses_public_session(config, f.kind, &f.host, &f.id))
}

/// Probe every registered forge's `viewer()` endpoint to produce live
/// `ForgeSummary` statuses (`Connected { viewer }`, `Unauthorized`,
/// `AccessExpired`, or `Error`).
pub async fn probe_forge_summaries(
    registry: &ForgeRegistry,
    summaries: Vec<ForgeSummary>,
) -> Vec<ForgeSummary> {
    probe_with_updates(registry, summaries, |_| {}).await
}

pub(crate) async fn probe_with_updates(
    registry: &ForgeRegistry,
    mut summaries: Vec<ForgeSummary>,
    mut publish: impl FnMut(&[ForgeSummary]),
) -> Vec<ForgeSummary> {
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
        probes.spawn(async move { (index, forge.viewer().await) });
    }
    while let Some(probe) = probes.join_next().await {
        let Ok((index, result)) = probe else {
            continue;
        };
        summaries[index].auth_status = match result {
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
        publish(&summaries);
    }
    summaries
}

/// Resolve either a legacy GitHub `"owner/repo"` identity or a canonical
/// `"<host>/<path>"` identity into a `RepoKey`.
pub fn resolve_repo_key(config: &Config, repo_identity: &str) -> Option<RepoKey> {
    if perch_core::is_local(repo_identity) {
        return RepoKey::parse_canonical(repo_identity).ok();
    }
    if let Ok(key) = RepoKey::parse_canonical(repo_identity) {
        if config.forge_for_host(key.host()).is_some() {
            return Some(key);
        }
    }
    // Legacy two-segment GitHub slug defaults to github.com.
    let slug = perch_forge_github::client::github_repo_slug(repo_identity)?;
    RepoKey::github(slug).ok()
}

/// Look up the owning `Forge` and canonical `RepoKey` for a repository identity.
pub fn forge_for_repo_identity(
    registry: &ForgeRegistry,
    config: &Config,
    repo_identity: &str,
) -> Option<(Arc<dyn Forge>, RepoKey)> {
    let key = resolve_repo_key(config, repo_identity)?;
    let owner = config.forge_for_host(key.host())?;
    let forge = registry
        .by_id(&owner.id)
        .filter(|f| f.host().eq_ignore_ascii_case(&owner.host) && f.kind() == owner.kind)?;
    Some((forge, key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::ItemKind;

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
}
