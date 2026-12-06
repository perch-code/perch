//! Giving each `[[repo]]` its identity.
//!
//! An entry with `github` or `forge` and `path` has an explicit identity.
//! For a root-only entry, a recognized forge remote supplies the repository
//! identity. Other checkouts use `local/<name>`. What decides is the root's
//! remotes, one git command over one directory, so it runs once, at
//! startup before the sidebar is told its repositories, and again in every
//! harness command that reads the file. Until it has run, a root-only
//! entry has no identity and nothing lists it, which is why every reader
//! of `[[repo]]` loads through here rather than through `Config::load`
//! alone.

use perch_core::{parse_user_repo_input, Config, ForgeId, HostSpec, RepoKey};
use perch_forge::{ForgeDriverRegistry, ForgeRegistry};
use perch_git::cmd::Git;

/// Resolve each root-only entry from its remotes, independently of the
/// scan for a base branch. If its remotes cannot be read, keep the local
/// entry in the sidebar and record a warning. Deduplicate entries after
/// resolution so an explicit declaration and its checkout share one row.
pub async fn resolve(
    config: &mut Config,
    warnings: &mut Vec<String>,
    git: &Git,
    drivers: &ForgeDriverRegistry,
) {
    let (registry, _) = crate::forges::build_registry(config, drivers);
    for entry in config.repo.iter_mut().filter(|r| !r.is_resolved()) {
        // `parse` keeps no entry with neither `github` nor root, so an
        // unresolved entry has a root; were one to get here anyway,
        // local is the answer that asks nothing of the network.
        let Some(root) = entry.root_path() else {
            entry.resolve(None);
            continue;
        };
        match perch_git::remotes(git, &root).await {
            Ok(remotes) => {
                let resolved =
                    perch_git::forge_remote_with(&remotes, |url| remote_key(&registry, url))
                        .map(|(_, key)| key);
                entry.resolve(resolved);
            }
            Err(e) => {
                warnings.push(format!(
                    "config.toml: {} could not be read ({e}); {} is taken as a local repository",
                    root.display(),
                    entry.display_name()
                ));
                entry.resolve(None);
            }
        }
    }
    config.drop_repeated_identities(warnings);
}

/// Identify a checkout remote using the configured forge endpoints.
pub fn remote_key(registry: &ForgeRegistry, url: &str) -> Option<RepoKey> {
    registry
        .parse_remote_url(url)
        .map(|(_, key)| key)
        .or_else(|| {
            // Unconfigured public hosts remain recognizable before API sign-in.
            let key =
                perch_git::repo_key_from_remote(url, perch_forge::web::UNCONFIGURED_PUBLIC_HOSTS)?;
            registry.for_repo(&key).is_none().then_some(key)
        })
}

/// A repository Add request, interpreted on the engine that owns the checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoSource {
    /// A folder on the engine's machine, as typed: `/srv/widgets`,
    /// `~/code/widgets`.
    Path(String),
    /// The repository to clone and an optional explicit account selection.
    Remote(RepoKey, Option<ForgeId>),
}

/// Parse a path or public forge repository with the built-in configuration.
#[cfg(test)]
pub fn repo_source(typed: &str) -> Result<RepoSource, String> {
    repo_source_for(
        typed,
        &Config::default(),
        &ForgeRegistry::new(),
        &perch_forges::default_drivers(),
    )
}

/// Match web routes against the configured endpoint metadata, which is
/// available even while an account is signed out. Only that repo's owning
/// account can claim a URL; a broader mount must not reinterpret it.
fn configured_repository(
    typed: &str,
    config: &Config,
    providers: &[perch_core::ForgeConfig],
) -> Result<Option<RepoKey>, String> {
    let explicit_http = typed
        .split_once("://")
        .is_some_and(|(s, _)| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"));
    let web = perch_forge::web::repository_url(typed);
    if explicit_http && web.is_none() {
        return Err("Invalid repository URL; use a configured web host without a password".into());
    }
    let mut matches = Vec::new();
    for provider in providers {
        let Some(endpoint) = perch_forge::GitRemoteUrls::new(
            &provider.connection.host,
            provider.connection.web_base_path.as_deref(),
            provider.connection.ssh_user.as_deref(),
            provider.connection.ssh_port,
        ) else {
            continue;
        };
        if let Some(url) = &web {
            if let Some(path) = endpoint.web_path(url) {
                matches.push((
                    path.len(),
                    provider,
                    perch_forge::web::repository(&endpoint, provider.connection.kind, url),
                ));
            }
        } else if let Some(key) = endpoint.parse_remote_url(typed, "") {
            matches.push((0, provider, Some(key)));
        }
    }
    let shortest = matches.iter().map(|(len, _, _)| *len).min();
    let mut keys = matches
        .into_iter()
        .filter(|(len, _, _)| Some(*len) == shortest)
        .filter_map(|(_, provider, key)| {
            key.filter(|key| {
                config
                    .forge_for_repo(key)
                    .is_some_and(|owner| owner.id == provider.id)
            })
        });
    if let Some(key) = keys.next() {
        if keys.any(|other| other != key) {
            return Err(
                "This remote matches multiple configured repositories; specify account:path".into(),
            );
        }
        return Ok(Some(key));
    }
    if explicit_http || (web.is_some() && shortest.is_some()) {
        Err("Enter the repository or HTTPS clone URL on its configured forge, or specify account:path".into())
    } else {
        Ok(None)
    }
}

fn host_specs(
    providers: &[perch_core::ForgeConfig],
    drivers: &ForgeDriverRegistry,
) -> Vec<HostSpec> {
    let mut specs = Vec::new();
    for provider in providers {
        // Nested paths follow the forge kind's URL dialect, the same source
        // as a built forge's `NESTED_REPO_PATHS` bit.
        let allows_nested = drivers.allows_nested_repo_paths(provider.connection.kind);
        let host = &provider.connection.host;
        if let Some(existing) = specs
            .iter_mut()
            .find(|s: &&mut HostSpec| s.host.eq_ignore_ascii_case(host))
        {
            existing.allows_nested_paths |= allows_nested;
        } else {
            specs.push(HostSpec::new(host.clone(), allows_nested));
        }
    }
    specs
}

pub fn repo_source_for(
    typed: &str,
    config: &Config,
    registry: &ForgeRegistry,
    drivers: &ForgeDriverRegistry,
) -> Result<RepoSource, String> {
    let typed = typed.trim();
    if typed.starts_with('/') || typed == "~" || typed.starts_with("~/") {
        return Ok(RepoSource::Path(typed.to_string()));
    }
    let providers = config.resolved_forges();
    let hosts = host_specs(&providers, drivers);
    // A port in a configured web authority looks like an scp path.
    // Try host-aware user input before interpreting remote URLs.
    let qualified = parse_user_repo_input(typed, &hosts).ok();
    let explicit = if qualified.is_some() || typed.contains("://") {
        None
    } else {
        typed
            .split_once(':')
            .or_else(|| typed.split_once('/').filter(|(_, path)| path.contains('/')))
            .and_then(|(id, path)| {
                providers
                    .iter()
                    .find(|provider| provider.id.as_str().eq_ignore_ascii_case(id))
                    .map(|provider| (provider, path))
            })
    };
    let (key, provider, id) = if let Some((provider, path)) = explicit {
        (
            RepoKey::new(&provider.connection.host, path).map_err(|e| e.to_string())?,
            provider.clone(),
            Some(provider.id.clone()),
        )
    } else {
        let key = configured_repository(typed, config, &providers)?
            .or(qualified)
            .or_else(|| remote_key(registry, typed))
            .ok_or("Enter a configured repository URL, forge:path, owner/name, or a path starting with / or ~/")?;
        let provider = config
            .forge_for_repo(&key)
            .ok_or_else(|| format!("No forge configured for {key}"))?;
        (key, provider, None)
    };
    drivers.validate_repo_source(provider.connection.kind, &key)?;
    // Cloned to its name under clone_root, a dot-prefixed repository could
    // occupy a configuration directory such as .ssh or .cargo.
    if key.leaf_name().starts_with('.') {
        return Err(format!(
            "Perch won't clone {}: its name starts with a dot, and it would go where a folder of settings does. Clone it yourself and add it by its path.",
            key.path()
        ));
    }
    Ok(RepoSource::Remote(key, id))
}

/// `Config::load()` with every entry resolved, for a caller already on a
/// runtime.
pub async fn load_resolved_async(drivers: &ForgeDriverRegistry) -> Config {
    load_resolved_loaded_async(drivers).await.config
}

/// `Config::load_loaded()` with every entry resolved, preserving load and
/// resolution warnings for callers such as `--scan`.
pub async fn load_resolved_loaded_async(drivers: &ForgeDriverRegistry) -> perch_core::LoadedConfig {
    let mut loaded = Config::load_loaded_with(drivers);
    resolve(
        &mut loaded.config,
        &mut loaded.warnings,
        &Git::new(None),
        drivers,
    )
    .await;
    loaded
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use perch_core::RepoConfig;

    use super::*;

    #[test]
    fn built_in_repository_sources_accept_public_forges_and_local_paths() {
        let named = |typed: &str| match repo_source(typed) {
            Ok(RepoSource::Remote(id, _)) => id.display_name().to_owned(),
            other => panic!("{typed}: {other:?}"),
        };
        for typed in [
            "acme/widgets",
            " acme/widgets ",
            "github.com/acme/widgets",
            "https://github.com/acme/widgets",
            "https://github.com/acme/widgets.git",
            "git@github.com:acme/widgets.git",
        ] {
            assert_eq!(named(typed), "acme/widgets");
        }
        assert_eq!(named("a-b/c.d_e"), "a-b/c.d_e");
        for typed in [
            "gitlab.com/group/sub/repo",
            "https://gitlab.com/group/sub/repo",
            "git@gitlab.com:group/sub/repo.git",
        ] {
            assert_eq!(named(typed), "gitlab.com/group/sub/repo");
        }
        for typed in ["/srv/widgets", "~/code/widgets", "~"] {
            assert_eq!(repo_source(typed), Ok(RepoSource::Path(typed.to_string())));
        }
        for typed in [
            "",
            "widgets",
            "acme/widgets/extra",
            "acme/..",
            "acme/.ssh",
            "acme/.github",
            "https://github.com/acme/.cargo.git",
            "-x/widgets",
            "acme/wid gets",
            "acme/$(id)",
            "~code/widgets",
            "~alice",
            "https://unknown.example/acme/widgets",
            "code/perch;rm",
        ] {
            assert!(repo_source(typed).is_err(), "{typed}");
        }
    }

    #[test]
    fn nested_public_gitlab_remotes_resolve_before_an_adapter_is_available() {
        let registry = ForgeRegistry::new();
        let key = RepoKey::new(perch_core::GITLAB_COM, "group/sub/repo").unwrap();
        for url in [
            "https://gitlab.com/group/sub/repo.git",
            "ssh://git@gitlab.com/group/sub/repo.git",
            "git@gitlab.com:group/sub/repo.git",
        ] {
            assert_eq!(remote_key(&registry, url).as_ref(), Some(&key));
        }
    }

    #[test]
    fn a_disconnected_owners_account_keeps_its_public_git_remote_identity() {
        let config = Config::parse(
            r#"
[forge.providers.personal]
kind = "github"
host = "github.com"
default = true
[forge.providers.personal.auth]
token_env = ["PERSONAL_TOKEN"]
[forge.providers.work]
kind = "github"
host = "github.com"
owners = ["acme"]
"#,
        )
        .unwrap();
        let drivers = perch_forges::default_drivers();
        let (registry, summaries) = crate::forges::build_registry(&config, &drivers);
        let key = RepoKey::github("acme/widget").unwrap();
        assert!(registry.by_host("github.com").is_some());
        let work = registry.for_repo(&key).unwrap();
        assert!(registry.verified_login(work.id()).is_none());
        assert!(summaries.iter().any(|s| {
            s.id == *work.id() && s.auth_status == perch_forge::ForgeAuthStatus::Unconfigured
        }));
        assert_eq!(
            remote_key(&registry, "https://github.com/acme/widget.git"),
            Some(key)
        );
    }

    #[test]
    fn named_accounts_and_mounted_gitlab_urls_resolve_to_one_project() {
        let config = Config::parse(
            r#"
[forge.providers.work]
kind = "gitlab"
host = "gitlab.local:9443"
web_base_path = "/dev"
default = true
[forge.providers.personal]
kind = "gitlab"
host = "gitlab.local:9443"
web_base_path = "/dev"
"#,
        )
        .unwrap();
        let drivers = perch_forges::default_drivers();
        let (registry, _) = crate::forges::build_registry(&config, &drivers);
        let key = RepoKey::new("gitlab.local:9443", "team/sub/project").unwrap();
        for text in [
            "https://gitlab.local:9443/dev/team/sub/project.git",
            "gitlab.local:9443/team/sub/project",
            "gitlab.local:9443/dev/team/sub/project",
        ] {
            assert_eq!(
                repo_source_for(text, &config, &registry, &drivers),
                Ok(RepoSource::Remote(key.clone(), None))
            );
        }
        assert_eq!(
            repo_source_for("personal:team/sub/project", &config, &registry, &drivers),
            Ok(RepoSource::Remote(
                key,
                Some(ForgeId::new("personal").unwrap())
            ))
        );
        assert_eq!(
            repo_source_for(
                "ssh://git@gitlab.local/team/sub/project.git",
                &config,
                &ForgeRegistry::new(),
                &drivers,
            ),
            Ok(RepoSource::Remote(
                RepoKey::new("gitlab.local:9443", "team/sub/project").unwrap(),
                None
            ))
        );
        assert!(repo_source_for(
            "https://gitlab.local:9443/other/team/sub/project",
            &config,
            &registry,
            &drivers,
        )
        .is_err());
    }

    #[test]
    fn add_accepts_web_clone_and_account_forms_for_each_dialect() {
        let cfg = Config::parse(
            r#"
            [forge.providers.ghe]
            kind="github"
            host="enterprise.test"
            web_base_path="/ghe"
            [forge.providers.lab]
            kind="gitlab"
            host="example.test:8443"
            web_base_path="/lab"
            [forge.providers.cloud_lab]
            kind="gitlab"
            host="gitlab.com"
            [forge.providers.cloud]
            kind="bitbucket_cloud"
            host="bitbucket.org"
            [forge.providers.dc]
            kind="bitbucket_data_center"
            host="bit.example:7990"
            web_base_path="/bitbucket"
        "#,
        )
        .unwrap();
        let drivers = perch_forges::default_drivers();
        let (registry, _) = crate::forges::build_registry(&cfg, &drivers);
        for (input, identity, account) in [
            (
                "https://ENTERPRISE.test:443/ghe/Team/Repo/",
                "enterprise.test/Team/Repo",
                None,
            ),
            (
                "https://example.test:08443/lab/Team/Sub/Pr%6Fject",
                "example.test:8443/Team/Sub/Project",
                None,
            ),
            (
                "https://jdoe@bitbucket.org/Workspace/Repo.git",
                "bitbucket.org/Workspace/Repo",
                None,
            ),
            (
                "bit.example:7990/bitbucket/projects/PROJ/repos/R/browse?at=release",
                "bit.example:7990/PROJ/R",
                None,
            ),
            (
                "https://bit.example:7990/bitbucket/scm/PROJ/R.git",
                "bit.example:7990/PROJ/R",
                None,
            ),
            ("dc:PROJ/R", "bit.example:7990/PROJ/R", Some("dc")),
            (
                "lab/Team/Sub/Project",
                "example.test:8443/Team/Sub/Project",
                Some("lab"),
            ),
        ] {
            assert_eq!(
                repo_source_for(input, &cfg, &registry, &drivers),
                Ok(RepoSource::Remote(
                    RepoKey::parse_canonical(identity).unwrap(),
                    account.map(|a| ForgeId::new(a).unwrap())
                )),
                "{input}"
            );
        }
        for input in [
            "https://example.test:8443/lab/Team/Sub/Project/-/issues/12",
            "example.test:8443/lab/Team/Sub/Project/-/issues/12",
            "example.test:8443/lab/Team/Sub/Project/issues/12",
            "example.test:8443/Team/Sub/Project/-/merge_requests/5",
            "example.test:8443/Team/Sub/Project/issues/12",
            "gitlab.com/team/project/-/merge_requests/5",
            "gitlab.com/team/project/issues/12",
            "lab:Team/Project/-/issues/12",
            "lab:Team/Project/merge_requests/5",
            "lab/Team/Project/-/tree/main",
            "https://bit.example:7990/bitbucket/projects/P/repos/R/pull-requests/7",
            "https://user:secret@bitbucket.org/Workspace/Repo",
            "https://secret@github.com/-invalid/Repo",
            "ftp://user:secret@bitbucket.org/Workspace/Repo",
            "dc:one/two/three",
        ] {
            let error = repo_source_for(input, &cfg, &registry, &drivers).unwrap_err();
            assert!(!error.contains("secret"), "URL password was echoed");
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            // Not the developer's own config: a `commit.gpgsign` there asks for
            // a passphrase, and fails the commit when none is given.
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A repository on `main` with one commit, and no remote unless the
    /// test adds one. Nothing here fetches: a remote is config the scan
    /// reads back as text.
    fn init_repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("one.txt"), "one\n").unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-q", "-m", "one"]);
    }

    /// Built field by field: the entry's identity is a private field, so
    /// the struct cannot be spelled out from here.
    fn roots_only(root: &Path) -> RepoConfig {
        let mut repo = RepoConfig::default();
        repo.root = Some(root.to_string_lossy().into_owned());
        repo
    }

    fn github(slug: &str) -> RepoConfig {
        let mut repo = RepoConfig::default();
        repo.github = Some(slug.to_string());
        repo
    }

    #[tokio::test]
    async fn a_root_with_no_remote_is_local_and_one_with_a_github_remote_is_that_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let plain = tmp.path().join("notes");
        init_repo(&plain);
        let forked = tmp.path().join("fork");
        init_repo(&forked);
        git(
            &forked,
            &["remote", "add", "origin", "git@github.com:me/fork.git"],
        );
        git(
            &forked,
            &[
                "remote",
                "add",
                "upstream",
                "https://github.com/them/project.git",
            ],
        );

        let mut config = Config::default();
        let mut warnings = Vec::new();
        let drivers = perch_forges::default_drivers();
        config.repo = vec![roots_only(&plain), roots_only(&forked)];
        resolve(&mut config, &mut warnings, &Git::new(None), &drivers).await;

        let local_notes = RepoKey::local("notes").unwrap();
        let them_project = RepoKey::github("them/project").unwrap();
        assert_eq!(config.declared(), [local_notes, them_project.clone()]);
        assert!(config.is_declared(&RepoKey::local("NOTES").unwrap()));
        assert_eq!(
            config.display_name(&them_project),
            "fork",
            "the name is still the root's, as it was before the scan"
        );
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[tokio::test]
    async fn a_gitlab_checkout_resolves_without_configuring_an_account() {
        let tmp = tempfile::tempdir().unwrap();
        init_repo(tmp.path());
        git(
            tmp.path(),
            &[
                "remote",
                "add",
                "origin",
                "git@gitlab.com:group/sub/repo.git",
            ],
        );
        let mut config = Config {
            repo: vec![roots_only(tmp.path())],
            ..Default::default()
        };
        let mut warnings = Vec::new();
        resolve(
            &mut config,
            &mut warnings,
            &Git::new(None),
            &perch_forges::default_drivers(),
        )
        .await;
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            config.declared(),
            [RepoKey::new("gitlab.com", "group/sub/repo").unwrap()]
        );
    }

    #[tokio::test]
    async fn a_root_that_cannot_be_read_is_a_warning_and_the_entry_stays_as_local() {
        let tmp = tempfile::tempdir().unwrap();
        let not_git = tmp.path().join("plain-dir");
        std::fs::create_dir_all(&not_git).unwrap();

        let mut config = Config::default();
        let mut warnings = Vec::new();
        let drivers = perch_forges::default_drivers();
        config.repo = vec![roots_only(&not_git)];
        resolve(&mut config, &mut warnings, &Git::new(None), &drivers).await;

        assert_eq!(
            config.declared(),
            [RepoKey::local("plain-dir").unwrap()],
            "still there, so the sidebar can name it"
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let warning = &warnings[0];
        assert!(warning.starts_with("config.toml: "), "{warning}");
        assert!(warning.contains("plain-dir"), "names the root: {warning}");
        assert!(warning.contains("local"), "{warning}");
    }

    #[tokio::test]
    async fn a_root_with_a_github_remote_but_no_base_is_still_that_repository() {
        // `git init -b develop` with a remote added and never fetched: no
        // remote HEAD, no `base` in config, and neither main nor master.
        // The scan will say so every time it runs; the identity is the
        // remote's regardless, so its rows do not move when `base` is
        // added.
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("widgets");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "develop"]);
        git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/acme/widgets.git",
            ],
        );

        let mut config = Config::default();
        let mut warnings = Vec::new();
        let drivers = perch_forges::default_drivers();
        config.repo = vec![roots_only(&repo)];
        resolve(&mut config, &mut warnings, &Git::new(None), &drivers).await;

        assert_eq!(
            config.declared(),
            [RepoKey::github("acme/widgets").unwrap()]
        );
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[tokio::test]
    async fn a_root_only_entry_that_turns_out_to_be_a_declared_repository_is_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let clone = tmp.path().join("project");
        init_repo(&clone);
        git(
            &clone,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/them/project.git",
            ],
        );

        let mut config = Config::default();
        let mut warnings = Vec::new();
        let drivers = perch_forges::default_drivers();
        config.repo = vec![github("them/project"), roots_only(&clone)];
        resolve(&mut config, &mut warnings, &Git::new(None), &drivers).await;

        assert_eq!(
            config.declared(),
            [RepoKey::github("them/project").unwrap()]
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("already declares"), "{}", warnings[0]);
    }
}
