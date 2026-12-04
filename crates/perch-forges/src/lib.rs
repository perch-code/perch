//! Composition crate registering Perch's built-in forge drivers.

use std::sync::Arc;

use perch_core::{
    BuiltinForgeValidationRules, ForgeConfig, ForgeKind, ForgeValidationRules, ItemKind, RepoKey,
    SubjectKey, Thread, GITHUB_COM,
};
use perch_forge::{CheckThreadInfo, Forge, ForgeDriver, ForgeDriverRegistry, ForgeError};
use perch_forge_bitbucket::BitbucketForge;
use perch_forge_github::GitHubForge;
use perch_forge_gitlab::GitLabForge;

/// Driver for GitHub and GitHub Enterprise.
#[derive(Debug, Default, Clone, Copy)]
pub struct GitHubDriver;

/// Driver for GitLab.com and self-managed GitLab.
#[derive(Debug, Default, Clone, Copy)]
pub struct GitLabDriver;

/// Driver for Bitbucket Cloud.
#[derive(Debug, Default, Clone, Copy)]
pub struct BitbucketCloudDriver;

/// Driver for Bitbucket Data Center.
#[derive(Debug, Default, Clone, Copy)]
pub struct BitbucketDataCenterDriver;

struct GitHubRules;
struct GitLabRules;
struct BitbucketRules;

impl ForgeValidationRules for GitHubRules {
    fn validate_auth(
        &self,
        kind: ForgeKind,
        auth: &perch_core::ForgeAuthConfig,
    ) -> Result<(), String> {
        BuiltinForgeValidationRules.validate_auth(kind, auth)
    }

    fn validate_repo_path(&self, kind: ForgeKind, path: &str) -> bool {
        BuiltinForgeValidationRules.validate_repo_path(kind, path)
    }
}

impl ForgeValidationRules for GitLabRules {
    fn validate_auth(
        &self,
        kind: ForgeKind,
        auth: &perch_core::ForgeAuthConfig,
    ) -> Result<(), String> {
        BuiltinForgeValidationRules.validate_auth(kind, auth)
    }

    fn validate_repo_path(&self, kind: ForgeKind, path: &str) -> bool {
        BuiltinForgeValidationRules.validate_repo_path(kind, path)
    }
}

impl ForgeValidationRules for BitbucketRules {
    fn validate_auth(
        &self,
        kind: ForgeKind,
        auth: &perch_core::ForgeAuthConfig,
    ) -> Result<(), String> {
        BuiltinForgeValidationRules.validate_auth(kind, auth)
    }

    fn validate_repo_path(&self, kind: ForgeKind, path: &str) -> bool {
        BuiltinForgeValidationRules.validate_repo_path(kind, path)
    }
}

impl ForgeDriver for GitHubDriver {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitHub
    }

    fn build(&self, config: &ForgeConfig) -> Result<Option<Arc<dyn Forge>>, ForgeError> {
        if !config.connection.ambient_discovery
            && config.connection.host == GITHUB_COM
            && config.connection.auth == Default::default()
        {
            return Ok(None);
        }
        GitHubForge::from_config(config).map(|f| Some(Arc::new(f) as Arc<dyn Forge>))
    }

    fn validation_rules(&self) -> &dyn ForgeValidationRules {
        &GitHubRules
    }

    fn is_valid_notification_id(&self, id: &str) -> bool {
        perch_forge_github::valid_notification_id(id)
    }

    fn parse_check_thread(&self, thread: &Thread) -> Option<CheckThreadInfo> {
        let query = perch_forge_github::WorkflowRunQuery::from_thread(thread)?;
        let verdict = perch_forge_github::announced_verdict(&thread.subject.title);
        Some(CheckThreadInfo {
            repo: query.repo,
            workflow: query.workflow,
            branch: query.branch,
            at: query.at,
            verdict,
        })
    }

    fn is_ambient_public(&self, config: &ForgeConfig) -> bool {
        config.connection.kind == ForgeKind::GitHub
            && config.connection.host == GITHUB_COM
            && config.connection.ambient_discovery
    }

    fn validate_repo_source(&self, key: &RepoKey) -> Result<(), String> {
        let valid_owner = key.namespace().is_some_and(|owner| {
            !owner.starts_with('-')
                && owner
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        });
        let leaf = key.leaf_name();
        if !valid_owner
            || leaf.starts_with('-')
            || !leaf
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(format!("Invalid GitHub repository name in {key}"));
        }
        Ok(())
    }
}

impl ForgeDriver for GitLabDriver {
    fn kind(&self) -> ForgeKind {
        ForgeKind::GitLab
    }

    fn build(&self, config: &ForgeConfig) -> Result<Option<Arc<dyn Forge>>, ForgeError> {
        GitLabForge::from_config(config).map(|f| Some(Arc::new(f) as Arc<dyn Forge>))
    }

    fn validation_rules(&self) -> &dyn ForgeValidationRules {
        &GitLabRules
    }

    fn is_valid_notification_id(&self, id: &str) -> bool {
        perch_forge_gitlab::valid_notification_id(id)
    }

    fn allows_nested_repo_paths(&self) -> bool {
        true
    }

    fn validate_repo_source(&self, key: &RepoKey) -> Result<(), String> {
        if !perch_forge::preview::is_gitlab_project_path(key.path()) {
            return Err("Enter a GitLab project path or clone URL".into());
        }
        Ok(())
    }
}

impl ForgeDriver for BitbucketCloudDriver {
    fn kind(&self) -> ForgeKind {
        ForgeKind::BitbucketCloud
    }

    fn build(&self, config: &ForgeConfig) -> Result<Option<Arc<dyn Forge>>, ForgeError> {
        BitbucketForge::from_config(config).map(|f| Some(Arc::new(f) as Arc<dyn Forge>))
    }

    fn validation_rules(&self) -> &dyn ForgeValidationRules {
        &BitbucketRules
    }

    fn validate_repo_source(&self, key: &RepoKey) -> Result<(), String> {
        if key.path().split('/').count() != 2 {
            return Err(
                "A Bitbucket repository requires a workspace or project and a repository name"
                    .into(),
            );
        }
        Ok(())
    }
}

impl ForgeDriver for BitbucketDataCenterDriver {
    fn kind(&self) -> ForgeKind {
        ForgeKind::BitbucketDataCenter
    }

    fn build(&self, config: &ForgeConfig) -> Result<Option<Arc<dyn Forge>>, ForgeError> {
        BitbucketForge::from_config(config).map(|f| Some(Arc::new(f) as Arc<dyn Forge>))
    }

    fn validation_rules(&self) -> &dyn ForgeValidationRules {
        &BitbucketRules
    }

    fn validate_repo_source(&self, key: &RepoKey) -> Result<(), String> {
        if key.path().split('/').count() != 2 {
            return Err(
                "A Bitbucket repository requires a workspace or project and a repository name"
                    .into(),
            );
        }
        Ok(())
    }
}

/// Build the default driver registry containing all built-in remote forges.
pub fn default_drivers() -> Arc<ForgeDriverRegistry> {
    let mut registry = ForgeDriverRegistry::new();
    registry
        .register(Arc::new(GitHubDriver))
        .register(Arc::new(GitLabDriver))
        .register(Arc::new(BitbucketCloudDriver))
        .register(Arc::new(BitbucketDataCenterDriver));
    Arc::new(registry)
}

/// Convenience helper for issue URL fallback using a [`Forge`].
pub fn fallback_issue_url(forge: &dyn Forge, repo: &RepoKey, number: u64) -> String {
    forge.web_url(&perch_forge::WebUrlTarget::Subject(SubjectKey::new(
        repo.clone(),
        ItemKind::Issue,
        number,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::{
        CheckRunState, Config, ForgeRoutes, Reason, Repository, Subject, SubjectKind, Thread,
    };

    #[test]
    fn default_drivers_cover_all_remote_forges_and_rules() {
        let drivers = default_drivers();
        for kind in ForgeKind::SELECTABLE {
            assert!(
                drivers.driver(*kind).is_some(),
                "missing driver for {kind:?}"
            );
        }
        assert!(drivers.allows_nested_repo_paths(ForgeKind::GitLab));
        assert!(!drivers.allows_nested_repo_paths(ForgeKind::GitHub));
        assert!(drivers.is_valid_notification_id(ForgeKind::GitHub, "123456"));
        assert!(!drivers.is_valid_notification_id(ForgeKind::GitHub, "abc"));
        assert!(drivers.is_valid_notification_id(ForgeKind::GitLab, "gl:todo:789"));
        assert!(!drivers.is_valid_notification_id(ForgeKind::GitLab, "not-a-todo"));
        assert!(!drivers.is_valid_notification_id(ForgeKind::BitbucketCloud, "1"));

        let cfg = Config::parse(
            r#"
            [forge.providers.github]
            kind = "github"
            host = "github.com"
            "#,
        )
        .unwrap();
        let mut github_unconfigured = cfg.resolved_forges().into_iter().next().unwrap();
        github_unconfigured.connection.ambient_discovery = false;
        github_unconfigured.connection.auth = Default::default();
        assert!(drivers.build(&github_unconfigured).unwrap().is_none());
        assert!(!drivers.is_ambient_public(&github_unconfigured));

        let mut ambient = github_unconfigured.clone();
        ambient.connection.ambient_discovery = true;
        assert!(drivers.is_ambient_public(&ambient));
        assert!(drivers.build(&ambient).unwrap().is_some());

        let repo = RepoKey::github("org/repo").unwrap();
        let thread = Thread {
            id: "1".into(),
            forge: None,
            unread: true,
            local_unread: false,
            local_read: false,
            restored_at: None,
            reason: Reason::CiActivity,
            updated_at: "2026-09-14T14:02:00Z".parse().unwrap(),
            last_read_at: None,
            subject: Subject {
                title: "CI workflow run failed for main branch".into(),
                url: None,
                kind: SubjectKind::CheckSuite,
                latest_comment_url: None,
            },
            check_verdict: None,
            repository: Repository {
                key: repo.clone(),
                owner_avatar_url: String::new(),
            },
            subject_snapshot: None,
            run_snapshot: None,
            snoozed_until: None,
        };
        let info = drivers.parse_check_thread(&thread).unwrap();
        assert_eq!(info.repo, repo);
        assert_eq!(info.workflow, "CI");
        assert_eq!(info.branch, "main");
        assert_eq!(info.verdict, Some(CheckRunState::Failure));

        assert!(ForgeRoutes::new(&[], &Default::default())
            .for_repo(&repo)
            .is_none());
    }
}
