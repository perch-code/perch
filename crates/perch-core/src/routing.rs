//! Account selection for repository identities. Routes include configured
//! providers even if their transport could not be initialized.

use crate::{config::RejectedRoutes, Config, ForgeConfig, ForgeId, RepoKey};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ForgeRoutes {
    explicit: BTreeMap<RepoKey, BTreeSet<ForgeId>>,
    unavailable: BTreeSet<RepoKey>,
    hosts: BTreeMap<String, HostRoutes>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct HostRoutes {
    providers: BTreeSet<ForgeId>,
    rejected: Option<RejectedRoutes>,
    defaults: BTreeSet<ForgeId>,
    owners: BTreeMap<String, BTreeSet<ForgeId>>,
}

impl ForgeRoutes {
    pub fn new(providers: &[ForgeConfig], config: &Config) -> Self {
        let mut routes = Self {
            unavailable: config.forge.unavailable_repos.clone(),
            ..Self::default()
        };
        for provider in providers {
            let Ok(normalized) = RepoKey::normalize_host(&provider.connection.host) else {
                continue;
            };
            let host = routes.hosts.entry(normalized).or_default();
            host.providers.insert(provider.id.clone());
            if provider.routing.default {
                host.defaults.insert(provider.id.clone());
            }
            for owner in &provider.routing.owners {
                host.owners
                    .entry(owner.to_ascii_lowercase())
                    .or_default()
                    .insert(provider.id.clone());
            }
        }
        for (host, rejected) in &config.forge.rejected_routes {
            routes.hosts.entry(host.clone()).or_default().rejected = Some(rejected.clone());
        }
        for repo in &config.repo {
            if let (Some(id), Some(path)) = (&repo.forge, &repo.path) {
                if let Some(provider) = providers
                    .iter()
                    .find(|p| p.id.as_str().eq_ignore_ascii_case(id))
                {
                    if let Ok(key) = RepoKey::new(&provider.connection.host, path) {
                        routes
                            .explicit
                            .entry(key)
                            .or_default()
                            .insert(provider.id.clone());
                    }
                }
            }
        }
        routes
    }

    pub fn for_repo(&self, repo: &RepoKey) -> Option<&ForgeId> {
        if self.unavailable.contains(repo) {
            return None;
        }
        if let Some(explicit) = self.explicit.get(repo) {
            return unique(explicit);
        }
        let host = self.hosts.get(repo.host())?;
        let owner = repo.path().split('/').next()?.to_ascii_lowercase();
        if host
            .rejected
            .as_ref()
            .is_some_and(|routes| routes.owners.contains(&owner))
        {
            return None;
        }
        match host.owners.get(&owner) {
            Some(accounts) => unique(accounts),
            None => host.default_provider(),
        }
    }

    /// A host-only credential or legacy inbox id is safe only for a single
    /// registered account with no rejected siblings.
    pub fn single_provider(&self, host: &str) -> bool {
        RepoKey::normalize_host(host)
            .ok()
            .and_then(|host| self.hosts.get(&host))
            .is_some_and(|routes| routes.providers.len() == 1 && routes.rejected.is_none())
    }

    pub fn for_host(&self, host: &str) -> Option<&ForgeId> {
        self.hosts
            .get(&RepoKey::normalize_host(host).ok()?)?
            .default_provider()
    }
}

impl HostRoutes {
    fn default_provider(&self) -> Option<&ForgeId> {
        if self
            .rejected
            .as_ref()
            .is_some_and(|r| r.default || self.defaults.is_empty())
        {
            None
        } else if self.defaults.is_empty() {
            unique(&self.providers)
        } else {
            unique(&self.defaults)
        }
    }
}

fn unique(accounts: &BTreeSet<ForgeId>) -> Option<&ForgeId> {
    if accounts.len() == 1 {
        accounts.first()
    } else {
        None
    }
}

impl Config {
    pub fn forge_for_repo(&self, repo: &RepoKey) -> Option<ForgeConfig> {
        let providers = self.resolved_forges();
        let routes = ForgeRoutes::new(&providers, self);
        let id = routes.for_repo(repo)?;
        providers.into_iter().find(|p| &p.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_explicit_account_prevents_owner_and_default_fallback() {
        let config = Config::parse(
            r#"
            [forge.providers.good]
            kind = "github"
            host = "github.com"
            owners = ["team"]
            default = true

            [forge.providers.invalid]
            kind = "github"
            host = "github.com"
            ssh_port = 0

            [[repo]]
            forge = "Invalid"
            path = "Team/Secret"
        "#,
        )
        .unwrap();
        assert!(config.repo.is_empty());
        assert!(config.forge_by_id("invalid").is_none());
        let blocked = RepoKey::parse_identity("team/SECRET").unwrap();
        let sibling = RepoKey::github("Team/another").unwrap();
        let providers = config.resolved_forges();
        let routes = ForgeRoutes::new(&providers, &config);
        let persisted: ForgeRoutes =
            serde_json::from_value(serde_json::to_value(&routes).unwrap()).unwrap();
        for routes in [routes, persisted] {
            assert!(routes.for_repo(&blocked).is_none());
            assert_eq!(routes.for_repo(&sibling).unwrap().as_str(), "good");
        }
        assert!(config.forge_for_repo(&blocked).is_none());
    }

    #[test]
    fn rejected_provider_claims_block_implicit_routes_after_parse_and_wire_transfer() {
        for default in [false, true] {
            let config = Config::parse(&format!(
                r#"
                [forge.providers.active]
                kind = "gitlab"
                host = "git.example"
                owners = ["team", "shared"]
                [forge.providers.unavailable]
                kind = "gitlab"
                host = "git.example"
                owners = ["SHARED", "secret"]
                default = {default}
                ssh_port = 0
                [[repo]]
                forge = "active"
                path = "shared/override"
            "#
            ))
            .unwrap();
            assert!(config.forge_for_host("git.example").is_none());
            let providers = config.resolved_forges();
            let routes = ForgeRoutes::new(&providers, &config);
            let on_wire: ForgeRoutes =
                serde_json::from_value(serde_json::to_value(&routes).unwrap()).unwrap();
            for routes in [routes, on_wire] {
                assert!(!routes.single_provider("git.example"));
                for slug in ["other/project", "secret/project", "SHARED/project"] {
                    assert!(routes
                        .for_repo(&RepoKey::new("git.example", slug).unwrap())
                        .is_none());
                }
                for slug in ["team/project", "SHARED/override"] {
                    assert_eq!(
                        routes
                            .for_repo(&RepoKey::new("git.example", slug).unwrap())
                            .unwrap()
                            .as_str(),
                        "active"
                    );
                }
            }
        }
    }

    #[test]
    fn conflicting_owner_and_default_routes_require_an_explicit_account() {
        let config = Config::parse(
            r#"
            [forge.providers.a]
            kind = "github"
            host = "github.com"
            owners = ["shared", "only-a"]
            default = true
            [forge.providers.b]
            kind = "github"
            host = "github.com"
            [[repo]]
            forge = "b"
            path = "shared/declared"
        "#,
        )
        .unwrap();
        let mut providers = config.resolved_forges();
        let b = providers.iter_mut().find(|p| p.id.as_str() == "b").unwrap();
        b.connection.host = "GITHUB.COM.".into();
        b.routing.default = true;
        b.routing.owners = vec!["SHARED".into()];
        let routes = ForgeRoutes::new(&providers, &config);
        let selected = |slug: &str| {
            routes
                .for_repo(&RepoKey::github(slug).unwrap())
                .map(ForgeId::as_str)
        };
        assert!(routes.for_host("github.com").is_none());
        assert_eq!(selected("other/repo"), None);
        assert_eq!(selected("shared/unspecified"), None);
        assert_eq!(selected("SHARED/declared"), Some("b"));
        assert_eq!(selected("only-a/repo"), Some("a"));
    }
}
