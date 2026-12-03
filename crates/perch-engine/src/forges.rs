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
        match forge_cfg.kind {
            ForgeKind::GitHub if !forge_cfg.host.eq_ignore_ascii_case(GITHUB_COM) => {
                summaries.push(ForgeSummary {
                    id: forge_cfg.id,
                    kind: forge_cfg.kind,
                    host: forge_cfg.host,
                    capabilities: ForgeCapabilities::empty(),
                    auth_status: ForgeAuthStatus::Error {
                        message: "GitHub Enterprise API connections are not supported yet".into(),
                    },
                });
            }
            ForgeKind::GitHub => {
                if let Some(client) = &github {
                    let forge: Arc<dyn Forge> = Arc::new(GitHubForge::new(
                        forge_cfg.id.clone(),
                        forge_cfg.host.clone(),
                        Arc::clone(client),
                    ));
                    summaries.push(ForgeSummary {
                        id: forge_cfg.id,
                        kind: ForgeKind::GitHub,
                        host: forge_cfg.host,
                        capabilities: forge.capabilities(),
                        auth_status: ForgeAuthStatus::Connected { viewer: None },
                    });
                    registry.register(forge);
                } else {
                    summaries.push(ForgeSummary {
                        id: forge_cfg.id,
                        kind: ForgeKind::GitHub,
                        host: forge_cfg.host,
                        capabilities: ForgeCapabilities::empty(),
                        auth_status: ForgeAuthStatus::Unconfigured,
                    });
                }
            }
            ForgeKind::GitLab => match GitLabForge::from_config(&forge_cfg) {
                Ok(gl) => {
                    let forge: Arc<dyn Forge> = Arc::new(gl);
                    summaries.push(ForgeSummary {
                        id: forge_cfg.id,
                        kind: ForgeKind::GitLab,
                        host: forge_cfg.host,
                        capabilities: forge.capabilities(),
                        auth_status: ForgeAuthStatus::Connected { viewer: None },
                    });
                    registry.register(forge);
                }
                Err(err) => {
                    summaries.push(ForgeSummary {
                        id: forge_cfg.id,
                        kind: ForgeKind::GitLab,
                        host: forge_cfg.host,
                        capabilities: ForgeCapabilities::empty(),
                        auth_status: ForgeAuthStatus::Error {
                            message: err.to_string(),
                        },
                    });
                }
            },
            ForgeKind::BitbucketCloud | ForgeKind::BitbucketDataCenter => {
                match BitbucketForge::from_config(&forge_cfg) {
                    Ok(bb) => {
                        let forge: Arc<dyn Forge> = Arc::new(bb);
                        summaries.push(ForgeSummary {
                            id: forge_cfg.id,
                            kind: forge_cfg.kind,
                            host: forge_cfg.host,
                            capabilities: forge.capabilities(),
                            auth_status: ForgeAuthStatus::Connected { viewer: None },
                        });
                        registry.register(forge);
                    }
                    Err(err) => {
                        summaries.push(ForgeSummary {
                            id: forge_cfg.id,
                            kind: forge_cfg.kind,
                            host: forge_cfg.host,
                            capabilities: ForgeCapabilities::empty(),
                            auth_status: ForgeAuthStatus::Error {
                                message: err.to_string(),
                            },
                        });
                    }
                }
            }
            ForgeKind::Local => {}
        }
    }

    (registry, summaries)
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
    RepoKey::new(GITHUB_COM, repo_identity).ok()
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

    #[tokio::test]
    async fn enterprise_hosts_keep_their_error_without_using_the_public_client() {
        let config = Config::parse(
            r#"
            github_host = "legacy.example"
            [forge.providers.work]
            kind = "github"
            host = "github.internal"
        "#,
        )
        .unwrap();
        let public = Arc::new(GitHub::with_base_uri("test", "http://127.0.0.1:1").unwrap());
        let (registry, summaries) = build_registry(&config, Some(public));
        assert_eq!(registry.hosts(), vec![GITHUB_COM]);
        for host in ["github.internal", "legacy.example"] {
            assert!(config.github_hosts().iter().any(|h| h == host));
            let entry = summaries.iter().find(|s| s.host == host).unwrap();
            assert!(matches!(entry.auth_status, ForgeAuthStatus::Error { .. }));
            assert!(entry.capabilities.is_empty());
        }
        let (registry, offline) = build_registry(&config, None);
        assert!(offline
            .iter()
            .any(|s| s.host == GITHUB_COM && s.auth_status == ForgeAuthStatus::Unconfigured));
        assert_eq!(
            probe_forge_summaries(&registry, offline.clone()).await,
            offline
        );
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
