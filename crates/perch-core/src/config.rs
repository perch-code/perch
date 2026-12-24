//! Config file and on-disk paths.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::credentials::Credentials;
use crate::id::{
    parse_user_repo_input, ForgeId, ForgeKind, GitProtocol, HostSpec, RepoKey, GITHUB_COM,
    GITLAB_COM,
};
use crate::WriteOnlyToken;

/// Validation rules supplied by the active forge drivers without requiring
/// `perch-core` to depend on driver crates.
pub trait ForgeValidationRules: Sync {
    fn validate_auth(&self, kind: ForgeKind, auth: &ForgeAuthConfig) -> Result<(), String>;
    fn validate_repo_path(&self, kind: ForgeKind, path: &str) -> bool;
}

/// Built-in forge validation rules used when the caller does not inject drivers.
#[derive(Debug, Default, Clone, Copy)]
pub struct BuiltinForgeValidationRules;

impl ForgeValidationRules for BuiltinForgeValidationRules {
    fn validate_auth(&self, kind: ForgeKind, auth: &ForgeAuthConfig) -> Result<(), String> {
        auth.validate(kind)
    }

    fn validate_repo_path(&self, kind: ForgeKind, path: &str) -> bool {
        match kind {
            ForgeKind::GitHub => is_full_name(path),
            ForgeKind::Local => RepoKey::local(path).is_ok(),
            _ => is_repo_path(path),
        }
    }
}

/// A parsed, validated runtime config alongside all warnings emitted during load.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedConfig {
    pub config: Config,
    pub warnings: Vec<String>,
}

fn fmt_redacted_env(
    env: &BTreeMap<String, String>,
    f: &mut std::fmt::Formatter<'_>,
) -> std::fmt::Result {
    let mut map = f.debug_map();
    for key in env.keys() {
        map.entry(key, &"[redacted]");
    }
    map.finish()
}

struct RedactedEnvCommands<'a>(&'a BTreeMap<String, Vec<String>>);

impl std::fmt::Debug for RedactedEnvCommands<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut map = f.debug_map();
        for (key, argv) in self.0 {
            if argv.is_empty() {
                map.entry(key, &(&[] as &[&str]));
            } else {
                map.entry(key, &"[redacted]");
            }
        }
        map.finish()
    }
}

struct RedactedCommand<'a>(&'a [String]);

impl std::fmt::Debug for RedactedCommand<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.is_empty() {
            f.debug_list().finish()
        } else {
            f.debug_list().entry(&"[redacted]").finish()
        }
    }
}

/// Raw TOML file schema for `config.toml` (`Deserialize`-only, zero derived state).
#[derive(Clone, Deserialize)]
pub struct RawConfig {
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default = "default_poll_secs")]
    pub poll_interval_secs: u64,
    #[serde(default)]
    pub agent: RawAgentConfig,
    #[serde(default)]
    pub github_host: Option<String>,
    #[serde(default)]
    pub forge: RawForgeSection,
    #[serde(default)]
    pub clone_root: Option<String>,
    #[serde(default)]
    pub worktrees_dir: Option<String>,
    #[serde(default)]
    pub repo: Vec<RawRepoConfig>,
    #[serde(default)]
    pub knowledge: Vec<RawKnowledgeSource>,
    #[serde(default)]
    pub work: WorkDefaults,
    #[serde(default)]
    pub prompts: PromptsConfig,
    #[serde(default)]
    pub lsp: LspConfig,
    #[serde(default)]
    pub display: DisplayConfig,
    #[serde(default)]
    pub ui: UiConfig,
    #[serde(default)]
    pub voice: VoiceConfig,
    #[serde(default)]
    pub keybindings: BTreeMap<String, toml::Value>,
    #[serde(default)]
    pub remote: RemoteConfig,
    /// Legacy `[[project]]` table detected so `validate` can refuse the file explicitly.
    #[serde(default)]
    project: Vec<toml::Value>,
}

impl Default for RawConfig {
    fn default() -> Self {
        Self {
            token: None,
            poll_interval_secs: default_poll_secs(),
            agent: RawAgentConfig::default(),
            github_host: None,
            forge: RawForgeSection::default(),
            clone_root: None,
            worktrees_dir: None,
            repo: Vec::new(),
            knowledge: Vec::new(),
            work: WorkDefaults::default(),
            prompts: PromptsConfig::default(),
            lsp: LspConfig::default(),
            display: DisplayConfig::default(),
            ui: UiConfig::default(),
            voice: VoiceConfig::default(),
            keybindings: BTreeMap::new(),
            remote: RemoteConfig::default(),
            project: Vec::new(),
        }
    }
}

impl std::fmt::Debug for RawConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawConfig")
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .field("poll_interval_secs", &self.poll_interval_secs)
            .field("agent", &self.agent)
            .field("github_host", &self.github_host)
            .field("forge", &self.forge)
            .field("clone_root", &self.clone_root)
            .field("worktrees_dir", &self.worktrees_dir)
            .field("repo", &self.repo)
            .field("knowledge", &self.knowledge)
            .field("work", &self.work)
            .field("prompts", &self.prompts)
            .field("lsp", &self.lsp)
            .field("display", &self.display)
            .field("ui", &self.ui)
            .field("voice", &self.voice)
            .field("keybindings", &self.keybindings)
            .field("remote", &self.remote)
            .finish()
    }
}

/// Validated runtime configuration owned by the engine (never sent directly over the wire).
#[derive(Clone, PartialEq)]
pub struct Config {
    /// Last-resort token, used only when env vars and `gh` come up empty.
    pub token: Option<String>,
    /// Floor for the poll interval. `X-Poll-Interval` may raise it, never lower it.
    pub poll_interval_secs: u64,
    pub agent: AgentConfig,
    /// A GitHub Enterprise host whose remotes count as GitHub, beside
    /// github.com.
    pub github_host: Option<String>,
    /// `[forge]` and `[forge.providers.<id>]` entries: configured source forges
    /// (GitHub, GitHub Enterprise, GitLab, Bitbucket Cloud/Data Center),
    /// symmetric with `[agent.providers.<id>]`. The public GitHub and GitLab
    /// accounts and the legacy `github_host` are synthesized when undeclared.
    pub forge: ForgeSection,
    /// The folder a repository added by its name is cloned into, where
    /// the engine is: the home directory with none.
    pub clone_root: Option<String>,
    /// Base directory for Perch's branch worktrees, on the engine's machine.
    pub worktrees_dir: Option<String>,
    /// `[[repo]]` entries: the repositories Perch knows about.
    pub repo: Vec<RepoConfig>,
    /// `[[knowledge]]` entries: external directories to share with agent runs.
    pub knowledge: Vec<KnowledgeSource>,
    /// `[work]`: how new work is set up in every repository.
    pub work: WorkDefaults,
    /// `[prompts]`: optional prompt customizations. Ask, Work, and Code Review
    /// are appended as user preferences; summary and draft prompts replace
    /// the editorial body while Perch keeps its read-only, untrusted-data,
    /// and output-format boundaries.
    pub prompts: PromptsConfig,
    /// `[lsp]`: the language servers Perch runs.
    pub lsp: LspConfig,
    /// `[display]`: how big Perch draws. Read when Perch starts; a change
    /// made while it runs waits for a restart.
    pub display: DisplayConfig,
    /// `[ui]`: how the window looks.
    pub ui: UiConfig,
    /// `[voice]`: dictation on the machine running the desktop app.
    pub voice: VoiceConfig,
    /// `[keybindings]`: an action's id to the keys that run it, a string or
    /// a list of strings, `""` or `[]` for none. Kept as raw values and read
    /// by the app, which knows the actions and how keys are written, so one
    /// bad entry is a warning there rather than a refused file here.
    pub keybindings: BTreeMap<String, toml::Value>,
    /// `[remote]`: the engine on another machine the app connects to. The
    /// client reads this and the other client tables from the machine
    /// the window is on, whatever the engine.
    pub remote: RemoteConfig,
}

/// Wire-safe `[forge]` section carried by [`ClientConfig`].
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct ClientForgeSection {
    #[serde(default)]
    pub providers: BTreeMap<String, ForgeProviderConfig>,
    /// Accounts for which Settings can offer CLI sign-in. Resolve this before
    /// redacting credentials, so a private account never appears to use the CLI.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub cli_sign_in_accounts: BTreeSet<ForgeId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub saved_token_accounts: BTreeSet<ForgeId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub config_token_accounts: BTreeSet<ForgeId>,
}

/// Redacted, settings-safe configuration snapshot sent over the wire to windows.
///
/// Omits `Config.token`, `ForgeAuthConfig.token`, and `agent.*.{env,env_commands,providers}`
/// from wire transport. `ForgeAuthConfig.token_command` and
/// `ForgeAccessConfig.{header_command,headers_json_command}` are intentionally retained
/// because the Settings UI edits them (diagnostic feedback exports continue redacting them).
#[derive(Debug, Clone, PartialEq, serde::Serialize, Deserialize)]
pub struct ClientConfig {
    #[serde(default = "default_poll_secs")]
    pub poll_interval_secs: u64,
    #[serde(default)]
    pub agent: AgentConfig,
    #[serde(default)]
    pub github_host: Option<String>,
    #[serde(default)]
    pub forge: ClientForgeSection,
    #[serde(default)]
    pub clone_root: Option<String>,
    #[serde(default)]
    pub worktrees_dir: Option<String>,
    #[serde(default)]
    pub repo: Vec<RepoConfig>,
    #[serde(default)]
    pub knowledge: Vec<KnowledgeSource>,
    #[serde(default)]
    pub work: WorkDefaults,
    #[serde(default)]
    pub prompts: PromptsConfig,
    #[serde(default)]
    pub lsp: LspConfig,
    #[serde(default)]
    pub display: DisplayConfig,
    #[serde(default)]
    pub ui: UiConfig,
    #[serde(default)]
    pub voice: VoiceConfig,
    #[serde(default)]
    pub keybindings: BTreeMap<String, toml::Value>,
    #[serde(default)]
    pub remote: RemoteConfig,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Config::fallback().to_client_config()
    }
}

impl ClientConfig {
    /// Host specifications derived from the configured forge providers and defaults.
    pub fn host_specs(&self) -> Vec<HostSpec> {
        host_specs_from_providers(&self.forge.providers, self.github_host.as_deref())
    }

    /// Canonical `RepoKey` for a repository entry under this client snapshot.
    pub fn repo_key(&self, entry: &RepoConfig) -> Option<RepoKey> {
        if let Some(key) = entry.identity.clone() {
            return Some(key);
        }
        if let (Some(forge_id), Some(path)) = (&entry.forge, &entry.path) {
            if let Some((_, provider)) = self
                .forge
                .providers
                .iter()
                .find(|(id, _)| id.eq_ignore_ascii_case(forge_id))
            {
                return RepoKey::new(&provider.connection.host, path).ok();
            }
            let host_declared = |id: &str, host: &str| {
                self.forge.providers.iter().any(|(key, p)| {
                    key.eq_ignore_ascii_case(id) || p.connection.host.eq_ignore_ascii_case(host)
                })
            };
            for (id, host) in [("github", GITHUB_COM), ("gitlab", GITLAB_COM)] {
                let legacy_enterprise = self.github_host.as_deref() == Some(host)
                    && host != GITHUB_COM
                    && !host_declared("github-enterprise", host);
                if forge_id.eq_ignore_ascii_case(id)
                    && !host_declared(id, host)
                    && !legacy_enterprise
                {
                    return RepoKey::new(host, path).ok();
                }
            }
            if forge_id.eq_ignore_ascii_case("github-enterprise") {
                if let Some(host) = self
                    .github_host
                    .as_deref()
                    .and_then(|h| RepoKey::normalize_host(h.trim()).ok())
                    .filter(|h| {
                        h != GITHUB_COM
                            && h != crate::id::LOCAL_HOST
                            && !host_declared("github-enterprise", h)
                    })
                {
                    return RepoKey::new(&host, path).ok();
                }
            }
            return None;
        }
        entry
            .github
            .as_deref()
            .and_then(|github| RepoKey::github(github).ok())
    }
}

impl Default for Config {
    fn default() -> Self {
        Self::fallback()
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .field("poll_interval_secs", &self.poll_interval_secs)
            .field("agent", &self.agent)
            .field("github_host", &self.github_host)
            .field("forge", &self.forge)
            .field("clone_root", &self.clone_root)
            .field("worktrees_dir", &self.worktrees_dir)
            .field("repo", &self.repo)
            .field("knowledge", &self.knowledge)
            .field("work", &self.work)
            .field("prompts", &self.prompts)
            .field("lsp", &self.lsp)
            .field("display", &self.display)
            .field("ui", &self.ui)
            .field("voice", &self.voice)
            .field("keybindings", &self.keybindings)
            .field("remote", &self.remote)
            .finish()
    }
}

/// File-schema `[forge]` table (no derived routing state).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawForgeSection {
    #[serde(default)]
    pub default_provider: Option<String>,
    #[serde(default)]
    pub providers: BTreeMap<String, RawForgeProviderConfig>,
}

/// File-schema `[forge.providers.<id>]` table with flat fields so TOML error
/// spans point to the offending key instead of the table header.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawForgeProviderConfig {
    pub kind: ForgeKind,
    pub host: String,
    #[serde(default)]
    pub plain_http: Option<bool>,
    #[serde(default)]
    pub ssh_port: Option<u16>,
    #[serde(default)]
    pub ssh_user: Option<String>,
    #[serde(default)]
    pub web_base_path: Option<String>,
    #[serde(default)]
    pub api_url: Option<String>,
    #[serde(default)]
    pub graphql_url: Option<String>,
    #[serde(default)]
    pub connect_timeout_secs: Option<u64>,
    #[serde(default)]
    pub request_timeout_secs: Option<u64>,
    #[serde(default)]
    pub git_protocol: GitProtocol,
    #[serde(default)]
    pub auth: ForgeAuthConfig,
    #[serde(default)]
    pub access: Option<ForgeAccessConfig>,
    #[serde(default)]
    pub tls: Option<ForgeTlsConfig>,
    #[serde(default)]
    pub owners: Vec<String>,
    #[serde(default)]
    pub default: bool,
}

impl RawForgeProviderConfig {
    fn into_provider(self) -> ForgeProviderConfig {
        ForgeProviderConfig {
            connection: ForgeConnectionConfig {
                kind: self.kind,
                host: self.host,
                plain_http: self.plain_http,
                ssh_port: self.ssh_port,
                ssh_user: self.ssh_user,
                web_base_path: self.web_base_path,
                api_url: self.api_url,
                graphql_url: self.graphql_url,
                connect_timeout_secs: self.connect_timeout_secs,
                request_timeout_secs: self.request_timeout_secs,
                git_protocol: self.git_protocol,
                auth: self.auth,
                access: self.access,
                tls: self.tls,
                ambient_discovery: false,
                login_shell_fallback: false,
            },
            routing: ForgeRouteConfig {
                owners: self.owners,
                default: self.default,
            },
        }
    }
}

/// `[forge]` configuration table, mirroring `[agent]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForgeSection {
    /// Keyed `[forge.providers.<id>]` entries, e.g. `[forge.providers.work-gitlab]`.
    pub providers: BTreeMap<String, ForgeProviderConfig>,
    /// Invalid explicit declarations still reserve their identity and host.
    /// Otherwise skipping one could silently install a different account.
    skipped_providers: Vec<(String, String)>,
    /// Keep credential ownership when sending a config with its static tokens redacted.
    private_auth: BTreeSet<String>,
    /// Secret variable names still belong to a forge even when its declaration is invalid.
    rejected_token_env: BTreeSet<String>,
    /// Inline or saved tokens from skipped providers, retained only for feedback redaction.
    rejected_tokens: Vec<WriteOnlyToken>,
    /// Endpoints, usernames, and TLS paths from skipped providers, retained only for redaction.
    rejected_endpoints: Vec<String>,
    rejected_usernames: Vec<String>,
    rejected_paths: Vec<PathBuf>,
    /// A rejected account still occupies its host and the routes it claimed.
    pub(crate) rejected_routes: BTreeMap<String, RejectedRoutes>,
    /// A cached item or pasted URL can revisit an explicitly declared repo
    /// even after its rejected provider and sidebar entry have been skipped.
    pub(crate) unavailable_repos: BTreeSet<RepoKey>,
}

impl ForgeSection {
    /// Rejected declarations can still be named in diagnostics and cached items.
    pub fn skipped_providers(&self) -> &[(String, String)] {
        &self.skipped_providers
    }

    pub fn unavailable_repositories(&self) -> impl Iterator<Item = &RepoKey> {
        self.unavailable_repos.iter()
    }

    pub fn rejected_tokens(&self) -> &[WriteOnlyToken] {
        &self.rejected_tokens
    }

    pub fn rejected_endpoints(&self) -> &[String] {
        &self.rejected_endpoints
    }

    pub fn rejected_usernames(&self) -> &[String] {
        &self.rejected_usernames
    }

    pub fn rejected_paths(&self) -> &[PathBuf] {
        &self.rejected_paths
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
pub(crate) struct RejectedRoutes {
    pub owners: BTreeSet<String>,
    pub default: bool,
    #[serde(rename = "inherits_public_auth")]
    requests_ambient_auth: bool,
}

/// Transport, endpoint, and credential settings for one forge provider.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct ForgeConnectionConfig {
    /// Which forge protocol this host speaks.
    pub kind: ForgeKind,
    /// Hostname (lowercase), e.g. `"github.com"` or `"gitlab.internal.example"`.
    pub host: String,
    /// Scheme for the web UI and derived API URLs of a self-hosted forge.
    /// When omitted, a same-host HTTP API retains its legacy web scheme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_http: Option<bool>,
    /// Port and login for SSH clone URLs on this host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_user: Option<String>,
    /// Absolute URL path under which the web UI is mounted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_base_path: Option<String>,
    /// Optional explicit REST API base URL; derived from `host` and `kind` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
    /// Optional explicit GraphQL URL; derived from `host` and `kind` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphql_url: Option<String>,
    /// HTTP connection timeout in seconds (default 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout_secs: Option<u64>,
    /// Total timeout in seconds for one API request, including read retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout_secs: Option<u64>,
    /// Git transport preference when cloning or fetching from this forge.
    #[serde(default)]
    pub git_protocol: GitProtocol,
    /// Primary forge authentication (env vars, CLI token command, or fallback token).
    #[serde(default)]
    pub auth: ForgeAuthConfig,
    /// Optional corporate reverse-proxy / zero-trust access header layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<ForgeAccessConfig>,
    /// Optional custom CA bundle or mTLS client certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<ForgeTlsConfig>,
    /// Runtime-only: allow missing/failing token sources to fall through without
    /// failing and avoid caching `Ok(None)` so post-launch sign-ins are picked up.
    #[serde(default, skip)]
    pub ambient_discovery: bool,
    /// Runtime-only: check the interactive login shell for `token_env` variables
    /// as a last resort when env, command, and static token are all empty.
    #[serde(default, skip)]
    pub login_shell_fallback: bool,
}

impl ForgeConnectionConfig {
    fn enable_ambient_discovery(&mut self, legacy_github_token: Option<&str>) {
        let Some(cli) = self.kind.cli_auth() else {
            return;
        };
        self.ambient_discovery = true;
        self.auth.token_command = cli
            .token_command
            .iter()
            .copied()
            .chain([self.host.as_str()])
            .map(str::to_owned)
            .collect();
        if self.host == cli.public_host {
            self.login_shell_fallback = true;
            self.auth.token_env = cli.token_env.map(str::to_owned).into();
            if self.kind == ForgeKind::GitHub {
                self.auth.token = legacy_github_token.map(str::to_owned);
            }
        }
    }

    /// Whether this forge speaks plain HTTP directly to its host.
    pub fn uses_plain_http(&self) -> bool {
        forge_uses_plain_http(
            self.kind,
            &self.host,
            self.plain_http,
            self.api_url.as_deref(),
        )
    }
}

/// Whether a web link may use HTTP for this authority. Public installations
/// always use HTTPS, including when a port is written explicitly.
pub fn permits_http_web_links(host: &str) -> bool {
    RepoKey::normalize_host(host.trim()).is_ok_and(|host| {
        let name = host.split(':').next().unwrap_or_default();
        !matches!(
            name,
            GITHUB_COM | GITLAB_COM | "bitbucket.org" | crate::id::LOCAL_HOST
        )
    })
}

/// Forge types whose self-hosted installations offer a scheme setting.
pub fn allows_plain_http(kind: ForgeKind, host: &str) -> bool {
    matches!(
        kind,
        ForgeKind::GitHub | ForgeKind::GitLab | ForgeKind::BitbucketDataCenter
    ) && permits_http_web_links(host)
}

/// Resolve the same web scheme in the settings editor and the forge adapters.
pub fn forge_uses_plain_http(
    kind: ForgeKind,
    host: &str,
    setting: Option<bool>,
    api_url: Option<&str>,
) -> bool {
    let Ok(host) = RepoKey::normalize_host(host.trim()) else {
        return false;
    };
    if !allows_plain_http(kind, &host) {
        return false;
    }
    if let Some(setting) = setting {
        return setting;
    }
    api_url
        .and_then(|raw| url::Url::parse(raw.trim()).ok())
        .is_some_and(|api| {
            api.scheme() == "http"
                && api.username().is_empty()
                && api.password().is_none()
                && api
                    .host_str()
                    .zip(url::Url::parse(&format!("http://{host}")).ok())
                    .is_some_and(|(name, web)| {
                        Some(name.trim_end_matches('.')) == web.host_str()
                            && api.port_or_known_default() == web.port_or_known_default()
                    })
        })
}

/// Host-level routing claims for one forge provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(default)]
pub struct ForgeRouteConfig {
    /// Top-level owners or groups whose repositories use this account.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owners: Vec<String>,
    /// Use this account for repositories with no explicit or owner route on its host.
    #[serde(default)]
    pub default: bool,
}

/// Configuration for one `[forge.providers.<id>]` table.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct ForgeProviderConfig {
    #[serde(flatten)]
    pub connection: ForgeConnectionConfig,
    #[serde(default, flatten)]
    pub routing: ForgeRouteConfig,
}

/// Resolved forge provider pairing its `[forge.providers.<id>]` key with its settings.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct ForgeConfig {
    /// Stable identifier referenced by `[[repo]] forge = "..."`, e.g. `"work-gitlab"`.
    pub id: ForgeId,
    #[serde(flatten)]
    pub connection: ForgeConnectionConfig,
    #[serde(default, flatten)]
    pub routing: ForgeRouteConfig,
}

#[derive(Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct ForgeAuthConfig {
    /// Bitbucket Cloud API email (or app-password account), selecting HTTP Basic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basic_username: Option<String>,
    /// Ordered environment variable names to check for a token.
    #[serde(default)]
    pub token_env: Vec<String>,
    /// Non-interactive command whose stdout is the forge token (e.g. `["glab", "config", "get", "token"]`).
    #[serde(default)]
    pub token_command: Vec<String>,
    /// From the engine's credentials.toml only. Never accepted in config.toml or sent to clients.
    #[serde(skip)]
    pub saved_token: Option<WriteOnlyToken>,
    /// Last-resort static token; read from config, never serialized over the wire.
    #[serde(default, skip_serializing)]
    pub token: Option<String>,
}

impl ForgeConfig {
    fn builtin(id: &str, kind: ForgeKind, host: &str, github_token: Option<&str>) -> Self {
        let mut provider = Self {
            id: ForgeId::new(id).expect("valid built-in provider id"),
            connection: ForgeConnectionConfig {
                kind,
                host: host.to_owned(),
                plain_http: None,
                ssh_port: None,
                ssh_user: None,
                web_base_path: None,
                api_url: None,
                graphql_url: None,
                connect_timeout_secs: None,
                request_timeout_secs: None,
                git_protocol: GitProtocol::Https,
                auth: ForgeAuthConfig::default(),
                access: None,
                tls: None,
                ambient_discovery: false,
                login_shell_fallback: false,
            },
            routing: ForgeRouteConfig::default(),
        };
        provider.connection.enable_ambient_discovery(github_token);
        provider
    }
}

/// Validate URL routing components at configuration and adapter construction boundaries.
pub fn validate_forge_paths(
    web_base_path: Option<&str>,
    ssh_user: Option<&str>,
    ssh_port: Option<u16>,
) -> Result<(), String> {
    if ssh_port == Some(0) {
        return Err("ssh_port must be between 1 and 65535".into());
    }
    if let Some(user) = ssh_user {
        if user.is_empty()
            || user.starts_with('-')
            || !user
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        {
            return Err("invalid ssh_user".into());
        }
    }
    if let Some(path) = web_base_path {
        let trimmed = path.trim_end_matches('/');
        if !path.starts_with('/')
            || path.contains("//")
            || trimmed.split('/').skip(1).any(|segment| {
                matches!(segment, "." | "..")
                    || !segment
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._~-".contains(&c))
            })
        {
            return Err("web_base_path must be an absolute URL path with clean segments".into());
        }
    }
    Ok(())
}

impl ForgeProviderConfig {
    fn requests_ambient_auth(&self) -> bool {
        self.connection.auth == ForgeAuthConfig::default()
            && self.connection.kind.cli_auth().is_some_and(|cli| {
                RepoKey::normalize_host(self.connection.host.trim())
                    .is_ok_and(|host| cli.discovers_host(&host))
            })
    }

    fn normalize(&mut self, rules: &dyn ForgeValidationRules) -> Result<(), String> {
        self.connection.host =
            RepoKey::normalize_host(&self.connection.host).map_err(|error| error.to_string())?;
        if (self.connection.host == crate::id::LOCAL_HOST)
            != (self.connection.kind == ForgeKind::Local)
        {
            return Err("the host local is reserved for local repositories".into());
        }
        rules.validate_auth(self.connection.kind, &self.connection.auth)?;
        validate_forge_paths(
            self.connection.web_base_path.as_deref(),
            self.connection.ssh_user.as_deref(),
            self.connection.ssh_port,
        )?;
        self.connection.web_base_path = self
            .connection
            .web_base_path
            .take()
            .map(|p| p.trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty());
        let mut owners = BTreeSet::new();
        for owner in &self.routing.owners {
            if !valid_path_segment(owner) {
                return Err(format!(
                    "owner {owner:?} must be one repository namespace segment"
                ));
            }
            owners.insert(owner.to_ascii_lowercase());
        }
        self.routing.owners = owners.into_iter().collect();
        if let Some(tls) = &mut self.connection.tls {
            for path in [&mut tls.ca_cert, &mut tls.client_cert, &mut tls.client_key]
                .into_iter()
                .flatten()
            {
                if let Ok(suffix) = path.strip_prefix("~") {
                    *path = home_dir().join(suffix);
                }
            }
        }
        Ok(())
    }
}

impl ForgeAuthConfig {
    pub fn validate(&self, kind: ForgeKind) -> Result<(), String> {
        if let Some(name) = &self.basic_username {
            if kind != ForgeKind::BitbucketCloud
                || name.is_empty()
                || name.contains(':')
                || name.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err("auth.basic_username requires a Bitbucket Cloud account without whitespace or colons".into());
            }
        }
        Ok(())
    }
}

impl std::fmt::Debug for ForgeAuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForgeAuthConfig")
            .field("basic_username", &self.basic_username)
            .field("token_env", &self.token_env)
            .field("token_command", &RedactedCommand(&self.token_command))
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct ForgeAccessConfig {
    /// Single header name to attach (paired with `header_command`), e.g. `"cf-access-token"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
    /// Non-interactive command printing the header value to stdout.
    #[serde(default)]
    pub header_command: Vec<String>,
    /// Non-interactive command printing a JSON object of `{ "Header": "value" }` pairs.
    #[serde(default)]
    pub headers_json_command: Vec<String>,
    /// How long to cache the command output before refreshing.
    #[serde(default = "default_access_ttl_secs")]
    pub ttl_secs: u64,
    /// Optional hint shown when the access session expires and needs interactive refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

impl std::fmt::Debug for ForgeAccessConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForgeAccessConfig")
            .field("header_name", &self.header_name)
            .field("header_command", &RedactedCommand(&self.header_command))
            .field(
                "headers_json_command",
                &RedactedCommand(&self.headers_json_command),
            )
            .field("ttl_secs", &self.ttl_secs)
            .field("remediation", &self.remediation)
            .finish()
    }
}

fn default_access_ttl_secs() -> u64 {
    300
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct ForgeTlsConfig {
    /// Path to an additional PEM root CA bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert: Option<PathBuf>,
    /// Path to a PEM client certificate for mTLS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_cert: Option<PathBuf>,
    /// Path to the matching PEM client private key for mTLS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RawKnowledgeSource {
    pub dir: PathBuf,
    #[serde(default)]
    pub repos: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct KnowledgeSource {
    pub dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repos: Option<Vec<RepoKey>>,
}

pub fn validate_knowledge_dir(dir: &Path) -> Result<(), String> {
    let mut parts = dir.components();
    let Some(Component::Normal(first)) = parts.next() else {
        return Err("Enter a relative directory under knowledge/".into());
    };
    if parts.any(|part| !matches!(part, Component::Normal(_)))
        || dir
            .to_string_lossy()
            .contains(|c: char| c == '\\' || c.is_control())
    {
        return Err("Enter a relative directory under knowledge/".into());
    }
    if ["perch", "reviews"]
        .iter()
        .any(|reserved| first.eq_ignore_ascii_case(reserved))
    {
        return Err(format!("{} is reserved by Perch", first.to_string_lossy()));
    }
    Ok(())
}

pub fn validate_knowledge_repos(
    repos: &[String],
    hosts: &[HostSpec],
) -> Result<Vec<RepoKey>, String> {
    repos
        .iter()
        .map(|repo| {
            parse_user_repo_input(repo, hosts).map_err(|err| {
                format!(
                    "Use owner/repo for GitHub, host/group/path for another forge, or local/name for a local repository: {repo:?} ({err})"
                )
            })
        })
        .collect()
}

impl KnowledgeSource {
    pub fn validate(&self) -> Result<(), String> {
        validate_knowledge_dir(&self.dir)
    }

    pub fn applies_to(&self, repo: &RepoKey) -> bool {
        self.repos.as_ref().is_none_or(|repos| repos.contains(repo))
    }
}

/// File-schema `[agent]` table omitting discovery-populated fields (`binary_version`, `efforts`).
#[derive(Clone, Deserialize)]
pub struct RawAgentConfig {
    #[serde(default = "default_binary")]
    pub binary: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub summary_model: Option<String>,
    #[serde(default)]
    pub summary_effort: Option<String>,
    #[serde(default)]
    pub auto_summarize_inbox: bool,
    #[serde(default)]
    pub review_consolidation_model: Option<String>,
    #[serde(default)]
    pub review_consolidation_effort: Option<String>,
    #[serde(default = "default_effort")]
    pub effort: String,
    #[serde(default = "default_models")]
    pub models: Vec<String>,
    #[serde(default = "default_max_concurrent_runs")]
    pub max_concurrent_runs: usize,
    #[serde(default = "default_sandbox")]
    pub sandbox: bool,
    #[serde(default)]
    pub default_provider: Option<String>,
    #[serde(default)]
    pub summary_provider: Option<String>,
    #[serde(default)]
    pub review_consolidation_provider: Option<String>,
    #[serde(default)]
    pub env_passthrough: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_commands: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub codex: RawCodexConfig,
    #[serde(default)]
    pub gemini: RawGeminiConfig,
    #[serde(default)]
    pub opencode: RawOpenCodeConfig,
    #[serde(default)]
    pub providers: BTreeMap<String, AgentProviderConfig>,
}

impl Default for RawAgentConfig {
    fn default() -> Self {
        Self {
            binary: default_binary(),
            model: default_model(),
            summary_model: None,
            summary_effort: None,
            auto_summarize_inbox: false,
            review_consolidation_model: None,
            review_consolidation_effort: None,
            effort: default_effort(),
            models: default_models(),
            max_concurrent_runs: default_max_concurrent_runs(),
            sandbox: default_sandbox(),
            default_provider: None,
            summary_provider: None,
            review_consolidation_provider: None,
            env_passthrough: Vec::new(),
            env: BTreeMap::new(),
            env_commands: BTreeMap::new(),
            codex: RawCodexConfig::default(),
            gemini: RawGeminiConfig::default(),
            opencode: RawOpenCodeConfig::default(),
            providers: BTreeMap::new(),
        }
    }
}

impl std::fmt::Debug for RawAgentConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawAgentConfig")
            .field("binary", &self.binary)
            .field("model", &self.model)
            .field("summary_model", &self.summary_model)
            .field("summary_effort", &self.summary_effort)
            .field("auto_summarize_inbox", &self.auto_summarize_inbox)
            .field(
                "review_consolidation_model",
                &self.review_consolidation_model,
            )
            .field(
                "review_consolidation_effort",
                &self.review_consolidation_effort,
            )
            .field("effort", &self.effort)
            .field("models", &self.models)
            .field("max_concurrent_runs", &self.max_concurrent_runs)
            .field("sandbox", &self.sandbox)
            .field("default_provider", &self.default_provider)
            .field("summary_provider", &self.summary_provider)
            .field(
                "review_consolidation_provider",
                &self.review_consolidation_provider,
            )
            .field("env_passthrough", &self.env_passthrough)
            .field("env", &RedactedEnv(&self.env))
            .field("env_commands", &RedactedEnvCommands(&self.env_commands))
            .field("codex", &self.codex)
            .field("gemini", &self.gemini)
            .field("opencode", &self.opencode)
            .field("providers", &self.providers)
            .finish()
    }
}

impl RawAgentConfig {
    fn into_agent(self) -> AgentConfig {
        AgentConfig {
            binary: self.binary,
            binary_version: None,
            model: self.model,
            summary_model: self.summary_model,
            summary_effort: self.summary_effort,
            auto_summarize_inbox: self.auto_summarize_inbox,
            review_consolidation_model: self.review_consolidation_model,
            review_consolidation_effort: self.review_consolidation_effort,
            effort: self.effort,
            models: self.models,
            max_concurrent_runs: self.max_concurrent_runs,
            sandbox: self.sandbox,
            summary_provider: self.summary_provider,
            review_consolidation_provider: self.review_consolidation_provider,
            env_passthrough: self.env_passthrough,
            env: self.env,
            env_commands: self.env_commands,
            codex: self.codex.into_codex(),
            gemini: self.gemini.into_gemini(),
            opencode: self.opencode.into_opencode(),
            providers: self.providers,
        }
    }
}

struct RedactedEnv<'a>(&'a BTreeMap<String, String>);

impl std::fmt::Debug for RedactedEnv<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt_redacted_env(self.0, f)
    }
}

/// File-schema `[agent.codex]` table omitting `binary_version` and `efforts`.
#[derive(Clone, Deserialize)]
pub struct RawCodexConfig {
    #[serde(default = "default_codex_binary")]
    pub binary: String,
    #[serde(default = "default_effort")]
    pub effort: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default = "default_max_concurrent_runs")]
    pub max_concurrent_runs: usize,
    #[serde(default = "default_sandbox")]
    pub sandbox: bool,
    #[serde(default)]
    pub env_passthrough: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_commands: BTreeMap<String, Vec<String>>,
}

impl Default for RawCodexConfig {
    fn default() -> Self {
        Self {
            binary: default_codex_binary(),
            effort: default_effort(),
            models: Vec::new(),
            max_concurrent_runs: default_max_concurrent_runs(),
            sandbox: default_sandbox(),
            env_passthrough: Vec::new(),
            env: BTreeMap::new(),
            env_commands: BTreeMap::new(),
        }
    }
}

impl std::fmt::Debug for RawCodexConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawCodexConfig")
            .field("binary", &self.binary)
            .field("effort", &self.effort)
            .field("models", &self.models)
            .field("max_concurrent_runs", &self.max_concurrent_runs)
            .field("sandbox", &self.sandbox)
            .field("env_passthrough", &self.env_passthrough)
            .field("env", &RedactedEnv(&self.env))
            .field("env_commands", &RedactedEnvCommands(&self.env_commands))
            .finish()
    }
}

impl RawCodexConfig {
    fn into_codex(self) -> CodexConfig {
        CodexConfig {
            binary: self.binary,
            binary_version: None,
            effort: self.effort,
            models: self.models,
            max_concurrent_runs: self.max_concurrent_runs,
            sandbox: self.sandbox,
            efforts: BTreeMap::new(),
            env_passthrough: self.env_passthrough,
            env: self.env,
            env_commands: self.env_commands,
        }
    }
}

/// File-schema `[agent.gemini]` table omitting `binary_version` and `efforts`.
#[derive(Clone, Deserialize)]
pub struct RawGeminiConfig {
    #[serde(default = "default_gemini_binary")]
    pub binary: String,
    #[serde(default = "default_effort")]
    pub effort: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default = "default_max_concurrent_runs")]
    pub max_concurrent_runs: usize,
    #[serde(default = "default_sandbox")]
    pub sandbox: bool,
    #[serde(default)]
    pub env_passthrough: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_commands: BTreeMap<String, Vec<String>>,
}

impl Default for RawGeminiConfig {
    fn default() -> Self {
        Self {
            binary: default_gemini_binary(),
            effort: default_effort(),
            models: Vec::new(),
            max_concurrent_runs: default_max_concurrent_runs(),
            sandbox: default_sandbox(),
            env_passthrough: Vec::new(),
            env: BTreeMap::new(),
            env_commands: BTreeMap::new(),
        }
    }
}

impl std::fmt::Debug for RawGeminiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawGeminiConfig")
            .field("binary", &self.binary)
            .field("effort", &self.effort)
            .field("models", &self.models)
            .field("max_concurrent_runs", &self.max_concurrent_runs)
            .field("sandbox", &self.sandbox)
            .field("env_passthrough", &self.env_passthrough)
            .field("env", &RedactedEnv(&self.env))
            .field("env_commands", &RedactedEnvCommands(&self.env_commands))
            .finish()
    }
}

impl RawGeminiConfig {
    fn into_gemini(self) -> GeminiConfig {
        GeminiConfig {
            binary: self.binary,
            binary_version: None,
            effort: self.effort,
            models: self.models,
            max_concurrent_runs: self.max_concurrent_runs,
            sandbox: self.sandbox,
            efforts: BTreeMap::new(),
            env_passthrough: self.env_passthrough,
            env: self.env,
            env_commands: self.env_commands,
        }
    }
}

/// File-schema `[agent.opencode]` table omitting `binary_version`.
#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct RawOpenCodeConfig {
    pub binary: String,
    pub effort: String,
    pub models: Vec<String>,
    pub max_concurrent_runs: usize,
    pub respect_user_config: bool,
    pub env_passthrough: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub env_commands: BTreeMap<String, Vec<String>>,
}

impl Default for RawOpenCodeConfig {
    fn default() -> Self {
        Self {
            binary: "opencode".into(),
            effort: default_effort(),
            models: Vec::new(),
            max_concurrent_runs: default_max_concurrent_runs(),
            respect_user_config: false,
            env_passthrough: Vec::new(),
            env: BTreeMap::new(),
            env_commands: BTreeMap::new(),
        }
    }
}

impl std::fmt::Debug for RawOpenCodeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawOpenCodeConfig")
            .field("binary", &self.binary)
            .field("effort", &self.effort)
            .field("models", &self.models)
            .field("max_concurrent_runs", &self.max_concurrent_runs)
            .field("respect_user_config", &self.respect_user_config)
            .field("env_passthrough", &self.env_passthrough)
            .field("env", &RedactedEnv(&self.env))
            .field("env_commands", &RedactedEnvCommands(&self.env_commands))
            .finish()
    }
}

impl RawOpenCodeConfig {
    fn into_opencode(self) -> OpenCodeConfig {
        OpenCodeConfig {
            binary: self.binary,
            binary_version: None,
            effort: self.effort,
            models: self.models,
            max_concurrent_runs: self.max_concurrent_runs,
            respect_user_config: self.respect_user_config,
            env_passthrough: self.env_passthrough,
            env: self.env,
            env_commands: self.env_commands,
        }
    }
}

/// The coding agent a thread's question goes to.
///
/// The top-level keys mean Claude Code, as they did before there was a
/// second backend, so an old file keeps working. Codex lives under
/// `[agent.codex]` and Gemini, through the Antigravity CLI, under
/// `[agent.gemini]`. A model name picks the backend: one listed only under
/// Codex goes to Codex, one listed only under Gemini to Gemini, anything
/// else to Claude Code.
#[derive(Clone, serde::Serialize, Deserialize, PartialEq)]
pub struct AgentConfig {
    /// The Claude Code executable. Found on `PATH` unless a path is given here.
    #[serde(default = "default_binary")]
    pub binary: String,
    /// Filled by startup discovery and copied into durable run provenance.
    #[serde(default)]
    pub binary_version: Option<String>,
    /// What the picker starts on.
    #[serde(default = "default_model")]
    pub model: String,
    /// Model for automatic PR and issue summaries.
    /// Without a provider or model, Auto prefers Astra, then Neon, then Opus.
    /// `Some("off")` disables automatic summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_model: Option<String>,
    /// Effort for automatic summaries (`None` defaults to `medium`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_effort: Option<String>,
    /// Automatically summarize and re-summarize PRs, merge requests, and issues
    /// in the inbox whenever polling detects a new or changed item, even before
    /// opening them. Off by default.
    #[serde(default)]
    pub auto_summarize_inbox: bool,
    /// Model for consolidating and ranking duplicate findings across reviewers.
    /// Without a provider or model, Auto prefers Astra, then Neon, then Opus.
    /// `Some("off")` disables LLM consolidation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_consolidation_model: Option<String>,
    /// Effort for review consolidation (`None` defaults to `medium`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_consolidation_effort: Option<String>,
    /// Claude Code's default effort: `low`, `medium`, `high`, `xhigh`, `max` or `ultra`.
    #[serde(default = "default_effort")]
    pub effort: String,
    /// The Claude Code models the picker offers.
    #[serde(default = "default_models")]
    pub models: Vec<String>,
    /// Maximum top-level Claude Code processes. Additional runs wait in
    /// the durable FIFO queue; native subagents remain part of their parent.
    #[serde(default = "default_max_concurrent_runs")]
    pub max_concurrent_runs: usize,
    /// Whether Claude Code's shell runs in its sandbox (bubblewrap and
    /// socat on Linux, Seatbelt on macOS). On unless the file says `false`,
    /// for a machine that is itself the boundary, such as a throwaway VM or
    /// container. Off, read-only runs keep their git commands without that
    /// backstop, and every command a Work run wants is a request.
    #[serde(default = "default_sandbox")]
    pub sandbox: bool,
    /// CLI for automatic PR and issue summaries. When unset, discover the backend by model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_provider: Option<String>,
    /// CLI for post-review finding consolidation and ranking. When unset, discover the backend by model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_consolidation_provider: Option<String>,
    /// Environment variable names explicitly allowed through `scrub_env` for
    /// Claude Code (for example corporate AI gateway tokens). Forge tokens
    /// (`GITHUB_TOKEN`, `GH_TOKEN`, `GITLAB_TOKEN`, `GITLAB_ACCESS_TOKEN`, `PERCH_GIT_TOKEN`) remain
    /// unconditionally scrubbed.
    #[serde(default)]
    pub env_passthrough: Vec<String>,
    /// Non-secret environment variables injected into Claude Code runs
    /// (for example `ANTHROPIC_BASE_URL`).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Non-interactive commands whose trimmed stdout is injected as the named
    /// environment variable before each run (for example dynamic gateway auth
    /// headers such as `ANTHROPIC_CUSTOM_HEADERS`).
    #[serde(default)]
    pub env_commands: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub codex: CodexConfig,
    #[serde(default)]
    pub gemini: GeminiConfig,
    #[serde(default)]
    pub opencode: OpenCodeConfig,
    /// Dynamic `[agent.providers.<id>]` entries, symmetric with `[forge.providers.<id>]`.
    #[serde(default)]
    pub providers: BTreeMap<String, AgentProviderConfig>,
}

impl std::fmt::Debug for AgentConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentConfig")
            .field("binary", &self.binary)
            .field("binary_version", &self.binary_version)
            .field("model", &self.model)
            .field("summary_model", &self.summary_model)
            .field("summary_effort", &self.summary_effort)
            .field("auto_summarize_inbox", &self.auto_summarize_inbox)
            .field(
                "review_consolidation_model",
                &self.review_consolidation_model,
            )
            .field(
                "review_consolidation_effort",
                &self.review_consolidation_effort,
            )
            .field("effort", &self.effort)
            .field("models", &self.models)
            .field("max_concurrent_runs", &self.max_concurrent_runs)
            .field("sandbox", &self.sandbox)
            .field("summary_provider", &self.summary_provider)
            .field(
                "review_consolidation_provider",
                &self.review_consolidation_provider,
            )
            .field("env_passthrough", &self.env_passthrough)
            .field("env", &RedactedEnv(&self.env))
            .field("env_commands", &RedactedEnvCommands(&self.env_commands))
            .field("codex", &self.codex)
            .field("gemini", &self.gemini)
            .field("opencode", &self.opencode)
            .field("providers", &self.providers)
            .finish()
    }
}

/// Configuration for one `[agent.providers.<id>]` entry.
#[derive(Clone, Default, serde::Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AgentProviderConfig {
    /// Reserved custom CLI adapter (currently unavailable for execution).
    pub adapter: String,
    pub binary: Option<String>,
    pub args: Vec<String>,
    pub model: Option<String>,
    pub models: Vec<String>,
    pub effort: Option<String>,
    pub max_concurrent_runs: Option<usize>,
    pub sandbox: Option<bool>,
    pub respect_user_config: bool,
    /// Legacy completion-provider token variables still require feedback redaction.
    #[serde(skip_serializing)]
    pub token_env: Vec<String>,
    pub env_passthrough: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub env_commands: BTreeMap<String, Vec<String>>,
}

impl std::fmt::Debug for AgentProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentProviderConfig")
            .field("adapter", &self.adapter)
            .field("binary", &self.binary)
            .field("args", &self.args)
            .field("model", &self.model)
            .field("models", &self.models)
            .field("effort", &self.effort)
            .field("max_concurrent_runs", &self.max_concurrent_runs)
            .field("sandbox", &self.sandbox)
            .field("respect_user_config", &self.respect_user_config)
            .field("token_env", &self.token_env)
            .field("env_passthrough", &self.env_passthrough)
            .field("env", &RedactedEnv(&self.env))
            .field("env_commands", &RedactedEnvCommands(&self.env_commands))
            .finish()
    }
}

/// The second backend. Absent from an old file is the usual case: the
/// binary is looked for, and the models come from Codex's own catalog.
/// Naming models here pins the list instead.
#[derive(Clone, serde::Serialize, Deserialize, PartialEq)]
pub struct CodexConfig {
    /// The Codex executable. Found on `PATH` unless a path is given here.
    #[serde(default = "default_codex_binary")]
    pub binary: String,
    /// Filled by startup discovery and copied into durable run provenance.
    #[serde(default)]
    pub binary_version: Option<String>,
    /// Codex's default effort: `low`, `medium`, `high`, `xhigh`, `max` or `ultra`.
    #[serde(default = "default_effort")]
    pub effort: String,
    /// The Codex models the picker offers, after the Claude Code ones.
    /// Empty in the file means ask Codex; empty after that means Codex
    /// is not offered.
    #[serde(default)]
    pub models: Vec<String>,
    /// Maximum top-level Codex processes.
    #[serde(default = "default_max_concurrent_runs")]
    pub max_concurrent_runs: usize,
    /// Whether Codex's commands run in its sandbox, under Perch's
    /// read-only or Work permission profile. Off uses `danger-full-access`
    /// (`untrusted` approvals in Work; unrestricted shell in read-only
    /// runs because Codex has no command allowlist).
    #[serde(default = "default_sandbox")]
    pub sandbox: bool,
    /// The effort names each model takes, from the catalog, keyed by
    /// model. Filled by discovery, never by the file. A model
    /// not listed here is assumed to take every level.
    #[serde(default)]
    pub efforts: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub env_passthrough: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_commands: BTreeMap<String, Vec<String>>,
}

impl std::fmt::Debug for CodexConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexConfig")
            .field("binary", &self.binary)
            .field("binary_version", &self.binary_version)
            .field("effort", &self.effort)
            .field("models", &self.models)
            .field("max_concurrent_runs", &self.max_concurrent_runs)
            .field("sandbox", &self.sandbox)
            .field("efforts", &self.efforts)
            .field("env_passthrough", &self.env_passthrough)
            .field("env", &RedactedEnv(&self.env))
            .field("env_commands", &RedactedEnvCommands(&self.env_commands))
            .finish()
    }
}

/// The third backend: Gemini, through the Antigravity CLI. Like Codex, its
/// models come from the CLI's own catalog (`agy models`) unless the file
/// names them.
#[derive(Clone, serde::Serialize, Deserialize, PartialEq)]
pub struct GeminiConfig {
    /// The `agy` executable. Found on `PATH` unless a path is given here.
    #[serde(default = "default_gemini_binary")]
    pub binary: String,
    /// Filled by startup discovery and copied into durable run provenance.
    #[serde(default)]
    pub binary_version: Option<String>,
    /// Gemini's default effort: `low`, `medium`, `high`, `xhigh`, `max` or `ultra`.
    #[serde(default = "default_effort")]
    pub effort: String,
    /// The Gemini models the picker offers, after the others. Empty in
    /// the file means ask agy; empty after that means Gemini is not
    /// offered.
    #[serde(default)]
    pub models: Vec<String>,
    /// Maximum top-level Gemini (`agy`) processes.
    #[serde(default = "default_max_concurrent_runs")]
    pub max_concurrent_runs: usize,
    /// Whether Gemini's (`agy`) print-mode commands run in its terminal
    /// sandbox. On unless the file says `false`, for a machine that is
    /// itself the boundary, such as a container whose seccomp filter blocks
    /// `sethostname`. Work runs always use ACP with no sandbox and ask
    /// before each command.
    #[serde(default = "default_sandbox")]
    pub sandbox: bool,
    /// The effort names each model takes, from the catalog. Filled by
    /// discovery, never by the file.
    #[serde(default)]
    pub efforts: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub env_passthrough: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_commands: BTreeMap<String, Vec<String>>,
}

impl std::fmt::Debug for GeminiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiConfig")
            .field("binary", &self.binary)
            .field("binary_version", &self.binary_version)
            .field("effort", &self.effort)
            .field("models", &self.models)
            .field("max_concurrent_runs", &self.max_concurrent_runs)
            .field("sandbox", &self.sandbox)
            .field("efforts", &self.efforts)
            .field("env_passthrough", &self.env_passthrough)
            .field("env", &RedactedEnv(&self.env))
            .field("env_commands", &RedactedEnvCommands(&self.env_commands))
            .finish()
    }
}

#[derive(Clone, serde::Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct OpenCodeConfig {
    pub binary: String,
    pub binary_version: Option<String>,
    pub effort: String,
    pub models: Vec<String>,
    pub max_concurrent_runs: usize,
    /// When true, leave the user's `OPENCODE_CONFIG` and `OPENCODE_CONFIG_DIR`
    /// intact instead of redirecting OpenCode to an isolated Perch config dir.
    pub respect_user_config: bool,
    pub env_passthrough: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub env_commands: BTreeMap<String, Vec<String>>,
}

impl std::fmt::Debug for OpenCodeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenCodeConfig")
            .field("binary", &self.binary)
            .field("binary_version", &self.binary_version)
            .field("effort", &self.effort)
            .field("models", &self.models)
            .field("max_concurrent_runs", &self.max_concurrent_runs)
            .field("respect_user_config", &self.respect_user_config)
            .field("env_passthrough", &self.env_passthrough)
            .field("env", &RedactedEnv(&self.env))
            .field("env_commands", &RedactedEnvCommands(&self.env_commands))
            .finish()
    }
}

impl Default for OpenCodeConfig {
    fn default() -> Self {
        Self {
            binary: "opencode".into(),
            binary_version: None,
            effort: default_effort(),
            models: Vec::new(),
            max_concurrent_runs: default_max_concurrent_runs(),
            respect_user_config: false,
            env_passthrough: Vec::new(),
            env: BTreeMap::new(),
            env_commands: BTreeMap::new(),
        }
    }
}

/// The backend names, spelled as `perch-agent` spells them. Strings rather
/// than its enum so this crate does not have to depend on it.
pub const CLAUDE_CODE: &str = "claude-code";
pub const CODEX: &str = "codex";
pub const GEMINI: &str = "gemini";
pub const OPENCODE: &str = "opencode";

/// What the picker starts on when Claude Code is missing and Codex offers
/// it: GPT-6.1-Sol.
pub const CODEX_DEFAULT_MODEL: &str = "gpt-6.1-sol";

fn default_binary() -> String {
    "claude".into()
}
fn default_codex_binary() -> String {
    "codex".into()
}
fn default_gemini_binary() -> String {
    "agy".into()
}
fn default_model() -> String {
    "opus".into()
}
fn default_effort() -> String {
    "high".into()
}
fn default_models() -> Vec<String> {
    // The aliases the CLI resolves to the latest of each tier.
    vec![
        "fable".into(),
        "opus".into(),
        "sonnet".into(),
        "haiku".into(),
    ]
}
fn default_max_concurrent_runs() -> usize {
    4
}
fn default_sandbox() -> bool {
    true
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            binary: default_binary(),
            binary_version: None,
            model: default_model(),
            summary_model: None,
            summary_effort: None,
            auto_summarize_inbox: false,
            review_consolidation_model: None,
            review_consolidation_effort: None,
            effort: default_effort(),
            models: default_models(),
            max_concurrent_runs: default_max_concurrent_runs(),
            sandbox: default_sandbox(),
            summary_provider: None,
            review_consolidation_provider: None,
            env_passthrough: Vec::new(),
            env: BTreeMap::new(),
            env_commands: BTreeMap::new(),
            codex: CodexConfig::default(),
            gemini: GeminiConfig::default(),
            opencode: OpenCodeConfig::default(),
            providers: BTreeMap::new(),
        }
    }
}

impl Default for GeminiConfig {
    fn default() -> Self {
        Self {
            binary: default_gemini_binary(),
            binary_version: None,
            effort: default_effort(),
            models: Vec::new(),
            max_concurrent_runs: default_max_concurrent_runs(),
            sandbox: default_sandbox(),
            efforts: BTreeMap::new(),
            env_passthrough: Vec::new(),
            env: BTreeMap::new(),
            env_commands: BTreeMap::new(),
        }
    }
}

impl Default for CodexConfig {
    fn default() -> Self {
        Self {
            binary: default_codex_binary(),
            binary_version: None,
            effort: default_effort(),
            models: Vec::new(),
            max_concurrent_runs: default_max_concurrent_runs(),
            sandbox: default_sandbox(),
            efforts: BTreeMap::new(),
            env_passthrough: Vec::new(),
            env: BTreeMap::new(),
            env_commands: BTreeMap::new(),
        }
    }
}

/// Split a Perch speed suffix (`" (Fast)"` or `" (Ultrafast)"`) from a model
/// selection string. Matches `perch_agent::ModelSpeed::split` without adding a
/// crate dependency on `perch-agent`.
pub fn split_model_speed(model: &str) -> (&str, Option<&'static str>) {
    if let Some(base) = model.strip_suffix(" (Fast)") {
        (base, Some("Fast"))
    } else if let Some(base) = model.strip_suffix(" (Ultrafast)") {
        (base, Some("Ultrafast"))
    } else {
        (model, None)
    }
}

/// Keep the requested speed suffix when a CLI reports its resolved model name
/// (e.g. `claude-opus-5-5` for `opus (Fast)`, or `gpt-6.2-sol` for
/// `gpt-6.2-sol (Ultrafast)`).
pub fn with_requested_speed(reported: &str, requested: &str) -> String {
    if split_model_speed(reported).1.is_some() {
        return reported.to_string();
    }
    match split_model_speed(requested).1 {
        Some(speed) => format!("{reported} ({speed})"),
        None => reported.to_string(),
    }
}

impl AgentConfig {
    /// Which backend runs a model. Codex or Gemini only when the name is
    /// listed under it alone, so a name in two lists, or one nobody
    /// lists, goes where it always went. Falls back to the base model when
    /// a speed-suffixed model is not listed directly (for example after a
    /// catalog fallback).
    pub fn backend_of(&self, model: &str) -> &'static str {
        let lookup = |candidate: &str| {
            let claude = self.models.iter().any(|m| m == candidate);
            let codex = self.codex.models.iter().any(|m| m == candidate);
            let gemini = self.gemini.models.iter().any(|m| m == candidate);
            let opencode = self.opencode.models.iter().any(|m| m == candidate);
            (claude, codex, gemini, opencode)
        };
        let found = match lookup(model) {
            (false, false, false, false) => match split_model_speed(model) {
                (base, Some(_)) => lookup(base),
                _ => (false, false, false, false),
            },
            found => found,
        };
        match found {
            (false, true, false, false) => CODEX,
            (false, false, true, false) => GEMINI,
            (false, false, false, true) => OPENCODE,
            _ => CLAUDE_CODE,
        }
    }

    /// The executable for a backend name. An unknown name gets Claude
    /// Code's, the same fallback `backend_of` makes.
    pub fn binary_for(&self, backend: &str) -> &str {
        match backend {
            CODEX => &self.codex.binary,
            GEMINI => &self.gemini.binary,
            OPENCODE => &self.opencode.binary,
            _ => &self.binary,
        }
    }

    pub fn binary_version_for(&self, backend: &str) -> Option<&str> {
        match backend {
            CODEX => self.codex.binary_version.as_deref(),
            GEMINI => self.gemini.binary_version.as_deref(),
            OPENCODE => self.opencode.binary_version.as_deref(),
            _ => self.binary_version.as_deref(),
        }
    }

    /// What the picker lists after the Claude Code models.
    pub fn codex_models(&self) -> &[String] {
        &self.codex.models
    }

    /// What the picker lists after the Codex models.
    pub fn gemini_models(&self) -> &[String] {
        &self.gemini.models
    }

    /// The models a backend name runs, in the picker's order.
    pub fn models_for(&self, backend: &str) -> &[String] {
        match backend {
            CODEX => &self.codex.models,
            GEMINI => &self.gemini.models,
            OPENCODE => &self.opencode.models,
            _ => &self.models,
        }
    }

    /// Default effort configured for a backend name.
    pub fn effort_for(&self, backend: &str) -> &str {
        match backend {
            CODEX => &self.codex.effort,
            GEMINI => &self.gemini.effort,
            OPENCODE => &self.opencode.effort,
            _ => &self.effort,
        }
    }

    /// Concurrent run limit configured for a backend name (at least 1).
    pub fn max_concurrent_runs_for(&self, backend: &str) -> usize {
        match backend {
            CODEX => self.codex.max_concurrent_runs,
            GEMINI => self.gemini.max_concurrent_runs,
            OPENCODE => self.opencode.max_concurrent_runs,
            _ => self.max_concurrent_runs,
        }
        .max(1)
    }

    /// Whether a backend's OS sandbox is enabled. OpenCode has no OS
    /// sandbox and always returns `false`.
    pub fn sandbox_for(&self, backend: &str) -> bool {
        match backend {
            CODEX => self.codex.sandbox,
            GEMINI => self.gemini.sandbox,
            OPENCODE => false,
            _ => self.sandbox,
        }
    }

    fn listed_efforts(&self, model: &str) -> Option<&[String]> {
        // An unscoped model may have a Codex effort entry before its model
        // list arrives. Gemini and OpenCode have their own catalog semantics.
        let catalog = match self.backend_of(model) {
            GEMINI => GEMINI,
            OPENCODE => OPENCODE,
            _ => CODEX,
        };
        self.listed_efforts_for(catalog, model)
    }

    fn listed_efforts_for(&self, backend: &str, model: &str) -> Option<&[String]> {
        match backend {
            GEMINI => self.gemini.efforts.get(model).map(Vec::as_slice),
            CODEX => self
                .codex
                .efforts
                .get(model)
                .or_else(|| self.codex.efforts.get(split_model_speed(model).0))
                .map(Vec::as_slice),
            _ => None,
        }
    }

    /// Whether a model offers configurable effort levels. A model cataloged
    /// with an empty list takes no effort parameter; any unlisted or non-empty
    /// model offers efforts.
    pub fn has_efforts(&self, model: &str) -> bool {
        !matches!(self.listed_efforts(model), Some([]))
    }

    /// Whether the selected CLI offers effort control for this model. Model names
    /// can occur in more than one provider's catalog.
    pub fn has_efforts_for(&self, backend: &str, model: &str) -> bool {
        !matches!(self.listed_efforts_for(backend, model), Some([]))
    }

    /// Whether a model takes an effort level. Only Codex's and Gemini's
    /// catalogs say, and only for the models they listed; any other model
    /// is taken to take them all. Codex runs a level a model lacks at the
    /// nearest one it has, so this is what lets the picker say so rather
    /// than let it happen.
    pub fn effort_supported(&self, model: &str, effort: &str) -> bool {
        match self.listed_efforts(model) {
            Some(levels) => levels.iter().any(|l| l == effort),
            None => true,
        }
    }

    /// Validate an effort against the selected CLI's own model catalog.
    pub fn effort_supported_for(&self, backend: &str, model: &str, effort: &str) -> bool {
        self.listed_efforts_for(backend, model)
            .is_none_or(|levels| levels.iter().any(|level| level == effort))
    }

    /// Return a copy of `self` with server-only secret maps and execution
    /// commands stripped for wire and UI transport.
    pub fn redacted_for_wire(&self) -> Self {
        let mut out = self.clone();
        out.env.clear();
        out.env_commands.clear();
        out.providers.clear();
        out.codex.env.clear();
        out.codex.env_commands.clear();
        out.gemini.env.clear();
        out.gemini.env_commands.clear();
        out.opencode.env.clear();
        out.opencode.env_commands.clear();
        out
    }
}

/// The owner reserved for repositories with no GitHub remote. Their
/// identity is `local/<name>`, so it splits on one slash and files under
/// two directories like any other; `parse` refuses it in `github`, so a
/// GitHub repository cannot collide with one.
pub const LOCAL_OWNER: &str = "local";

/// Whether an identity is `local/<name>`: a repository with no GitHub
/// remote, which no GitHub subject lookup should ask about. The owner is compared
/// without regard to case, as identities are everywhere else.
pub fn is_local(identity: &str) -> bool {
    match identity.split_once('/') {
        Some((owner, _)) => owner.eq_ignore_ascii_case(LOCAL_OWNER),
        None => false,
    }
}

/// `[remote]`: where the engine is. With no host, in the app, on this
/// machine.
#[derive(Debug, Clone, Default, serde::Serialize, Deserialize, PartialEq)]
pub struct RemoteConfig {
    /// An SSH host, as `ssh` is given it: a name from `~/.ssh/config`,
    /// `user@host`, or an address. ssh's own config, keys and agent apply.
    #[serde(default)]
    pub host: Option<String>,
    /// What ssh runs there, in the login shell, to reach the engine. Unset
    /// or empty, the app runs its own `perchd` there, and sends it first
    /// when the host has none of that build.
    #[serde(default)]
    pub command: Option<String>,
}

/// A host as it is typed or written, in the one form everything that
/// names it takes: trimmed, with no `ssh://` before it and no `/` after.
pub fn normalize_host(host: &str) -> &str {
    let host = host.trim();
    host.strip_prefix("ssh://")
        .unwrap_or(host)
        .trim_end_matches('/')
}

impl RemoteConfig {
    /// The host to connect to, when one is named: an empty one is none.
    /// Written as a URL, `ssh://chris@halo:2222`, it is what follows the
    /// scheme, `chris@halo:2222`: the form everything that names the host
    /// takes, a port after it or not.
    pub fn host(&self) -> Option<&str> {
        self.host
            .as_deref()
            .map(normalize_host)
            .filter(|host| !host.is_empty())
    }

    /// The command ssh runs on the host as given, when one is: an empty
    /// one is none, and the app sends and runs its own `perchd`.
    pub fn command(&self) -> Option<&str> {
        self.command
            .as_deref()
            .map(str::trim)
            .filter(|command| !command.is_empty())
    }
}

/// `[voice]` controls local dictation, even in a window connected over SSH.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceConfig {
    pub input_mode: VoiceInputMode,
    /// The name from the device picker, or None for the system default.
    pub microphone: Option<String>,
    pub filter_silence: bool,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            input_mode: VoiceInputMode::Auto,
            microphone: None,
            filter_silence: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceInputMode {
    Auto,
    Toggle,
    PushToTalk,
}

impl VoiceInputMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Toggle => "toggle",
            Self::PushToTalk => "push_to_talk",
        }
    }
}

/// `[ui]`: desktop appearance and image preferences.
#[derive(Debug, Clone, Default, serde::Serialize, Deserialize, PartialEq)]
pub struct UiConfig {
    /// The family code is set in, by its installed name. Off macOS only:
    /// there it is SF Mono, as the rest of the system's code is.
    #[serde(default)]
    pub code_font: Option<String>,
    /// Light or dark whatever the system says, or the system's, as it
    /// changes.
    #[serde(default)]
    pub appearance: Appearance,
    /// The app's palette, in either appearance.
    #[serde(default)]
    pub theme: Theme,
    /// Exact web origins the reader lets Markdown images load from automatically.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub auto_load_images: BTreeMap<String, bool>,
}

/// `[ui] appearance`.
#[derive(Debug, Clone, Copy, Default, serde::Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    /// The system's, followed as it changes. Where the system says
    /// nothing, as on X11, light.
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub const ALL: [Appearance; 3] = [Appearance::System, Appearance::Light, Appearance::Dark];

    /// As config.toml spells it.
    pub fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// `[ui] theme`.
#[derive(Debug, Clone, Copy, Default, serde::Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    #[default]
    Classic,
    WarmLinen,
    BlueMist,
}

impl Theme {
    pub const ALL: [Self; 3] = [Self::Classic, Self::WarmLinen, Self::BlueMist];

    pub fn name(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::WarmLinen => "warm-linen",
            Self::BlueMist => "blue-mist",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Classic => "Perch Classic",
            Self::WarmLinen => "Warm Linen",
            Self::BlueMist => "Blue Mist",
        }
    }
}

/// `[lsp]`: the language servers Perch runs.
#[derive(Debug, Clone, serde::Serialize, Deserialize, PartialEq)]
pub struct LspConfig {
    /// What every language server Perch runs may use between them, in
    /// megabytes, before the ones kept for a return to an earlier item are
    /// stopped, oldest first. The ones on show are never stopped, so the
    /// total can stay above this.
    #[serde(default = "default_max_memory_mb")]
    pub max_memory_mb: u64,
}

fn default_max_memory_mb() -> u64 {
    8 * 1024
}

impl Default for LspConfig {
    fn default() -> Self {
        Self {
            max_memory_mb: default_max_memory_mb(),
        }
    }
}

/// `[display]`: how big Perch draws, as an editor sets a window zoom and
/// a code font size apart.
#[derive(Debug, Clone, serde::Serialize, Deserialize, PartialEq)]
pub struct DisplayConfig {
    /// Everything in the window, text, code and spacing, times this.
    #[serde(default = "default_zoom")]
    pub zoom: f64,
    /// The code font, in points before `zoom`. The UI's own text keeps
    /// its sizes; only `zoom` moves those.
    #[serde(default = "default_code_font_size")]
    pub code_font_size: f32,
}

pub const ZOOM_RANGE: std::ops::RangeInclusive<f64> = 0.75..=2.0;
pub const CODE_FONT_SIZE_RANGE: std::ops::RangeInclusive<f32> = 8.0..=32.0;

fn default_zoom() -> f64 {
    1.0
}
fn default_code_font_size() -> f32 {
    12.0
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            zoom: default_zoom(),
            code_font_size: default_code_font_size(),
        }
    }
}

impl DisplayConfig {
    /// Hold each setting to what draws: a zoom in range, and a code size
    /// in range and whole, since the editor lays code out at a whole
    /// size. Says what it changed, one line each.
    fn keep_in_range(&mut self) -> Vec<String> {
        let mut warnings = Vec::new();
        let zoom = if self.zoom.is_finite() {
            self.zoom.clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end())
        } else {
            default_zoom()
        };
        if zoom != self.zoom {
            warnings.push(format!(
                "config.toml: [display] zoom = {} was read as {zoom}; it goes from {} to {}",
                self.zoom,
                ZOOM_RANGE.start(),
                ZOOM_RANGE.end()
            ));
            self.zoom = zoom;
        }
        let size = if self.code_font_size.is_finite() {
            self.code_font_size
                .round()
                .clamp(*CODE_FONT_SIZE_RANGE.start(), *CODE_FONT_SIZE_RANGE.end())
        } else {
            default_code_font_size()
        };
        if size != self.code_font_size {
            warnings.push(format!(
                "config.toml: [display] code_font_size = {} was read as {size}; it is a whole size from {} to {}",
                self.code_font_size,
                CODE_FONT_SIZE_RANGE.start(),
                CODE_FONT_SIZE_RANGE.end()
            ));
            self.code_font_size = size;
        }
        warnings
    }
}

/// Style rules modeled on Winston Churchill's 1940-08-09 "Brevity" memorandum
/// to the War Cabinet (https://gist.github.com/hynek/ef638a39722cb35eab98).
macro_rules! brevity_guidance {
    () => {
        "Follow Winston Churchill's 1940 \"Brevity\" memorandum:\n\
1. Short, crisp paragraphs. Start directly with the TL;DR in one or two sentences. Skip the \
heading and don't repeat the title or line counts already shown above.\n\
2. Appendix for heavy detail: if understanding the item genuinely requires detailed analysis, \
numbers, migration tables, or long logs/repros, fold them into a collapsed appendix at the very \
end (with a blank line after `</summary>`):\n\
   <details>\n\
   <summary>Appendix: ...</summary>\n\n\
   ...\n\n\
   </details>\n\
   Omit the appendix altogether for straightforward items.\n\
3. Aide-memoire over full-dress report. For straightforward items, go straight from the TL;DR \
to the assessment. For complex items, add only essential context in a short paragraph or a few \
flat bullets.\n\
4. Cut woolly padding: drop throat-clearing and officialese (\"This PR introduces...\", \"It is \
also of importance to bear in mind...\", \"It is worth noting that...\", \"In order to...\", \
\"Consideration should be given to...\", \"Overall, this is a clean...\", \"worth prioritizing\"). \
Use short, expressive, conversational English. Never say the same thing twice across sections."
    };
}

/// Default editorial instructions for automatic PR summaries
/// (`[prompts] pr_summary`). Perch wraps this with its read-only,
/// untrusted-data, and Markdown-only output boundaries.
pub const DEFAULT_PR_SUMMARY_PROMPT: &str = concat!(
    "Write a TL;DR from scratch for a reviewer. Lead with the most important effect of the \
change. Ground it in the diff, file statistics and commit subjects. Use the author's \
description for context such as motivation, linked issues or caveats. Choose your own wording \
and structure. Skip the file-by-file changelog. Cite a file or symbol in backticks only to \
point out a key entry point or risk.\n\n",
    brevity_guidance!(),
    "\n\n",
    "End with `## Model Assessment` (before any Appendix): 1-3 crisp sentences or short bullets \
calling out only real risks, silent edge cases, design tradeoffs, or open questions worth a \
reviewer's eye. Never praise or rubber-stamp the PR, never restate diff stats, and never repeat \
anything already stated above. If nothing risky or non-obvious stands out, say so in one short \
sentence."
);

/// Default editorial instructions for automatic issue summaries
/// (`[prompts] issue_summary`). Perch wraps this with its read-only,
/// untrusted-data, and Markdown-only output boundaries.
pub const DEFAULT_ISSUE_SUMMARY_PROMPT: &str = concat!(
    "Write a TL;DR from scratch for a maintainer. Lead with the problem or request and its \
impact. Use the title, labels and author's description as source material. Choose your own \
wording and structure. Include expected versus actual behavior, constraints or minimal repro \
steps only when they help the reader understand the issue.\n\n",
    brevity_guidance!(),
    "\n\n",
    "End with `## Model Assessment` (before any Appendix): 1-3 crisp sentences or short bullets on \
scope, likely code entry point (if you checked the repo), tradeoffs, or open questions. Never \
repeat what is already stated above and avoid generic filler."
);

/// Default editorial instructions for drafting a new pull request's title and
/// description (`[prompts] pr_description`). Perch wraps this with its
/// read-only, untrusted-data, and title/body output format boundaries.
pub const DEFAULT_PR_DESCRIPTION_PROMPT: &str = "Write the title yourself from the whole change, \
in under 72 characters, saying what it does for someone scanning a list of proposed changes; don't \
copy a commit's subject unless it already says that. Write the description in Markdown for \
the people who will review it: what changed, why, and anything they should look at closely.";

/// Default editorial instructions for drafting a GitHub issue when closing a
/// pull request as an issue (`[prompts] issue_draft`). Perch wraps this with
/// its read-only, untrusted-data, and title/body output format boundaries.
pub const DEFAULT_ISSUE_DRAFT_PROMPT: &str = "Describe the bug as it stands on the base branch, \
in your own words: what goes wrong, how to reproduce it when you can tell, and where it is, as \
paths and line numbers on the base. Don't copy the original description, don't repeat its \
links, and don't present its patch as the fix.";

/// One customizable prompt key under `[prompts]` in `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptKind {
    Ask,
    Work,
    Review,
    PrSummary,
    IssueSummary,
    PrDescription,
    IssueDraft,
}

impl PromptKind {
    pub const ALL: [Self; 7] = [
        Self::Ask,
        Self::Work,
        Self::Review,
        Self::PrSummary,
        Self::IssueSummary,
        Self::PrDescription,
        Self::IssueDraft,
    ];

    /// The key name under `[prompts]` in `config.toml`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Work => "work",
            Self::Review => "review",
            Self::PrSummary => "pr_summary",
            Self::IssueSummary => "issue_summary",
            Self::PrDescription => "pr_description",
            Self::IssueDraft => "issue_draft",
        }
    }

    /// Dotted key as `present_keys` reports it.
    pub fn present_key(self) -> &'static str {
        match self {
            Self::Ask => "prompts.ask",
            Self::Work => "prompts.work",
            Self::Review => "prompts.review",
            Self::PrSummary => "prompts.pr_summary",
            Self::IssueSummary => "prompts.issue_summary",
            Self::PrDescription => "prompts.pr_description",
            Self::IssueDraft => "prompts.issue_draft",
        }
    }

    /// Built-in editorial default for replaceable prompts; `None` for additive
    /// prompts (Ask, Work, Review).
    pub fn default_body(self) -> Option<&'static str> {
        match self {
            Self::Ask | Self::Work | Self::Review => None,
            Self::PrSummary => Some(DEFAULT_PR_SUMMARY_PROMPT),
            Self::IssueSummary => Some(DEFAULT_ISSUE_SUMMARY_PROMPT),
            Self::PrDescription => Some(DEFAULT_PR_DESCRIPTION_PROMPT),
            Self::IssueDraft => Some(DEFAULT_ISSUE_DRAFT_PROMPT),
        }
    }
}

/// `[prompts]`: optional prompt customizations in `config.toml`.
///
/// `ask`, `work`, and `review` are additive instructions appended after
/// Perch's built-in framing and safety boundaries. `pr_summary`,
/// `issue_summary`, `pr_description`, and `issue_draft` replace the
/// editorial body while Perch keeps its read-only, untrusted-data, and
/// output-format wrappers.
#[derive(Debug, Clone, Default, serde::Serialize, Deserialize, PartialEq, Eq)]
pub struct PromptsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_draft: Option<String>,
}

fn non_empty_trimmed(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

impl PromptsConfig {
    pub fn ask(&self) -> Option<&str> {
        non_empty_trimmed(&self.ask)
    }

    pub fn work(&self) -> Option<&str> {
        non_empty_trimmed(&self.work)
    }

    pub fn review(&self) -> Option<&str> {
        non_empty_trimmed(&self.review)
    }

    pub fn pr_summary(&self) -> Option<&str> {
        non_empty_trimmed(&self.pr_summary)
    }

    pub fn issue_summary(&self) -> Option<&str> {
        non_empty_trimmed(&self.issue_summary)
    }

    pub fn pr_description(&self) -> Option<&str> {
        non_empty_trimmed(&self.pr_description)
    }

    pub fn issue_draft(&self) -> Option<&str> {
        non_empty_trimmed(&self.issue_draft)
    }

    pub fn pr_summary_or_default(&self) -> &str {
        self.pr_summary().unwrap_or(DEFAULT_PR_SUMMARY_PROMPT)
    }

    pub fn issue_summary_or_default(&self) -> &str {
        self.issue_summary().unwrap_or(DEFAULT_ISSUE_SUMMARY_PROMPT)
    }

    pub fn pr_description_or_default(&self) -> &str {
        self.pr_description()
            .unwrap_or(DEFAULT_PR_DESCRIPTION_PROMPT)
    }

    pub fn issue_draft_or_default(&self) -> &str {
        self.issue_draft().unwrap_or(DEFAULT_ISSUE_DRAFT_PROMPT)
    }

    pub fn get(&self, kind: PromptKind) -> Option<&str> {
        match kind {
            PromptKind::Ask => self.ask(),
            PromptKind::Work => self.work(),
            PromptKind::Review => self.review(),
            PromptKind::PrSummary => self.pr_summary(),
            PromptKind::IssueSummary => self.issue_summary(),
            PromptKind::PrDescription => self.pr_description(),
            PromptKind::IssueDraft => self.issue_draft(),
        }
    }

    /// What the Settings editor shows for `kind`: the configured override if
    /// set, otherwise the built-in editorial default (or empty string for
    /// additive prompts).
    pub fn effective_text(&self, kind: PromptKind) -> &str {
        self.get(kind).or_else(|| kind.default_body()).unwrap_or("")
    }
}

/// `[work]`: settings for new work in any repository.
#[derive(Debug, Clone, Default, serde::Serialize, Deserialize, PartialEq)]
pub struct WorkDefaults {
    /// Put before a branch name the new-work view fills in, such as
    /// `chris/`. A name the reader types is taken as typed.
    #[serde(default)]
    pub branch_prefix: String,
    /// Who decides what a Work run's sandbox refuses. `never` is taken
    /// only from `[repo.work]`, one repository at a time.
    #[serde(default)]
    pub approvals: Approvals,
    /// How many minutes a request to the reader waits before it is
    /// denied. Unset, the engine decides: 15 in the app, 480 under
    /// `perchd`, where nobody may be connected to answer.
    #[serde(default)]
    pub approval_timeout_mins: Option<u32>,
}

/// Who decides a Work run's requests to go past its sandbox.
#[derive(Debug, Clone, Copy, Default, serde::Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Approvals {
    /// The CLI's own automatic reviewer: Claude Code's auto permission
    /// mode, Codex's `auto_review`. What it passes on comes to the reader.
    #[default]
    Auto,
    /// Every request comes to the reader.
    Ask,
    /// Perch allows every request without asking. The sandbox still
    /// holds what the run does without a request, and the protected paths
    /// stay denied.
    Never,
}

impl Approvals {
    pub const ALL: [Approvals; 3] = [Approvals::Ask, Approvals::Auto, Approvals::Never];

    /// What the composer's picker calls it, after Read only.
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto-review",
            Self::Ask => "Ask me",
            Self::Never => "Allow all",
        }
    }

    /// As config.toml and the runs table spell it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ask => "ask",
            Self::Never => "never",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.name() == value)
    }
}

/// Who decides Work requests in each repository, as config.toml says:
/// `[work] approvals`, and each `[repo.work] approvals` over it. What the
/// window needs to show the level a repository starts on.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct ApprovalsTable {
    pub default: Approvals,
    pub repos: std::collections::HashMap<RepoKey, Approvals>,
}

impl ApprovalsTable {
    /// `Config::approvals_for`, from the table.
    pub fn for_repo(&self, identity: &RepoKey) -> Approvals {
        self.repos.get(identity).copied().unwrap_or(self.default)
    }
}

/// `[repo.work]`: what a Work run may reach outside its worktree, in one
/// repository. Both lists are empty unless the file fills them.
#[derive(Debug, Clone, Default, serde::Serialize, Deserialize, PartialEq)]
pub struct RepoWork {
    /// Directories the run may write, such as a package manager's cache.
    /// A leading `~` is the home directory.
    #[serde(default)]
    pub write: Vec<String>,
    /// Domains the run may reach, such as `index.crates.io`.
    #[serde(default)]
    pub network: Vec<String>,
    /// Load the repository's own agent configuration for Work runs: its
    /// `.claude/` settings, `.mcp.json`, `.codex/`, and agy's `.agents/`,
    /// without which Gemini does not run there at all. What is there runs
    /// as the reader, outside any sandbox.
    #[serde(default)]
    pub trust: bool,
    /// Overrides `[work] approvals` for this repository.
    #[serde(default)]
    pub approvals: Option<Approvals>,
}

impl RepoWork {
    pub fn write_paths(&self) -> Vec<PathBuf> {
        self.write.iter().map(|w| expand_home(w)).collect()
    }
}

/// `[repo.lsp]`: the language servers in one repository.
#[derive(Debug, Clone, Default, serde::Serialize, Deserialize, PartialEq)]
pub struct RepoLsp {
    /// Start rust-analyzer and jdtls on every item here without asking,
    /// anyone's pull request included. They run the checkout's build
    /// scripts, proc macros and Gradle or Maven build as the reader.
    #[serde(default)]
    pub trust: bool,
}

/// Why a `[repo.work] write` entry is refused, if it is: it is, or holds,
/// the home directory or Perch's own, or it is in or holds the root's git
/// directory. A run that could write any of those could change what runs
/// outside its sandbox: a shell profile, Perch's database, a hook.
fn refused_write(path: &Path, root: Option<&Path>) -> Option<String> {
    let path = normalize(path);
    let covers = |other: &Path| other.starts_with(&path);
    let home = home_dir();
    if covers(&home) {
        return Some("it is or holds the home directory".into());
    }
    let perch = perch_home();
    if covers(&perch) || path.starts_with(&perch) {
        return Some(format!("it is or is in {}", perch.display()));
    }
    if let Some(root) = root {
        let git = root.join(".git");
        if covers(&git) || path.starts_with(&git) {
            return Some(format!("it is or is in {}", git.display()));
        }
    }
    None
}

/// `.` and `..` taken out of a path without asking the disk, so
/// `~/Code/../` reads as the home directory it is.
fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Add a `[[repo]]` with one root to the end of the config file, making
/// the file when there is none. The file's text is appended to, never
/// rewritten, so its comments and order stay as the reader left them. A
/// root under the home directory is written with `~`.
pub fn append_repo(config: &Path, root: &Path) -> std::io::Result<()> {
    append_routed_repo(config, root, None)
}

pub fn append_routed_repo(
    config: &Path,
    root: &Path,
    route: Option<(&ForgeId, &RepoKey)>,
) -> std::io::Result<()> {
    let mut guard = crate::config_edit::config_write_guard(config)?;
    guard.ensure_locked(config)?;

    let home = home_dir();
    let shown = match root.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => root.display().to_string(),
    };
    let root = toml::Value::String(shown);
    let existing = match std::fs::read_to_string(config) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    if let Some((id, key)) = route {
        let parsed = Config::parse(&existing).map_err(std::io::Error::other)?;
        if !parsed
            .resolved_forges()
            .iter()
            .any(|p| p.id == *id && p.connection.host == key.host())
        {
            return Err(std::io::Error::other(format!(
                "The configured account {id} for {key} has changed"
            )));
        }
        if parsed.entry(key).is_some() {
            return Err(std::io::Error::other(format!("{key} is already declared")));
        }
    }
    let mut updated = existing;
    if !updated.is_empty() {
        if !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push('\n');
    }
    updated.push_str(&format!("[[repo]]\nroot = {root}\n"));
    if let Some((id, key)) = route {
        let forge = toml::Value::String(id.to_string());
        let path = toml::Value::String(key.path().to_owned());
        updated.push_str(&format!("forge = {forge}\npath = {path}\n"));
    }
    crate::config_edit::replace_file(config, &updated)
}

/// Take out the `[[repo]]` that reads as `entry`, with the `[repo.*]`
/// tables under it and the comment lines just above it. The rest of the
/// file's text stays as the reader left it. False when no table in the
/// file reads as `entry`. The file is replaced whole, keeping its
/// permissions and any symlink, and only once what is left still loads
/// every other repository it loaded before.
pub fn remove_repo(config: &Path, entry: &RepoConfig) -> std::io::Result<bool> {
    let _guard = crate::config_edit::config_write_guard(config)?;

    let text = std::fs::read_to_string(config)?;
    let before = Config::parse(&text).map_err(std::io::Error::other)?;
    let Some(cut) = repo_table(&text, entry, &before) else {
        return Ok(false);
    };
    let mut left = format!("{}{}", &text[..cut.start], &text[cut.end..]);
    if cut.end == text.len() {
        left.truncate(left.trim_end().len());
        if !left.is_empty() {
            left.push('\n');
        }
    }
    // Every repository that loaded before, but the one taken out, has to
    // load after. One that was skipped may come back, as when taking out
    // `alice/x` settles its clash with `bob/x`, or a duplicate takes the
    // removed one's place.
    let kept = Config::parse(&left).is_ok_and(|after| {
        let mut removed = false;
        before.repo.iter().all(|b| {
            if !removed && b.same_declaration(entry) {
                removed = true;
                return true;
            }
            after.repo.iter().any(|a| a.same_declaration(b))
        })
    });
    if !kept {
        return Err(std::io::Error::other(
            "what was left would not have loaded the other repositories, so the file was left alone",
        ));
    }
    crate::config_edit::replace_file(config, &left)?;
    Ok(true)
}

/// Where the first `[[repo]]` that reads as `entry` sits in the file's
/// text: from the comments over its header to the comments over the next
/// table that is not one of its own `[repo.*]`.
fn repo_table(text: &str, entry: &RepoConfig, config: &Config) -> Option<std::ops::Range<usize>> {
    struct Line {
        start: usize,
        /// A header's table name, and whether it is `[[..]]`.
        header: Option<(String, bool)>,
        comment: bool,
    }
    let mut lines: Vec<Line> = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        let name = |s: &str| s.replace(char::is_whitespace, "");
        let header = if let Some(rest) = trimmed.strip_prefix("[[") {
            rest.split_once("]]").map(|(n, _)| (name(n), true))
        } else if let Some(rest) = trimmed.strip_prefix('[') {
            rest.split_once(']').map(|(n, _)| (name(n), false))
        } else {
            None
        };
        lines.push(Line {
            start: at,
            header,
            comment: trimmed.starts_with('#'),
        });
        at += line.len();
    }
    // Where the comment lines with no gap above line `i` start.
    let comments_over = |i: usize| {
        let mut top = i;
        while top > 0 && lines[top - 1].comment {
            top -= 1;
        }
        lines[top].start
    };
    let is_repo =
        |header: &Option<(String, bool)>| matches!(header, Some((name, true)) if name == "repo");
    for i in 0..lines.len() {
        if !is_repo(&lines[i].header) {
            continue;
        }
        // The next table that is not one of this entry's `[repo.*]`.
        let next = (i + 1..lines.len()).find(|&j| match &lines[j].header {
            Some((name, _)) => is_repo(&lines[j].header) || !name.starts_with("repo."),
            None => false,
        });
        let start = comments_over(i);
        let end = next.map_or(text.len(), comments_over);
        let block = &text[lines[i].start..end];
        if config
            .parse_repo_block(block)
            .is_some_and(|r| r.same_declaration(entry))
        {
            return Some(start..end);
        }
    }
    None
}

/// File-schema `[[repo]]` entry omitting resolved `identity`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawRepoConfig {
    #[serde(default)]
    pub github: Option<String>,
    #[serde(default)]
    pub forge: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    roots: Vec<String>,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub sync_history: bool,
    #[serde(default)]
    pub work: RepoWork,
    #[serde(default)]
    pub lsp: RepoLsp,
}

#[derive(Deserialize)]
struct RawRepoBlock {
    #[serde(default)]
    repo: Vec<RawRepoConfig>,
}

/// A repository the reader follows. Remote entries resolve to a host and
/// forge path. A root without a remote uses `local/<name>`, with the sidebar
/// name or directory basename retained as a single component.
#[derive(Debug, Clone, Default, serde::Serialize, Deserialize, PartialEq)]
pub struct RepoConfig {
    /// `owner/repo` on GitHub. Absent for a repository that lives only on
    /// this machine or is configured via `forge` + `path`.
    #[serde(default)]
    pub github: Option<String>,
    /// Configured `[[forge]]` id for a non-default or non-GitHub repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forge: Option<String>,
    /// Arbitrary-depth repository path on `forge`, such as
    /// `"org/storage/r2/blob-gateway-worker"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// What the sidebar calls it. Defaults to the repo half of `github`,
    /// else the first root's basename.
    #[serde(default)]
    pub name: Option<String>,
    /// Your checkout of the repository, where Perch finds its branches
    /// and worktrees and cuts new ones. A leading `~` is the home
    /// directory.
    #[serde(default)]
    pub root: Option<String>,
    /// The base branch, used when no remote HEAD says which it is.
    #[serde(default)]
    pub base: Option<String>,
    /// Keep a local archive of this repository's GitHub issues and pull requests.
    #[serde(default)]
    pub sync_history: bool,
    /// `[repo.work]`: what a Work run in this repository may reach beyond
    /// its worktree.
    #[serde(default)]
    pub work: RepoWork,
    /// `[repo.lsp]`: whether servers that run a checkout's code start here
    /// without asking.
    #[serde(default)]
    pub lsp: RepoLsp,
    /// The identity once known: `github` when given, `forge`+`path` when
    /// validated, else set by `resolve` from the first root's scan.
    #[serde(default)]
    identity: Option<RepoKey>,
}

impl RepoConfig {
    fn from_raw(raw: RawRepoConfig) -> Self {
        Self {
            github: raw.github,
            forge: raw.forge,
            path: raw.path,
            name: raw.name,
            root: raw.root,
            base: raw.base,
            sync_history: raw.sync_history,
            work: raw.work,
            lsp: raw.lsp,
            identity: None,
        }
    }

    /// Fields that identify a declaration across config reloads and root scans.
    pub(crate) fn same_declaration(&self, other: &Self) -> bool {
        let same = |a: &Option<String>, b: &Option<String>| match (a, b) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => a == b,
        };
        same(&self.github, &other.github)
            && same(&self.forge, &other.forge)
            && same(&self.path, &other.path)
            && self.root == other.root
            && self.name == other.name
    }

    pub fn root_path(&self) -> Option<PathBuf> {
        self.root.as_deref().map(expand_home)
    }

    /// The identity, once there is one: `github` when the file gave it,
    /// `forge`+`path` once validated, else what `resolve` settled on. None
    /// for a root-only entry the scan has not reached yet.
    pub fn identity(&self) -> Option<RepoKey> {
        self.identity
            .clone()
            .or_else(|| self.github.as_deref().and_then(|g| RepoKey::github(g).ok()))
    }

    pub fn is_resolved(&self) -> bool {
        self.identity().is_some()
    }

    /// The configured name, repository leaf, or root basename. A root with
    /// no usable basename can still acquire a name from its remote.
    pub fn display_name(&self) -> String {
        if let Some(name) = &self.name {
            return name.clone();
        }
        if let Some(leaf) = self
            .path
            .as_deref()
            .and_then(|p| p.rsplit('/').next())
            .filter(|s| !s.is_empty())
        {
            return leaf.to_string();
        }
        if let Some((_, repo)) = self.github.as_deref().and_then(|g| g.rsplit_once('/')) {
            return repo.to_string();
        }
        self.local_key()
            .or_else(|| self.identity.clone())
            .map(|key| key.leaf_name().to_owned())
            .unwrap_or_default()
    }

    pub fn local_key(&self) -> Option<RepoKey> {
        if let Some(name) = &self.name {
            return RepoKey::local(name).ok();
        }
        let root = self.root_path()?;
        RepoKey::local(&root.file_name()?.to_string_lossy()).ok()
    }

    /// Canonical `RepoKey` for this repository when configured or resolved.
    pub fn repo_key(&self, config: &Config) -> Option<RepoKey> {
        if let (Some(forge_id), Some(path)) = (&self.forge, &self.path) {
            let forge = config.forge_by_id(forge_id)?;
            return RepoKey::new(&forge.connection.host, path).ok();
        }
        self.identity()
    }

    /// Use the discovered remote identity, or the local name of a root without one.
    pub fn resolve(&mut self, remote: Option<RepoKey>) {
        self.identity = remote
            .or_else(|| {
                self.identity
                    .clone()
                    .or_else(|| self.github.as_deref().and_then(|g| RepoKey::github(g).ok()))
            })
            .or_else(|| self.local_key());
    }

    /// How a warning names the entry: by its `github`, else its root,
    /// else its `name`, else as the bare table.
    fn label(&self) -> String {
        if let Some(github) = &self.github {
            format!("[[repo]] github = {github:?}")
        } else if let (Some(forge), Some(path)) = (&self.forge, &self.path) {
            format!("[[repo]] forge = {forge:?} path = {path:?}")
        } else if let Some(root) = &self.root {
            format!("[[repo]] root = {root:?}")
        } else if let Some(name) = &self.name {
            format!("[[repo]] name = {name:?}")
        } else {
            "[[repo]]".to_string()
        }
    }
}

/// One declared repository as the sidebar needs it: the identity its items
/// carry, and the name its section shows.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeclaredRepo {
    pub identity: RepoKey,
    pub name: String,
}

impl Config {
    /// Environment variables reserved for forge credentials in child processes.
    pub fn forge_token_env(&self) -> Vec<String> {
        self.forge
            .providers
            .values()
            .flat_map(|provider| &provider.connection.auth.token_env)
            .chain(&self.forge.rejected_token_env)
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Where a repository added by its name is cloned, with `~` read as
    /// `home`: `clone_root`, or `home` itself with none. One that names no
    /// root is taken from `home`.
    pub fn clone_root_in(&self, home: &Path) -> PathBuf {
        match self.clone_root.as_deref().map(str::trim) {
            None | Some("") => home.to_path_buf(),
            Some(root) => home.join(expand_home_in(root, home)),
        }
    }

    /// The worktree directory override, with `~` read as `home` and
    /// relative paths based in `data_root`.
    pub fn worktrees_dir_in(&self, data_root: &Path, home: &Path) -> Option<PathBuf> {
        self.worktrees_dir
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .map(|dir| data_root.join(expand_home_in(dir, home)))
    }

    pub fn github_hosts(&self) -> Vec<String> {
        let mut hosts = Vec::new();
        for forge in self.resolved_forges() {
            if forge.connection.kind == ForgeKind::GitHub && !hosts.contains(&forge.connection.host)
            {
                hosts.push(forge.connection.host);
            }
        }
        hosts
    }

    /// The public account allowed to inherit GITHUB_TOKEN, gh and the legacy
    /// top-level token. An explicit default breaks ties between empty auth tables.
    pub fn public_auth_provider(&self) -> Option<&str> {
        self.ambient_auth_owner(ForgeKind::GitHub, GITHUB_COM)
            .or_else(|| (!self.forge_declared("github", GITHUB_COM)).then_some("github"))
    }

    /// Only one empty-auth account can inherit the CLI login for its host.
    /// Skipped declarations still reserve their credentials and default claims.
    fn ambient_auth_owner(&self, kind: ForgeKind, host: &str) -> Option<&str> {
        let rejected = self.forge.rejected_routes.get(host);
        if rejected.is_some_and(|r| r.default) {
            return None;
        }
        let accounts = || {
            self.forge
                .providers
                .iter()
                .filter(|(_, p)| p.connection.host.trim().eq_ignore_ascii_case(host))
        };
        let inherits = |id: &str, p: &ForgeProviderConfig| {
            p.connection.kind == kind
                && p.requests_ambient_auth()
                && !self.forge.private_auth.contains(id)
        };
        let mut candidates = accounts().filter(|(id, p)| inherits(id, p));
        let (first, _) = candidates.next()?;
        if candidates.next().is_none() && !rejected.is_some_and(|r| r.requests_ambient_auth) {
            return Some(first);
        }
        let mut defaults = accounts().filter(|(_, p)| p.routing.default);
        let (id, provider) = defaults.next()?;
        (defaults.next().is_none() && inherits(id, provider)).then_some(id)
    }

    fn forge_declared(&self, id: &str, host: &str) -> bool {
        self.forge.providers.iter().any(|(key, p)| {
            key.eq_ignore_ascii_case(id) || p.connection.host.eq_ignore_ascii_case(host)
        }) || self
            .forge
            .skipped_providers
            .iter()
            .any(|(key, h)| key.eq_ignore_ascii_case(id) || h.eq_ignore_ascii_case(host))
    }

    /// Resolve declared accounts and supply the public GitHub and GitLab defaults.
    pub fn resolved_forges(&self) -> Vec<ForgeConfig> {
        let mut out: Vec<ForgeConfig> = self
            .forge
            .providers
            .iter()
            .filter_map(|(id, f)| {
                let mut connection = f.connection.clone();
                connection.host = connection.host.trim().to_ascii_lowercase();
                if f.requests_ambient_auth()
                    && self.ambient_auth_owner(connection.kind, &connection.host) == Some(id)
                {
                    connection.enable_ambient_discovery(self.token.as_deref());
                }
                Some(ForgeConfig {
                    id: ForgeId::new(id).ok()?,
                    connection,
                    routing: f.routing.clone(),
                })
            })
            .collect();
        if !self.forge_declared("github", GITHUB_COM) {
            out.insert(
                0,
                ForgeConfig::builtin(
                    "github",
                    ForgeKind::GitHub,
                    GITHUB_COM,
                    self.token.as_deref(),
                ),
            );
        }
        if let Some(host) = self
            .github_host
            .as_deref()
            .and_then(|h| RepoKey::normalize_host(h.trim()).ok())
            .filter(|h| {
                h != GITHUB_COM
                    && h != crate::id::LOCAL_HOST
                    && !self.forge_declared("github-enterprise", h)
            })
        {
            out.push(ForgeConfig::builtin(
                "github-enterprise",
                ForgeKind::GitHub,
                &host,
                None,
            ));
        }
        if !self.forge_declared("gitlab", GITLAB_COM)
            && !out.iter().any(|f| f.connection.host == GITLAB_COM)
        {
            out.push(ForgeConfig::builtin(
                "gitlab",
                ForgeKind::GitLab,
                GITLAB_COM,
                None,
            ));
        }

        out
    }

    pub fn forge_by_id(&self, id: &str) -> Option<ForgeConfig> {
        self.resolved_forges()
            .into_iter()
            .find(|f| f.id.as_str().eq_ignore_ascii_case(id))
    }

    pub fn forge_for_host(&self, host: &str) -> Option<ForgeConfig> {
        let providers = self.resolved_forges();
        let routes = crate::ForgeRoutes::new(&providers, self);
        let id = routes.for_host(host)?;
        providers.into_iter().find(|p| &p.id == id)
    }

    /// Every configured forge host across GitHub, GitLab, and Bitbucket.
    pub fn configured_hosts(&self) -> Vec<String> {
        let mut hosts = Vec::new();
        for f in self.resolved_forges() {
            if !hosts
                .iter()
                .any(|h: &String| h.eq_ignore_ascii_case(&f.connection.host))
            {
                hosts.push(f.connection.host);
            }
        }
        for host in self.forge.rejected_routes.keys() {
            if !hosts.contains(host) {
                hosts.push(host.clone());
            }
        }
        hosts
    }

    /// Host specifications used by `parse_user_repo_input`.
    pub fn host_specs(&self) -> Vec<HostSpec> {
        let mut specs = Vec::new();
        for forge in self.resolved_forges() {
            if forge.connection.kind == ForgeKind::Local {
                continue;
            }
            push_host_spec(
                &mut specs,
                &forge.connection.host,
                matches!(forge.connection.kind, ForgeKind::GitLab),
            );
        }
        specs
    }

    /// Whether an identity is one of the `[[repo]]` entries. Declaring one is
    /// what makes the sidebar a section for it. An item in a repository nobody
    /// declared is still an item.
    pub fn is_declared(&self, identity: &RepoKey) -> bool {
        self.entry(identity).is_some()
    }

    /// Who decides a Work run's requests in the repository with an
    /// identity: its `[repo.work] approvals`, else `[work] approvals`.
    pub fn approvals_for(&self, identity: &RepoKey) -> Approvals {
        self.entry(identity)
            .and_then(|r| r.work.approvals)
            .unwrap_or(self.work.approvals)
    }

    /// Whether `[repo.lsp] trust` is set for the repository with an identity.
    pub fn lsp_trusted(&self, identity: &RepoKey) -> bool {
        self.entry(identity).is_some_and(|r| r.lsp.trust)
    }

    /// `approvals_for` for every repository at once.
    pub fn approvals_table(&self) -> ApprovalsTable {
        let mut repos = std::collections::HashMap::new();
        for r in &self.repo {
            if let (Some(key), Some(approvals)) = (r.repo_key(self), r.work.approvals) {
                repos.entry(key).or_insert(approvals);
            }
        }
        ApprovalsTable {
            default: self.work.approvals,
            repos,
        }
    }

    /// The declared root of the repository with an identity, `~` expanded.
    /// None when nothing declares it, or the entry has none.
    pub fn root_for(&self, identity: &RepoKey) -> Option<PathBuf> {
        self.entry(identity).and_then(RepoConfig::root_path)
    }

    /// The identities in config order, which is the order the sidebar uses.
    /// A root-only entry is left out until `resolve` has given it one.
    pub fn declared(&self) -> Vec<RepoKey> {
        self.repo.iter().filter_map(RepoConfig::identity).collect()
    }

    /// Remote repositories that opted into background history sync.
    pub fn history_sync_repos(&self) -> impl Iterator<Item = RepoKey> + '_ {
        self.repo
            .iter()
            .filter(|r| r.sync_history)
            .filter_map(RepoConfig::identity)
            .filter(|key| !key.is_local())
    }

    /// The resolved entries as the sidebar needs them, in config order.
    pub fn declared_repos(&self) -> Vec<DeclaredRepo> {
        self.repo
            .iter()
            .filter_map(|r| {
                r.identity().map(|id| DeclaredRepo {
                    identity: id,
                    name: r.display_name(),
                })
            })
            .collect()
    }

    /// What the sidebar calls an identity: its entry's name, or the
    /// identity's display name when nothing declares it.
    pub fn display_name(&self, identity: &RepoKey) -> String {
        match self.entry(identity) {
            Some(r) => r.display_name(),
            None => identity.display_name().to_owned(),
        }
    }

    /// After every entry is resolved: a later entry whose identity repeats
    /// an earlier one's is dropped with a warning naming both. `parse`
    /// already refused a repeated `github`, so what lands here is a
    /// root-only entry whose checkout turned out to be of a repository
    /// declared above it.
    pub fn drop_repeated_identities(&mut self, warnings: &mut Vec<String>) {
        let mut kept: Vec<RepoConfig> = Vec::new();
        for r in std::mem::take(&mut self.repo) {
            let repeated = r.identity().and_then(|id| {
                let first = kept.iter().find(|k| k.identity().as_ref() == Some(&id))?;
                Some((id, first))
            });
            match repeated {
                Some((id, first)) => warnings.push(format!(
                    "config.toml: {} is {}, which {} already declares; the later entry was skipped",
                    r.label(),
                    id.display_name(),
                    first.label()
                )),
                None => kept.push(r),
            }
        }
        self.repo = kept;
    }

    pub fn entry(&self, identity: &RepoKey) -> Option<&RepoConfig> {
        self.repo
            .iter()
            .find(|r| r.repo_key(self).as_ref() == Some(identity))
    }
}

fn push_host_spec(specs: &mut Vec<HostSpec>, host: &str, allows_nested_paths: bool) {
    if let Some(existing) = specs.iter_mut().find(|s| s.host.eq_ignore_ascii_case(host)) {
        existing.allows_nested_paths |= allows_nested_paths;
    } else {
        specs.push(HostSpec::new(
            host.to_ascii_lowercase(),
            allows_nested_paths,
        ));
    }
}

fn host_specs_from_providers(
    providers: &BTreeMap<String, ForgeProviderConfig>,
    github_host: Option<&str>,
) -> Vec<HostSpec> {
    let mut specs = Vec::new();
    let mut push_host = |host: &str, kind: ForgeKind| {
        if kind != ForgeKind::Local {
            push_host_spec(&mut specs, host, matches!(kind, ForgeKind::GitLab));
        }
    };
    let host_declared = |id: &str, host: &str| {
        providers.iter().any(|(key, p)| {
            key.eq_ignore_ascii_case(id) || p.connection.host.eq_ignore_ascii_case(host)
        })
    };
    for provider in providers.values() {
        push_host(provider.connection.host.trim(), provider.connection.kind);
    }
    if !host_declared("github", GITHUB_COM) {
        push_host(GITHUB_COM, ForgeKind::GitHub);
    }
    if let Some(host) = github_host
        .and_then(|h| RepoKey::normalize_host(h.trim()).ok())
        .filter(|h| {
            h != GITHUB_COM && h != crate::id::LOCAL_HOST && !host_declared("github-enterprise", h)
        })
    {
        push_host(&host, ForgeKind::GitHub);
    }
    if !host_declared("gitlab", GITLAB_COM) && !specs.iter().any(|s| s.host == GITLAB_COM) {
        push_host_spec(&mut specs, GITLAB_COM, true);
    }
    specs
}

/// Whether a name is `owner/repo`: one slash, something on each side.
fn is_full_name(name: &str) -> bool {
    is_repo_path(name) && name.split('/').count() == 2
}

fn valid_path_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !matches!(segment, "." | "..")
        && !segment.eq_ignore_ascii_case(".git")
        && !segment.contains(|c: char| c == '/' || c == '\\' || c.is_control() || c.is_whitespace())
}

/// Whether a remote path contains at least a namespace and a repository.
pub fn is_repo_path(path: &str) -> bool {
    path.contains('/') && path.split('/').all(valid_path_segment)
}

pub fn home_dir() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.home_dir().to_path_buf())
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn expand_home(path: &str) -> PathBuf {
    expand_home_in(path, &home_dir())
}

/// `path` with a leading `~` read as `home`: another machine's, for a
/// path from its config.
pub fn expand_home_in(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if path == "~" => home.to_path_buf(),
        None => PathBuf::from(path),
    }
}

fn default_poll_secs() -> u64 {
    60
}

impl RawConfig {
    /// Deserialize `config.toml` text into the pure file schema.
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    /// Validate a parsed TOML config into a runtime `Config` and collected load warnings.
    pub fn validate(self, rules: &dyn ForgeValidationRules) -> LoadedConfig {
        self.validate_with_credentials(rules, Ok(&Credentials::default()))
    }

    fn validate_with_credentials(
        self,
        rules: &dyn ForgeValidationRules,
        credentials: Result<&Credentials, &String>,
    ) -> LoadedConfig {
        if !self.project.is_empty() {
            return LoadedConfig {
                config: Config::fallback(),
                warnings: vec![
                    "config.toml: [[project]] is no longer read; declare each repository as [[repo]] with github = \"owner/repo\". The file was not loaded."
                        .to_string(),
                ],
            };
        }
        let mut warnings = Vec::new();
        let raw_repos = self.repo;
        let raw_knowledge = self.knowledge;
        let raw_forge = self.forge;
        if raw_forge.default_provider.is_some() {
            warnings.push(
                "config.toml: [forge] default_provider is deprecated and ignored; set default = true on the forge provider table instead"
                    .to_string(),
            );
        }
        if self.agent.default_provider.is_some() {
            warnings.push(
                "config.toml: [agent] default_provider is deprecated and ignored; configure a backend under [agent], [agent.codex], [agent.gemini], or [agent.opencode]"
                    .to_string(),
            );
        }
        let mut config = Config {
            token: self.token,
            poll_interval_secs: self.poll_interval_secs,
            agent: self.agent.into_agent(),
            github_host: self.github_host,
            forge: ForgeSection {
                providers: raw_forge
                    .providers
                    .into_iter()
                    .map(|(id, p)| (id, p.into_provider()))
                    .collect(),
                ..ForgeSection::default()
            },
            clone_root: self.clone_root,
            worktrees_dir: self.worktrees_dir,
            repo: Vec::new(),
            knowledge: Vec::new(),
            work: self.work,
            prompts: self.prompts,
            lsp: self.lsp,
            display: self.display,
            ui: self.ui,
            voice: self.voice,
            keybindings: self.keybindings,
            remote: self.remote,
        };
        match credentials {
            Ok(credentials) => {
                for (name, provider) in &mut config.forge.providers {
                    if let Ok(id) = ForgeId::new(name) {
                        provider.connection.auth.saved_token = credentials.get(&id).cloned();
                    }
                }
            }
            Err(error) => {
                // We cannot tell which declared accounts own a saved token.
                // Preserve their routing and never hand them another identity.
                config.forge.private_auth.extend(
                    config
                        .forge
                        .providers
                        .keys()
                        .map(|id| id.to_ascii_lowercase()),
                );
                tracing::warn!("{error}");
                warnings.push(error.clone());
            }
        }
        config.validate_forges(rules, &mut warnings);
        config.keep_well_formed_repos(raw_repos, rules, &mut warnings);
        if let Some(id) = &mut config.agent.summary_provider {
            if let Some(backend) = crate::AgentBackend::parse(id) {
                *id = backend.name().to_owned();
            } else {
                warnings.push(format!(
                    "config.toml: [agent] summary_provider {id:?} is unavailable; choose claude-code, codex, gemini, or opencode"
                ));
            }
        }
        if let Some(id) = &mut config.agent.review_consolidation_provider {
            if let Some(backend) = crate::AgentBackend::parse(id) {
                *id = backend.name().to_owned();
            } else {
                warnings.push(format!(
                    "config.toml: [agent] review_consolidation_provider {id:?} is unavailable; choose claude-code, codex, gemini, or opencode"
                ));
            }
        }
        for (id, entry) in &config.agent.providers {
            warnings.push(format!(
                "config.toml: [agent.providers.{id}] adapter {:?} is unavailable; configure an installed CLI under [agent], [agent.codex], [agent.gemini], or [agent.opencode]",
                entry.adapter
            ));
        }
        let hosts = config.host_specs();
        let mut seen = std::collections::HashSet::new();
        for raw in raw_knowledge {
            let mut repo_warnings = Vec::new();
            let result = validate_knowledge_dir(&raw.dir)
                .and_then(|()| {
                    raw.repos
                        .as_deref()
                        .map(|repos| {
                            if repos.is_empty() {
                                return Ok(Vec::new());
                            }
                            let mut valid = Vec::with_capacity(repos.len());
                            let mut first_error = None;
                            for entry in repos {
                                match parse_user_repo_input(entry, &hosts) {
                                    Ok(key) => valid.push(key),
                                    Err(err) => {
                                        let problem = format!(
                                            "skipped repo {entry:?} ({err})"
                                        );
                                        if first_error.is_none() {
                                            first_error = Some(format!(
                                                "Use owner/repo for GitHub, host/group/path for another forge, or local/name for a local repository: {entry:?} ({err})"
                                            ));
                                        }
                                        repo_warnings.push(problem);
                                    }
                                }
                            }
                            if valid.is_empty() {
                                Err(first_error.unwrap_or_default())
                            } else {
                                Ok(valid)
                            }
                        })
                        .transpose()
                })
                .and_then(|repos| {
                    if !seen.insert(raw.dir.clone()) {
                        return Err("the directory appears twice".into());
                    }
                    Ok(KnowledgeSource {
                        dir: raw.dir.clone(),
                        repos,
                    })
                });
            match result {
                Ok(source) => {
                    for problem in repo_warnings {
                        warnings.push(format!(
                            "config.toml: [[knowledge]] dir = {:?} {problem}",
                            raw.dir
                        ));
                    }
                    config.knowledge.push(source);
                }
                Err(problem) => warnings.push(format!(
                    "config.toml: [[knowledge]] dir = {:?} was skipped: {problem}",
                    raw.dir
                )),
            }
        }
        warnings.extend(config.display.keep_in_range());
        if config.work.approvals == Approvals::Never {
            config.work.approvals = Approvals::Auto;
            warnings.push(
                "config.toml: [work] approvals = \"never\" was read as \"auto\"; set it under a repository's [repo.work] instead"
                    .to_string(),
            );
        }
        if config.work.approval_timeout_mins == Some(0) {
            config.work.approval_timeout_mins = None;
            warnings.push(
                "config.toml: [work] approval_timeout_mins = 0 was left out; a request needs at least a minute to be answered"
                    .to_string(),
            );
        }
        LoadedConfig { config, warnings }
    }
}

impl Config {
    pub fn load() -> Self {
        Self::load_with(&BuiltinForgeValidationRules)
    }

    pub fn load_with(rules: &dyn ForgeValidationRules) -> Self {
        Self::load_loaded_with(rules).config
    }

    /// Load the default config file alongside any load warnings.
    pub fn load_loaded() -> LoadedConfig {
        Self::load_loaded_with(&BuiltinForgeValidationRules)
    }

    /// Load the default config file alongside any load warnings using `rules`.
    pub fn load_loaded_with(rules: &dyn ForgeValidationRules) -> LoadedConfig {
        let Some(path) = config_path() else {
            return LoadedConfig {
                config: Self::fallback(),
                warnings: Vec::new(),
            };
        };
        Self::load_loaded_from_with(&path, rules)
    }

    /// The config in `path`, or the defaults when it cannot be read.
    pub fn load_from(path: &Path) -> Self {
        Self::load_loaded_from(path).config
    }

    /// Read and validate `path`, returning fallback defaults if missing or malformed.
    pub fn load_loaded_from(path: &Path) -> LoadedConfig {
        Self::load_loaded_from_with(path, &BuiltinForgeValidationRules)
    }

    /// Read and validate `path` using `rules`, returning fallback defaults if missing or malformed.
    pub fn load_loaded_from_with(path: &Path, rules: &dyn ForgeValidationRules) -> LoadedConfig {
        match Self::read_loaded_with(path, rules) {
            Ok(loaded) => loaded,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "ignoring unreadable config");
                LoadedConfig {
                    config: Self::fallback(),
                    warnings: Vec::new(),
                }
            }
        }
    }

    /// The config in `path`, or why it can't be had.
    pub fn read(path: &Path) -> Result<Self, String> {
        Self::read_loaded(path).map(|loaded| loaded.config)
    }

    /// Read and validate the config in `path`, returning both the runtime config
    /// and all load warnings.
    pub fn read_loaded(path: &Path) -> Result<LoadedConfig, String> {
        Self::read_loaded_with(path, &BuiltinForgeValidationRules)
    }

    /// Read and validate the config in `path` using `rules`.
    pub fn read_loaded_with(
        path: &Path,
        rules: &dyn ForgeValidationRules,
    ) -> Result<LoadedConfig, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse_text_with_credentials(&text, path, rules),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(LoadedConfig {
                config: Self::fallback(),
                warnings: Vec::new(),
            }),
            Err(e) => Err(format!("can't read {}: {e}", path.display())),
        }
    }

    /// Load one repository declaration using the forge definitions from its file.
    pub(crate) fn parse_repo_block(&self, text: &str) -> Option<RepoConfig> {
        self.parse_repo_block_with_rules(text, &BuiltinForgeValidationRules)
    }

    /// Load one repository declaration using the forge definitions from this
    /// config and caller-supplied `rules`.
    pub fn parse_repo_block_with_rules(
        &self,
        text: &str,
        rules: &dyn ForgeValidationRules,
    ) -> Option<RepoConfig> {
        let forges = self.resolved_forges();
        Self::parse_repo_block_with_skipped(text, &forges, &self.forge.skipped_providers, rules)
            .ok()
    }

    /// Load one repository declaration against explicit forge definitions and validation rules.
    pub fn parse_repo_block_with(
        block: &str,
        forges: &[ForgeConfig],
        rules: &dyn ForgeValidationRules,
    ) -> Result<RepoConfig, String> {
        Self::parse_repo_block_with_skipped(block, forges, &[], rules)
    }

    fn parse_repo_block_with_skipped(
        text: &str,
        forges: &[ForgeConfig],
        skipped_providers: &[(String, String)],
        rules: &dyn ForgeValidationRules,
    ) -> Result<RepoConfig, String> {
        let block: RawRepoBlock = toml::from_str(text).map_err(|e| e.message().to_string())?;
        let [raw_entry] = block
            .repo
            .try_into()
            .map_err(|_| "expected a single [[repo]] entry".to_string())?;
        let mut kept = Vec::new();
        let mut warnings = Vec::new();
        validate_repo_entry(
            raw_entry,
            forges,
            skipped_providers,
            None,
            &mut kept,
            rules,
            &mut warnings,
        );
        let [entry] = kept.try_into().map_err(|_| {
            warnings
                .into_iter()
                .next()
                .unwrap_or_else(|| "invalid [[repo]] entry".to_string())
        })?;
        Ok(entry)
    }

    /// The text of a config file as a config, or one line saying where and
    /// why it doesn't parse.
    pub fn parse_text(text: &str) -> Result<Self, String> {
        Self::parse_text_loaded(text).map(|loaded| loaded.config)
    }

    /// Parse and validate `text`, formatting any TOML syntax/type error on one line.
    pub fn parse_text_loaded(text: &str) -> Result<LoadedConfig, String> {
        Self::parse_text_loaded_with(text, &BuiltinForgeValidationRules)
    }

    /// Parse and validate `text` using `rules`, formatting any TOML syntax/type error on one line.
    pub fn parse_text_loaded_with(
        text: &str,
        rules: &dyn ForgeValidationRules,
    ) -> Result<LoadedConfig, String> {
        Self::parse_loaded_with(text, rules)
            .map_err(|e| toml_error_line(text, e.span(), e.message()))
    }

    /// Parse engine config with the credentials stored next to its on-disk path.
    pub fn parse_text_with_credentials(
        text: &str,
        path: &Path,
        rules: &dyn ForgeValidationRules,
    ) -> Result<LoadedConfig, String> {
        let credentials = Credentials::read(&credentials_path(path));
        Self::parse_with_store(text, rules, credentials.as_ref())
    }

    pub(crate) fn parse_with_store(
        text: &str,
        rules: &dyn ForgeValidationRules,
        credentials: Result<&Credentials, &String>,
    ) -> Result<LoadedConfig, String> {
        let raw =
            RawConfig::parse(text).map_err(|e| toml_error_line(text, e.span(), e.message()))?;
        Ok(raw.validate_with_credentials(rules, credentials))
    }

    /// Parse and validate `text` into runtime config, ignoring load warnings.
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        Self::parse_loaded(text).map(|loaded| loaded.config)
    }

    /// Parse and validate `text` using the built-in forge validation rules.
    pub fn parse_loaded(text: &str) -> Result<LoadedConfig, toml::de::Error> {
        Self::parse_loaded_with(text, &BuiltinForgeValidationRules)
    }

    /// Parse and validate `text` using caller-supplied forge validation rules.
    pub fn parse_loaded_with(
        text: &str,
        rules: &dyn ForgeValidationRules,
    ) -> Result<LoadedConfig, toml::de::Error> {
        RawConfig::parse(text).map(|raw| raw.validate(rules))
    }

    fn validate_forges(&mut self, rules: &dyn ForgeValidationRules, warnings: &mut Vec<String>) {
        if let Some(host) = self.github_host.take() {
            match RepoKey::normalize_host(host.trim()) {
                Ok(host) if host != crate::id::LOCAL_HOST => self.github_host = Some(host),
                _ => warnings.push(format!(
                    "config.toml: invalid github_host {host:?} was skipped"
                )),
            }
        }
        let mut declared_ids = BTreeSet::new();
        let collisions: BTreeSet<_> = self
            .forge
            .providers
            .keys()
            .filter_map(|raw| ForgeId::new(raw).ok())
            .filter(|id| !declared_ids.insert(id.clone()))
            .collect();
        let mut owners = BTreeMap::new();
        let mut defaults = BTreeMap::new();
        for (raw_id, mut provider) in std::mem::take(&mut self.forge.providers) {
            let host = RepoKey::normalize_host(provider.connection.host.trim())
                .unwrap_or_else(|_| provider.connection.host.trim().to_ascii_lowercase());
            let result = ForgeId::new(&raw_id)
                .map_err(|e| e.to_string())
                .and_then(|id| {
                    if collisions.contains(&id) {
                        return Err(format!("provider id {id} has multiple spellings. Every declaration of this id is unavailable"));
                    }
                    provider.normalize(rules)?;
                    if provider.routing.default {
                        if let Some(other) = defaults.get(&host) {
                            return Err(format!(
                                "providers {id} and {other} both claim the default for {host}. Fallback routing is unavailable"
                            ));
                        }
                    }
                    for owner in &provider.routing.owners {
                        if let Some(other) = owners.get(&(host.clone(), owner.clone())) {
                            return Err(format!(
                                "providers {id} and {other} both claim owner {owner:?} on {host}. This owner needs an explicit repository route"
                            ));
                        }
                    }
                    Ok(id)
                });
            let id = match result {
                Ok(id) => id.as_str().to_owned(),
                Err(reason) => {
                    warnings.push(format!(
                        "config.toml: [forge.providers.{raw_id}] was skipped: {reason}"
                    ));
                    if RepoKey::normalize_host(&host).is_ok() {
                        let rejected = self.forge.rejected_routes.entry(host.clone()).or_default();
                        rejected.default |= provider.routing.default;
                        rejected.requests_ambient_auth |= provider.requests_ambient_auth();
                        rejected.owners.extend(
                            provider
                                .routing
                                .owners
                                .iter()
                                .filter(|owner| valid_path_segment(owner))
                                .map(|owner| owner.to_ascii_lowercase()),
                        );
                    }
                    self.forge
                        .rejected_token_env
                        .extend(provider.connection.auth.token_env);
                    if let Some(token) = provider.connection.auth.token {
                        self.forge.rejected_tokens.push(WriteOnlyToken::new(token));
                    }
                    if let Some(saved) = provider.connection.auth.saved_token {
                        self.forge.rejected_tokens.push(saved);
                    }
                    if let Some(username) = provider.connection.auth.basic_username {
                        self.forge.rejected_usernames.push(username);
                    }
                    self.forge
                        .rejected_endpoints
                        .extend(provider.connection.api_url);
                    self.forge
                        .rejected_endpoints
                        .extend(provider.connection.graphql_url);
                    if let Some(tls) = provider.connection.tls {
                        self.forge.rejected_paths.extend(tls.ca_cert);
                        self.forge.rejected_paths.extend(tls.client_cert);
                        self.forge.rejected_paths.extend(tls.client_key);
                    }
                    self.forge.skipped_providers.push((raw_id, host));
                    continue;
                }
            };
            if provider.routing.default {
                defaults.insert(host.clone(), id.clone());
            }
            for owner in &provider.routing.owners {
                owners.insert((host.clone(), owner.clone()), id.clone());
            }
            // Keep the route when transport construction will fail. A broken
            // identity must not inherit a sibling account or a synthesized one.
            if provider
                .connection
                .tls
                .as_ref()
                .is_some_and(|tls| tls.client_cert.is_some() != tls.client_key.is_some())
            {
                warnings.push(format!("config.toml: [forge.providers.{id}.tls] client_cert and client_key must be configured together; the connection is unavailable"));
            }
            if provider.connection.auth.token.is_some()
                || provider.connection.auth.saved_token.is_some()
            {
                self.forge.private_auth.insert(id.clone());
            }
            self.forge.providers.insert(id, provider);
        }
        for (id, provider) in &self.forge.providers {
            let connection = &provider.connection;
            if provider.requests_ambient_auth()
                && !self.forge.private_auth.contains(id)
                && self.ambient_auth_owner(connection.kind, &connection.host) != Some(id)
            {
                warnings.push(format!("config.toml: [forge.providers.{id}] needs its own auth on shared host {}. This account is unavailable", connection.host));
            }
        }
    }

    fn keep_well_formed_repos(
        &mut self,
        raw_repos: Vec<RawRepoConfig>,
        rules: &dyn ForgeValidationRules,
        warnings: &mut Vec<String>,
    ) {
        let forges = self.resolved_forges();
        let skipped = self.forge.skipped_providers.clone();
        let mut unavailable = std::mem::take(&mut self.forge.unavailable_repos);
        let mut kept = Vec::new();
        for raw in raw_repos {
            validate_repo_entry(
                raw,
                &forges,
                &skipped,
                Some(&mut unavailable),
                &mut kept,
                rules,
                warnings,
            );
        }
        self.forge.unavailable_repos = unavailable;
        self.repo = kept;
    }

    fn fallback() -> Self {
        Config {
            token: None,
            poll_interval_secs: default_poll_secs(),
            agent: AgentConfig::default(),
            github_host: None,
            forge: ForgeSection::default(),
            clone_root: None,
            worktrees_dir: None,
            repo: Vec::new(),
            knowledge: Vec::new(),
            work: WorkDefaults::default(),
            prompts: PromptsConfig::default(),
            lsp: LspConfig::default(),
            display: DisplayConfig::default(),
            ui: UiConfig::default(),
            voice: VoiceConfig::default(),
            keybindings: BTreeMap::new(),
            remote: RemoteConfig::default(),
        }
    }

    /// Build a redacted, settings-safe snapshot for wire transport and client UI views.
    pub fn to_client_config(&self) -> ClientConfig {
        let providers = self
            .forge
            .providers
            .iter()
            .map(|(id, provider)| {
                let mut redacted = provider.clone();
                redacted.connection.auth.token = None;
                redacted.connection.auth.saved_token = None;
                (id.clone(), redacted)
            })
            .collect();
        ClientConfig {
            poll_interval_secs: self.poll_interval_secs,
            agent: self.agent.redacted_for_wire(),
            github_host: self.github_host.clone(),
            forge: ClientForgeSection {
                providers,
                saved_token_accounts: self
                    .forge
                    .providers
                    .iter()
                    .filter(|(_, p)| p.connection.auth.saved_token.is_some())
                    .filter_map(|(id, _)| ForgeId::new(id).ok())
                    .collect(),
                config_token_accounts: self
                    .forge
                    .providers
                    .iter()
                    .filter(|(_, p)| p.connection.auth.token.is_some())
                    .filter_map(|(id, _)| ForgeId::new(id).ok())
                    .collect(),
                cli_sign_in_accounts: self
                    .resolved_forges()
                    .into_iter()
                    .filter(|provider| provider.connection.ambient_discovery)
                    .map(|provider| provider.id)
                    .collect(),
            },
            clone_root: self.clone_root.clone(),
            worktrees_dir: self.worktrees_dir.clone(),
            repo: self.repo.clone(),
            knowledge: self.knowledge.clone(),
            work: self.work.clone(),
            prompts: self.prompts.clone(),
            lsp: self.lsp.clone(),
            display: self.display.clone(),
            ui: self.ui.clone(),
            voice: self.voice.clone(),
            keybindings: self.keybindings.clone(),
            remote: self.remote.clone(),
        }
    }
}

fn validate_repo_entry(
    mut raw: RawRepoConfig,
    forges: &[ForgeConfig],
    skipped_providers: &[(String, String)],
    unavailable_repos: Option<&mut BTreeSet<RepoKey>>,
    kept: &mut Vec<RepoConfig>,
    rules: &dyn ForgeValidationRules,
    warnings: &mut Vec<String>,
) {
    let roots = std::mem::take(&mut raw.roots);
    let mut r = RepoConfig::from_raw(raw);
    match (&r.root, roots.as_slice()) {
        (_, []) => {}
        (Some(root), _) => warnings.push(format!(
            "config.toml: [[repo]] root = {root:?} also has roots = {roots:?}, which was not read"
        )),
        (None, [only]) => r.root = Some(only.clone()),
        (None, [first, ..]) => {
            warnings.push(format!(
                "config.toml: [[repo]] roots = {roots:?} was read as root = {first:?}; a repository has one root now"
            ));
            r.root = Some(first.clone());
        }
    }
    if r.github.is_none()
        && r.forge.is_none()
        && r.path.is_none()
        && r.name.as_deref().is_some_and(|n| n.contains('/'))
    {
        let old = r.name.take().unwrap_or_default();
        warnings.push(format!(
            "config.toml: [[repo]] name = {old:?} was read as github = {old:?}; the key is now github, and name is what the sidebar shows"
        ));
        r.github = Some(old);
    }
    if let (Some(id), Some(path)) = (&r.forge, &r.path) {
        let rejected = skipped_providers
            .iter()
            .filter(|(skipped, _)| skipped.eq_ignore_ascii_case(id))
            .map(|(_, host)| host);
        let mut rejected = rejected.peekable();
        if rejected.peek().is_some() {
            if let Some(unavailable) = unavailable_repos {
                unavailable.extend(rejected.filter_map(|host| RepoKey::new(host, path).ok()));
            }
            warnings.push(format!(
                "config.toml: {} names a rejected forge {id:?}; the repository is unavailable",
                r.label()
            ));
            return;
        }
    }
    if r.github.is_some() && (r.forge.is_some() || r.path.is_some()) {
        warnings.push(format!(
            "config.toml: {} sets both github and forge/path; the entry was skipped",
            r.label()
        ));
        return;
    }
    if let Some(github) = r.github.as_deref().filter(|g| !is_full_name(g)) {
        warnings.push(format!(
            "config.toml: [[repo]] github = {github:?} is not owner/repo; the entry was skipped"
        ));
        return;
    }
    if r.github.as_deref().is_some_and(is_local) {
        warnings.push(format!(
            "config.toml: {} has the owner {LOCAL_OWNER}, which is reserved for repositories with no GitHub remote; the entry was skipped",
            r.label()
        ));
        return;
    }
    if let Some(github) = &r.github {
        match RepoKey::github(github) {
            Ok(key) => {
                r.github = Some(key.path().to_owned());
                r.identity = Some(key);
            }
            Err(error) => {
                warnings.push(format!("config.toml: {} was skipped: {error}", r.label()));
                return;
            }
        }
    }
    match (r.forge.as_deref(), r.path.as_deref()) {
        (Some(forge_id), Some(path)) => {
            let Some(forge) = forges
                .iter()
                .find(|f| f.id.as_str().eq_ignore_ascii_case(forge_id))
            else {
                warnings.push(format!(
                    "config.toml: {} names unknown forge {forge_id:?}; the entry was skipped",
                    r.label()
                ));
                return;
            };
            if !rules.validate_repo_path(forge.connection.kind, path) {
                warnings.push(format!(
                    "config.toml: [[repo]] path = {path:?} is not a valid repository path; the entry was skipped"
                ));
                return;
            }
            match RepoKey::new(&forge.connection.host, path) {
                Ok(key) => {
                    r.identity = Some(key.clone());
                    r.forge = Some(forge.id.as_str().to_owned());
                    r.path = Some(key.path().to_owned());
                }
                Err(error) => {
                    warnings.push(format!("config.toml: {} was skipped: {error}", r.label()));
                    return;
                }
            }
        }
        (Some(_), None) | (None, Some(_)) => {
            warnings.push(format!(
                "config.toml: {} must set both forge and path together; the entry was skipped",
                r.label()
            ));
            return;
        }
        (None, None) => {}
    }
    if r.github.is_none() && r.identity.is_none() && r.root.is_none() {
        warnings.push(format!(
            "config.toml: {} has neither github nor root, so there is nothing to identify or scan; the entry was skipped",
            r.label()
        ));
        return;
    }
    if r.github.is_none() && r.forge.is_none() && r.root.is_some() && r.local_key().is_none() {
        let rejected = r.name.take();
        let fallback = r.display_name();
        let reason = match rejected {
            Some(name) => format!("has an invalid local name {name:?}"),
            None => "has no usable directory basename".to_string(),
        };
        let action = if fallback.is_empty() {
            "set name to identify this checkout when it has no recognized remote".to_string()
        } else {
            format!("using its directory basename {fallback:?}")
        };
        warnings.push(format!("config.toml: {} {reason}; {action}", r.label()));
    }
    if let Some(first) = kept
        .iter()
        .find(|k| k.identity().zip(r.identity()).is_some_and(|(a, b)| a == b))
    {
        warnings.push(format!(
            "config.toml: {} repeats {}; the later entry was skipped",
            r.label(),
            first.label()
        ));
        return;
    }
    let name = r.display_name();
    if let Some(first) = kept
        .iter()
        .find(|k| !name.is_empty() && k.display_name().eq_ignore_ascii_case(&name))
    {
        warnings.push(format!(
            "config.toml: {} and {} would both show as {name:?}; give one of them a name. The later entry was skipped",
            r.label(),
            first.label()
        ));
        return;
    }
    let root = r.root_path();
    let label = r.label();
    r.work.write.retain(
        |entry| match refused_write(&expand_home(entry), root.as_deref()) {
            Some(why) => {
                warnings.push(format!(
                    "config.toml: {label} [repo.work] write = {entry:?} was left out: {why}"
                ));
                false
            }
            None => true,
        },
    );
    kept.push(r);
}

/// A TOML error as one line, `line 3: expected ...`, for a notice or a
/// banner. Both toml and toml_edit render a multi-line snippet, which reads
/// badly anywhere but a terminal.
pub fn toml_error_line(text: &str, span: Option<std::ops::Range<usize>>, message: &str) -> String {
    let message = message.trim();
    match span {
        Some(span) => {
            let at = span.start.min(text.len());
            let line = text.as_bytes()[..at]
                .iter()
                .filter(|&&b| b == b'\n')
                .count()
                + 1;
            format!("line {line}: {message}")
        }
        None => message.to_string(),
    }
}

/// Perch's data directory: `$PERCH_HOME`, else `~/.perch`.
///
/// Under it: `config.toml`, `credentials.toml`, `perch.db`, `avatars/`, `repos/`, `homes/`,
/// `updates/`, and `worktrees/` by default.
pub fn perch_home() -> PathBuf {
    match std::env::var_os("PERCH_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => expand_home(&dir.to_string_lossy()),
        None => home_dir().join(".perch"),
    }
}

pub fn config_path() -> Option<PathBuf> {
    Some(perch_home().join("config.toml"))
}

/// The engine-owned forge tokens stored beside this configuration file.
pub fn credentials_path(config: &Path) -> PathBuf {
    config.with_file_name("credentials.toml")
}

/// The home, made if it is not there yet.
pub fn data_dir() -> Option<PathBuf> {
    let dir = perch_home();
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

pub fn db_path() -> Option<PathBuf> {
    Some(data_dir()?.join("perch.db"))
}

pub fn avatar_dir() -> Option<PathBuf> {
    let dir = data_dir()?.join("avatars");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appending_a_routed_root_preserves_its_account_and_checks_the_current_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let root = dir.path().join("my repo");
        std::fs::write(
            &config,
            r#"
[forge.providers.personal]
kind = "gitlab"
host = "gl.internal"
default = true
[forge.providers.work]
kind = "gitlab"
host = "gl.internal"
"#,
        )
        .unwrap();
        let work = ForgeId::new("work").unwrap();
        let key = RepoKey::new("gl.internal", "a/b/repo").unwrap();
        append_routed_repo(&config, &root, Some((&work, &key))).unwrap();
        let saved = std::fs::read_to_string(&config).unwrap();
        let parsed = Config::parse(&saved).unwrap();
        assert_eq!(parsed.forge_for_repo(&key).unwrap().id, work);
        assert_eq!(parsed.entry(&key).unwrap().root_path(), Some(root.clone()));
        let other = RepoKey::new("another.host", key.path()).unwrap();
        assert!(append_routed_repo(&config, &root, Some((&work, &other))).is_err());
        assert!(append_routed_repo(&config, &root, Some((&work, &key))).is_err());
        assert_eq!(std::fs::read_to_string(&config).unwrap(), saved);
    }

    #[test]
    fn knowledge_sources_are_opt_in_and_keep_their_repository_scope() {
        let LoadedConfig { config, warnings } = Config::parse_text_loaded(
            r#"
[[knowledge]]
dir = "discord/slatedb"
repos = ["SlateDB/SlateDB", "local/widgets"]

[[knowledge]]
dir = "notes"

[[knowledge]]
dir = "disabled"
repos = []

[[knowledge]]
dir = "discord//slatedb/"

[[knowledge]]
dir = "Perch/repos"

[[knowledge]]
dir = "reviews"

[[knowledge]]
dir = "discord/../../outside"

[[knowledge]]
dir = "/outside"

[[knowledge]]
dir = "invalid-repo"
repos = ["*"]
"#,
        )
        .unwrap();
        assert_eq!(warnings.len(), 6, "{warnings:?}");
        let [discord, notes, disabled] = config.knowledge.as_slice() else {
            panic!("{:?}", config.knowledge);
        };
        assert_eq!(discord.dir, Path::new("discord/slatedb"));
        assert!(discord.applies_to(&RepoKey::github("slatedb/slatedb").unwrap()));
        assert!(discord.applies_to(&RepoKey::new("github.com", "SLATEDB/slatedb").unwrap()));
        assert!(!discord.applies_to(&RepoKey::new("git.example", "SlateDB/SlateDB").unwrap()));
        assert!(discord.applies_to(&RepoKey::local("widgets").unwrap()));
        assert!(!discord.applies_to(&RepoKey::github("perch-code/perch").unwrap()));
        assert!(notes.applies_to(&RepoKey::github("perch-code/perch").unwrap()));
        assert!(!disabled.applies_to(&RepoKey::github("perch-code/perch").unwrap()));

        // Host-aware knowledge repos resolve GitLab paths when configured and reject unknown hosts.
        let gl = Config::parse_text_loaded(
            r#"
[forge.providers.lab]
kind = "gitlab"
host = "gitlab.example"

[[knowledge]]
dir = "nested"
repos = ["gitlab.example/team/sub/project"]

[[knowledge]]
dir = "unconfigured-nested"
repos = ["group/sub/project"]
"#,
        )
        .unwrap();
        assert_eq!(gl.warnings.len(), 1, "{:?}", gl.warnings);
        assert_eq!(gl.config.knowledge.len(), 1);
        assert!(gl.config.knowledge[0]
            .applies_to(&RepoKey::new("gitlab.example", "team/sub/project").unwrap()));

        // Partial valid + unresolvable repo entries keep valid entries and warn on the bad one.
        let partial = Config::parse_text_loaded(
            r#"
[forge.providers.lab]
kind = "gitlab"
host = "gitlab.example"

[[knowledge]]
dir = "mixed"
repos = ["gitlab.example/team/sub/project", "gone.example/other/repo"]
"#,
        )
        .unwrap();
        assert_eq!(partial.warnings.len(), 1, "{:?}", partial.warnings);
        assert_eq!(partial.config.knowledge.len(), 1);
        assert!(partial.config.knowledge[0]
            .applies_to(&RepoKey::new("gitlab.example", "team/sub/project").unwrap()));
    }

    /// A command spelled out is run as given. With none, or an empty one,
    /// the app runs its own engine. What a file from before still says of
    /// which `perchd` to send is read past.
    #[test]
    fn remote_reads_old_and_new_files() {
        let remote = |text: &str| Config::parse_text(text).unwrap().remote;
        let old = remote("[remote]\nhost = \"halo\"\ncommand = \"perchd bridge\"\n");
        assert_eq!(old.host(), Some("halo"));
        assert_eq!(old.command(), Some("perchd bridge"));
        assert_eq!(remote("[remote]\nhost = \"halo\"\n").command(), None);
        assert_eq!(remote("[remote]\ncommand = \"  \"\n").command(), None);
        let before = remote(
            "[remote]\nhost = \"halo\"\nperchd = \"~/Downloads/perchd\"\nperchd_on_host = \"~/code/perch/target/debug/perchd\"\n",
        );
        assert_eq!(before.host(), Some("halo"));
        assert_eq!(before.command(), None);
        for (written, host) in [
            ("ssh://chris@halo:2222", "chris@halo:2222"),
            ("ssh://halo/", "halo"),
            (" chris@halo:2222 ", "chris@halo:2222"),
        ] {
            let config = remote(&format!("[remote]\nhost = {written:?}\n"));
            assert_eq!(config.host(), Some(host));
        }
        assert_eq!(remote("[remote]\nhost = \"ssh://\"\n").host(), None);
        assert_eq!(remote(""), RemoteConfig::default());
    }

    #[test]
    fn a_repository_is_appended_and_the_file_before_it_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("perch").join("config.toml");

        append_repo(&path, Path::new("/srv/notes")).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        assert_eq!(first, "[[repo]]\nroot = \"/srv/notes\"\n");

        let mine = "# mine\npoll_interval_secs = 30\n\n[agent]\nmodel = \"opus\"";
        std::fs::write(&path, mine).unwrap();
        append_repo(&path, &home_dir().join("Code").join("wid\"gets")).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(mine), "{text}");
        assert!(
            text.ends_with("\n\n[[repo]]\nroot = '~/Code/wid\"gets'\n"),
            "{text}"
        );
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.poll_interval_secs, 30);
        assert_eq!(config.agent.model, "opus");
        assert_eq!(config.repo.len(), 1);
        assert_eq!(
            config.repo[0].root_path(),
            Some(home_dir().join("Code").join("wid\"gets"))
        );
    }

    #[test]
    fn a_repository_is_taken_out_with_its_tables_and_comments_and_the_rest_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = "# mine\npoll_interval_secs = 30\n\n[[repo]]\ngithub = \"a/one\"\n\n# the notes\n[[repo]]\nroot = \"/srv/notes\"\n[repo.work]\napprovals = \"ask\"\n\n# about two\n[[repo]]\ngithub = \"a/two\"\n\n[agent]\nmodel = \"opus\"\n";
        std::fs::write(&path, text).unwrap();
        let notes = Config::parse(text).unwrap().repo[1].clone();

        assert!(remove_repo(&path, &notes).unwrap());
        let left = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            left,
            "# mine\npoll_interval_secs = 30\n\n[[repo]]\ngithub = \"a/one\"\n\n# about two\n[[repo]]\ngithub = \"a/two\"\n\n[agent]\nmodel = \"opus\"\n"
        );
        let config = Config::parse(&left).unwrap();
        assert_eq!(
            config.declared(),
            [
                RepoKey::github("a/one").unwrap(),
                RepoKey::github("a/two").unwrap(),
            ]
        );
        assert_eq!(config.agent.model, "opus");

        // Gone already: nothing reads as it, and the file is left alone.
        assert!(!remove_repo(&path, &notes).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), left);
    }

    #[test]
    fn remove_repo_matches_both_forge_and_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let first = "[forge.providers.team]\nkind = 'gitlab'\nhost = 'work.example'\n\n[[repo]]\nforge = 'team'\npath = 'a/group/one'\n";
        let text = format!("{first}\n# two\n[[repo]]\nforge = 'team'\npath = 'a/group/two'\n[repo.work]\ntrust = true\n");
        std::fs::write(&path, &text).unwrap();
        let two = Config::parse(&text).unwrap().repo.remove(1);

        let mut other_forge = two.clone();
        other_forge.forge = Some("other".into());
        assert!(!remove_repo(&path, &other_forge).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert!(remove_repo(&path, &two).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), first);
    }

    #[test]
    fn the_last_repository_goes_without_leaving_blank_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[[repo]]\ngithub = \"a/one\"\n\n[[repo]]\nname = \"a/two\"\n\n",
        )
        .unwrap();
        // A `name = "owner/repo"` from before `github` reads as the github.
        let two = Config::parse(&std::fs::read_to_string(&path).unwrap())
            .unwrap()
            .repo[1]
            .clone();
        assert_eq!(two.github.as_deref(), Some("a/two"));

        assert!(remove_repo(&path, &two).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[[repo]]\ngithub = \"a/one\"\n"
        );
        let one = Config::parse("[[repo]]\ngithub = \"A/One\"\n")
            .unwrap()
            .repo[0]
            .clone();
        assert!(remove_repo(&path, &one).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }

    #[test]
    fn taking_out_a_repository_lets_the_one_it_clashed_with_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = "[[repo]]\ngithub = \"alice/x\"\n\n[[repo]]\ngithub = \"bob/x\"\n";
        std::fs::write(&path, text).unwrap();
        // Both would show as "x", so only alice/x loads.
        let config = Config::parse(text).unwrap();
        assert_eq!(config.declared(), [RepoKey::github("alice/x").unwrap()]);
        let alice = config.repo[0].clone();

        assert!(remove_repo(&path, &alice).unwrap());
        let left = std::fs::read_to_string(&path).unwrap();
        assert_eq!(left, "[[repo]]\ngithub = \"bob/x\"\n");
        assert_eq!(
            Config::parse(&left).unwrap().declared(),
            [RepoKey::github("bob/x").unwrap()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn taking_out_a_repository_writes_through_a_symlinked_file() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles.toml");
        std::fs::write(
            &real,
            "[[repo]]\ngithub = \"a/one\"\n\n[[repo]]\ngithub = \"a/two\"\n",
        )
        .unwrap();
        let link = dir.path().join("config.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let two = Config::parse(&std::fs::read_to_string(&link).unwrap())
            .unwrap()
            .repo[1]
            .clone();

        assert!(remove_repo(&link, &two).unwrap());
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(&real).unwrap(),
            "[[repo]]\ngithub = \"a/one\"\n"
        );
    }

    #[test]
    fn work_approvals_are_automatic_unless_the_file_says_ask() {
        assert_eq!(Config::parse("").unwrap().work.approvals, Approvals::Auto);
        let ask = Config::parse("[work]\napprovals = \"ask\"\n").unwrap();
        assert_eq!(ask.work.approvals, Approvals::Ask);
    }

    #[test]
    fn never_asking_is_per_repository() {
        let LoadedConfig { config, warnings } = Config::parse_loaded(
            "[work]\napprovals = \"ask\"\n\n[[repo]]\ngithub = \"a/one\"\n[repo.work]\napprovals = \"never\"\n\n[[repo]]\ngithub = \"a/two\"\n",
        )
        .unwrap();
        assert_eq!(
            config.approvals_for(&RepoKey::github("a/one").unwrap()),
            Approvals::Never
        );
        assert_eq!(
            config.approvals_for(&RepoKey::github("A/One").unwrap()),
            Approvals::Never
        );
        assert_eq!(
            config.approvals_for(&RepoKey::github("a/two").unwrap()),
            Approvals::Ask
        );
        assert_eq!(
            config.approvals_for(&RepoKey::github("a/undeclared").unwrap()),
            Approvals::Ask
        );
        let table = config.approvals_table();
        for repo in ["a/one", "A/One", "a/two", "a/undeclared"] {
            let key = RepoKey::github(repo).unwrap();
            assert_eq!(table.for_repo(&key), config.approvals_for(&key), "{repo}");
        }
        assert!(warnings.is_empty(), "{warnings:?}");

        let LoadedConfig {
            config: global,
            warnings: global_warnings,
        } = Config::parse_loaded("[work]\napprovals = \"never\"\n").unwrap();
        assert_eq!(global.work.approvals, Approvals::Auto);
        assert_eq!(global_warnings.len(), 1, "{global_warnings:?}");
    }

    #[test]
    fn language_server_trust_is_per_repository() {
        let LoadedConfig { config, warnings } = Config::parse_loaded(
            "[[repo]]\ngithub = \"a/one\"\n[repo.lsp]\ntrust = true\n\n[[repo]]\ngithub = \"a/two\"\n[repo.work]\ntrust = true\n",
        )
        .unwrap();
        assert!(config.lsp_trusted(&RepoKey::github("a/one").unwrap()));
        assert!(config.lsp_trusted(&RepoKey::github("A/One").unwrap()));
        assert!(
            !config.lsp_trusted(&RepoKey::github("a/two").unwrap()),
            "[repo.work] trust is for agents"
        );
        assert!(!config.lsp_trusted(&RepoKey::github("a/undeclared").unwrap()));
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn the_approval_wait_is_read_and_zero_left_out() {
        assert_eq!(Config::parse("").unwrap().work.approval_timeout_mins, None);
        let set = Config::parse("[work]\napproval_timeout_mins = 30\n").unwrap();
        assert_eq!(set.work.approval_timeout_mins, Some(30));
        let LoadedConfig {
            config: zero,
            warnings,
        } = Config::parse_loaded("[work]\napproval_timeout_mins = 0\n").unwrap();
        assert_eq!(zero.work.approval_timeout_mins, None);
        assert!(
            warnings[0].contains("approval_timeout_mins = 0"),
            "{warnings:?}"
        );
    }

    #[test]
    fn work_settings_are_read_and_a_dangerous_write_left_out() {
        let text = r#"
[work]
branch_prefix = "chris/"

[[repo]]
root = "/srv/notes"

[repo.work]
write = ["~/.cargo/registry", "~", "/", "/srv/notes/.git/hooks", "/srv/notes/.git/..", "~/Code/../.perch"]
network = ["index.crates.io"]
"#;
        let LoadedConfig { config, warnings } = Config::parse_loaded(text).unwrap();
        assert_eq!(config.work.branch_prefix, "chris/");
        let work = &config.repo[0].work;
        assert_eq!(work.write, ["~/.cargo/registry"]);
        assert_eq!(work.write_paths(), [home_dir().join(".cargo/registry")]);
        assert_eq!(work.network, ["index.crates.io"]);
        assert_eq!(warnings.len(), 5, "{warnings:?}");
        assert!(
            warnings[0].contains("write = \"~\" was left out: it is or holds the home directory"),
            "{warnings:?}"
        );
        assert!(warnings[2].contains("/srv/notes/.git"), "{warnings:?}");
    }

    #[test]
    fn the_home_follows_the_variable_and_holds_everything() {
        // Set and unset in one test, since the variable is process-wide.
        std::env::set_var("PERCH_HOME", "/tmp/perch-test-home");
        assert_eq!(perch_home(), PathBuf::from("/tmp/perch-test-home"));
        assert_eq!(
            config_path(),
            Some(PathBuf::from("/tmp/perch-test-home/config.toml"))
        );
        std::env::set_var("PERCH_HOME", "~/elsewhere");
        assert_eq!(perch_home(), home_dir().join("elsewhere"));
        std::env::remove_var("PERCH_HOME");
        assert_eq!(perch_home(), home_dir().join(".perch"));
    }

    #[test]
    fn an_old_config_still_parses() {
        let c = Config::parse("poll_interval_secs = 30").unwrap();
        assert_eq!(c.poll_interval_secs, 30);
        assert!(c.repo.is_empty());
    }

    #[test]
    fn the_agent_section_defaults_and_overrides() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.agent.binary, "claude");
        assert_eq!(c.agent.model, "opus");
        assert_eq!(c.agent.effort, "high");
        assert_eq!(c.agent.models, vec!["fable", "opus", "sonnet", "haiku"]);
        assert_eq!(c.agent.max_concurrent_runs, 4);
        assert_eq!(c.agent.codex.max_concurrent_runs, 4);
        assert_eq!(c.agent.gemini.max_concurrent_runs, 4);
        assert_eq!(c.agent.opencode.max_concurrent_runs, 4);
        let c = Config::parse(
            "[agent]\nbinary = \"/opt/claude\"\neffort = \"low\"\nmax_concurrent_runs = 7",
        )
        .unwrap();
        assert_eq!(c.agent.binary, "/opt/claude");
        assert_eq!(c.agent.effort, "low");
        assert_eq!(c.agent.model, "opus");
        assert_eq!(c.agent.max_concurrent_runs, 7);
    }

    #[test]
    fn the_code_font_is_unset_unless_named() {
        assert_eq!(Config::fallback().ui.code_font, None);
        let c = Config::parse("[ui]\ncode_font = \"Fira Code\"").unwrap();
        assert_eq!(c.ui.code_font.as_deref(), Some("Fira Code"));
    }

    #[test]
    fn the_appearance_is_the_systems_unless_named() {
        assert_eq!(Config::fallback().ui.appearance, Appearance::System);
        let c = Config::parse("[ui]\nappearance = \"dark\"").unwrap();
        assert_eq!(c.ui.appearance, Appearance::Dark);
        let c = Config::parse("[ui]\nappearance = \"light\"").unwrap();
        assert_eq!(c.ui.appearance, Appearance::Light);
        assert!(Config::parse("[ui]\nappearance = \"dim\"").is_err());
    }

    #[test]
    fn keybindings_are_read_as_raw_values_whatever_they_hold() {
        assert!(Config::fallback().keybindings.is_empty());
        assert!(Config::parse("").unwrap().keybindings.is_empty());
        let LoadedConfig { config: c, warnings } = Config::parse_loaded(
            "[keybindings]\ngo_to_file = \"super+t\"\nfocus_search = [\"super+1\", \"/\"]\npin = \"\"\nmystery = 3\n",
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(c.keybindings.len(), 4);
        assert_eq!(c.keybindings["go_to_file"].as_str(), Some("super+t"));
        assert_eq!(
            c.keybindings["focus_search"].as_array().map(Vec::len),
            Some(2)
        );
        assert_eq!(c.keybindings["mystery"].as_integer(), Some(3));
    }

    #[test]
    fn the_lsp_memory_budget_defaults_and_overrides() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.lsp.max_memory_mb, 8192);
        assert_eq!(Config::fallback().lsp.max_memory_mb, 8192);
        let c = Config::parse("[lsp]\nmax_memory_mb = 4096").unwrap();
        assert_eq!(c.lsp.max_memory_mb, 4096);
    }

    #[test]
    fn display_defaults_and_overrides() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.display, DisplayConfig::default());
        assert_eq!((c.display.zoom, c.display.code_font_size), (1.0, 12.0));
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded("[display]\nzoom = 1.25\ncode_font_size = 14").unwrap();
        assert_eq!((c.display.zoom, c.display.code_font_size), (1.25, 14.0));
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn display_settings_out_of_range_are_held_to_it_with_a_warning() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded("[display]\nzoom = 5.0\ncode_font_size = 13.4").unwrap();
        assert_eq!((c.display.zoom, c.display.code_font_size), (2.0, 13.0));
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings[0].contains("zoom = 5 was read as 2"),
            "{}",
            warnings[0]
        );
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded("[display]\ncode_font_size = 4").unwrap();
        assert_eq!(c.display.code_font_size, 8.0);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn a_gemini_table_parses_and_picks_the_backend_by_model() {
        let c = Config::parse(
            r#"
            [agent.gemini]
            binary = "/opt/agy"
            models = ["gemini-4-carbon"]
            "#,
        )
        .unwrap();
        assert_eq!(c.agent.gemini.binary, "/opt/agy");
        assert_eq!(c.agent.backend_of("gemini-4-carbon"), GEMINI);
        assert_eq!(c.agent.binary_for(GEMINI), "/opt/agy");
        assert_eq!(c.agent.models_for(GEMINI), ["gemini-4-carbon".to_string()]);
        assert_eq!(c.agent.backend_of("opus"), CLAUDE_CODE);
        let mut agent = c.agent.clone();
        agent.gemini.models.push("gemini-pro-orchestrator".into());
        agent
            .gemini
            .efforts
            .insert("gemini-4-carbon".into(), vec!["low".into(), "high".into()]);
        agent
            .gemini
            .efforts
            .insert("gemini-pro-orchestrator".into(), Vec::new());
        assert!(agent.has_efforts("gemini-4-carbon"));
        assert!(!agent.has_efforts("gemini-pro-orchestrator"));
        assert!(agent.effort_supported("gemini-4-carbon", "high"));
        assert!(!agent.effort_supported("gemini-4-carbon", "max"));
        assert!(!agent.effort_supported("gemini-pro-orchestrator", "medium"));
        assert_eq!(AgentConfig::default().gemini.binary, "agy");
        assert_eq!(AgentConfig::default().gemini.max_concurrent_runs, 4);
        assert_eq!(c.agent.gemini.max_concurrent_runs, 4);
    }

    #[test]
    fn an_agent_table_without_codex_offers_no_codex_models() {
        let c = Config::parse("[agent]\nmodel = \"opus\"").unwrap();
        assert_eq!(c.agent.codex, CodexConfig::default());
        assert_eq!(c.agent.codex.binary, "codex");
        assert!(c.agent.codex_models().is_empty());
        assert_eq!(c.agent.backend_of("opus"), CLAUDE_CODE);
    }

    #[test]
    fn a_codex_table_parses_and_picks_the_backend_by_model() {
        let c = Config::parse(
            r#"
            [agent]
            effort = "ultra"

            [agent.codex]
            binary = "/opt/codex"
            models = ["gpt-5.6-sol"]
            "#,
        )
        .unwrap();
        assert_eq!(c.agent.effort, "ultra");
        assert_eq!(c.agent.codex.binary, "/opt/codex");
        assert_eq!(c.agent.codex_models(), ["gpt-5.6-sol".to_string()]);
        assert_eq!(c.agent.backend_of("gpt-5.6-sol"), CODEX);
        assert_eq!(c.agent.backend_of("gpt-5.6-sol (Fast)"), CODEX);
        assert_eq!(c.agent.backend_of("gpt-5.6-sol (Ultrafast)"), CODEX);
        assert_eq!(c.agent.backend_of("sonnet"), CLAUDE_CODE);
        assert_eq!(c.agent.backend_of("nobody-lists-this"), CLAUDE_CODE);
        assert_eq!(c.agent.binary_for(CODEX), "/opt/codex");
        assert_eq!(c.agent.binary_for(CLAUDE_CODE), "claude");
        assert_eq!(c.agent.binary_for("something-else"), "claude");
        assert_eq!(
            with_requested_speed("claude-opus-5-5", "opus (Fast)"),
            "claude-opus-5-5 (Fast)"
        );
        assert_eq!(
            with_requested_speed("gpt-6.2-sol", "gpt-6.2-sol (Ultrafast)"),
            "gpt-6.2-sol (Ultrafast)"
        );
        assert_eq!(
            with_requested_speed("gpt-6.2-sol (Fast)", "gpt-6.2-sol (Fast)"),
            "gpt-6.2-sol (Fast)"
        );
        assert_eq!(
            with_requested_speed("claude-opus-5-5", "opus"),
            "claude-opus-5-5"
        );
    }

    #[test]
    fn the_catalog_says_which_efforts_a_model_takes_and_silence_means_all() {
        let mut c = AgentConfig::default();
        c.codex.models = vec!["gpt-5.5".into()];
        c.codex
            .efforts
            .insert("gpt-5.5".into(), vec!["low".into(), "high".into()]);
        assert!(c.has_efforts("gpt-5.5"));
        assert!(c.effort_supported("gpt-5.5", "high"));
        assert!(!c.effort_supported("gpt-5.5", "ultra"));
        assert!(c.effort_supported("gpt-5.5 (Fast)", "high"));
        assert!(!c.effort_supported("gpt-5.5 (Fast)", "ultra"));
        assert!(
            c.has_efforts("gpt-6-astra") && c.effort_supported("gpt-6-astra", "ultra"),
            "not in the catalog, so not doubted"
        );
        assert!(
            c.has_efforts("sonnet") && c.effort_supported("sonnet", "ultra"),
            "Claude Code has no catalog"
        );
        c.codex.models.push("gpt-no-effort".into());
        c.codex.efforts.insert("gpt-no-effort".into(), Vec::new());
        assert!(!c.has_efforts("gpt-no-effort"));
        assert!(c.has_efforts("provider/model"));
        let parsed = Config::parse("[agent.codex]\nmodels = [\"x\"]").unwrap();
        assert!(
            parsed.agent.codex.efforts.is_empty(),
            "the file never fills it"
        );
    }

    #[test]
    fn explicit_cli_effort_uses_only_its_own_model_catalog() {
        let mut agent = AgentConfig {
            models: vec!["shared".into()],
            ..Default::default()
        };
        agent.codex.models = vec!["shared".into()];
        agent.gemini.models = vec!["shared".into()];
        agent
            .gemini
            .efforts
            .insert("shared".into(), vec!["high".into()]);
        agent.codex.efforts.insert("shared".into(), vec![]);
        assert!(agent.has_efforts_for(CLAUDE_CODE, "shared"));
        assert!(agent.has_efforts_for(GEMINI, "shared"));
        assert!(!agent.has_efforts_for(CODEX, "shared (Fast)"));
    }

    #[test]
    fn a_model_listed_under_both_backends_stays_with_claude() {
        let c =
            Config::parse("[agent]\nmodels = [\"shared\"]\n[agent.codex]\nmodels = [\"shared\"]")
                .unwrap();
        assert_eq!(c.agent.backend_of("shared"), CLAUDE_CODE);
    }

    #[test]
    fn a_declared_repository_is_known_by_its_identity_whatever_the_case() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            github = "slatedb/slatedb"

            [[repo]]
            github = "slatedb/slatedb-go"
            "#,
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            c.declared(),
            vec![
                RepoKey::github("slatedb/slatedb").unwrap(),
                RepoKey::github("slatedb/slatedb-go").unwrap(),
            ]
        );
        assert!(c.is_declared(&RepoKey::github("slatedb/slatedb-go").unwrap()));
        assert!(
            c.is_declared(&RepoKey::github("SlateDB/SlateDB").unwrap()),
            "the identity is an identity, not a spelling"
        );
        assert!(!c.is_declared(&RepoKey::github("criccomini/perch").unwrap()));
        assert!(
            c.repo.iter().all(RepoConfig::is_resolved),
            "github is the identity, nothing to wait for"
        );
    }

    #[test]
    fn a_repository_parses_with_and_without_a_root() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            github = "criccomini/perch"
            root = "~/Code/perch"
            base = "trunk"

            [[repo]]
            github = "slatedb/slatedb"
            "#,
        )
        .unwrap();
        assert_eq!(c.repo.len(), 2);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(c.repo[0].root_path(), Some(home_dir().join("Code/perch")));
        assert_eq!(c.repo[0].base.as_deref(), Some("trunk"));
        assert_eq!(
            c.root_for(&RepoKey::github("Criccomini/Perch").unwrap()),
            c.repo[0].root_path()
        );
        assert_eq!(c.repo[1].root, None);
        assert_eq!(c.repo[1].base, None);
        assert_eq!(
            c.root_for(&RepoKey::github("slatedb/slatedb").unwrap()),
            None
        );
        assert_eq!(
            c.root_for(&RepoKey::github("nobody/declared").unwrap()),
            None
        );
    }

    #[test]
    fn the_old_roots_list_reads_as_its_first_root() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            roots = ["~/Code/notes"]

            [[repo]]
            github = "criccomini/perch"
            roots = ["~/Code/perch", "/tmp/perch-2"]

            [[repo]]
            github = "slatedb/slatedb"
            root = "~/Code/slatedb"
            roots = ["/tmp/slatedb-2"]
            "#,
        )
        .unwrap();
        assert_eq!(c.repo[0].root.as_deref(), Some("~/Code/notes"));
        assert_eq!(c.repo[1].root.as_deref(), Some("~/Code/perch"));
        assert_eq!(c.repo[2].root.as_deref(), Some("~/Code/slatedb"));
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings[0].contains(
                "roots = [\"~/Code/perch\", \"/tmp/perch-2\"] was read as root = \"~/Code/perch\""
            ),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[1].contains("root = \"~/Code/slatedb\" also has roots = [\"/tmp/slatedb-2\"], which was not read"),
            "{}",
            warnings[1]
        );
    }

    #[test]
    fn the_name_defaults_to_the_repo_half_of_github() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            github = "slatedb/slatedb"

            [[repo]]
            github = "criccomini/perch"
            name = "Perch"
            "#,
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(c.repo[0].display_name(), "slatedb");
        assert_eq!(
            c.repo[1].display_name(),
            "Perch",
            "a name given is the name shown"
        );
        assert_eq!(
            c.declared_repos(),
            vec![
                DeclaredRepo {
                    identity: RepoKey::github("slatedb/slatedb").unwrap(),
                    name: "slatedb".into()
                },
                DeclaredRepo {
                    identity: RepoKey::github("criccomini/perch").unwrap(),
                    name: "Perch".into()
                },
            ]
        );
    }

    #[test]
    fn a_root_only_entry_is_named_after_its_root() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            root = "~/Code/notes"

            [[repo]]
            root = "/srv/scratch/"
            name = "Scratch"
            "#,
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(c.repo[0].display_name(), "notes");
        assert_eq!(c.repo[1].display_name(), "Scratch");
        assert_eq!(c.repo[0].github, None);
        assert_eq!(
            c.repo[0].name, None,
            "the default is computed, not written back"
        );
    }

    #[test]
    fn a_root_only_entry_is_declared_once_resolved() {
        let LoadedConfig {
            config: mut c,
            warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            github = "slatedb/slatedb"

            [[repo]]
            root = "~/Code/notes"

            [[repo]]
            root = "~/Code/perch"
            "#,
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(c.repo.len(), 3, "the entry is kept, waiting on the scan");
        assert!(!c.repo[1].is_resolved());
        assert_eq!(c.repo[1].identity(), None);
        assert_eq!(
            c.declared(),
            vec![RepoKey::github("slatedb/slatedb").unwrap()],
            "not declared until the scan says what it is"
        );
        let local_notes = RepoKey::local("notes").unwrap();
        let perch = RepoKey::github("criccomini/perch").unwrap();
        let slatedb = RepoKey::github("slatedb/slatedb").unwrap();
        assert!(!c.is_declared(&local_notes));
        assert_eq!(c.root_for(&local_notes), None);

        c.repo[1].resolve(None);
        assert_eq!(c.repo[1].identity(), Some(local_notes.clone()));
        assert!(c.repo[1].identity().unwrap().is_local());
        c.repo[2].resolve(Some(perch.clone()));
        assert_eq!(c.repo[2].identity(), Some(perch.clone()));
        assert!(c.repo.iter().all(RepoConfig::is_resolved));
        assert_eq!(
            c.declared(),
            vec![slatedb.clone(), local_notes.clone(), perch.clone()]
        );
        assert!(c.is_declared(&RepoKey::local("Notes").unwrap()));
        assert_eq!(
            c.root_for(&local_notes),
            Some(home_dir().join("Code/notes"))
        );
        assert_eq!(c.root_for(&perch), Some(home_dir().join("Code/perch")));
        assert_eq!(
            c.declared_repos(),
            vec![
                DeclaredRepo {
                    identity: slatedb,
                    name: "slatedb".into()
                },
                DeclaredRepo {
                    identity: local_notes,
                    name: "notes".into()
                },
                DeclaredRepo {
                    identity: perch,
                    name: "perch".into()
                },
            ]
        );
    }

    #[test]
    fn drop_repeated_identities_drops_the_later_entry_with_a_warning_naming_both() {
        let LoadedConfig {
            config: mut c,
            mut warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            github = "slatedb/slatedb"

            [[repo]]
            root = "~/Code/slatedb-checkout"

            [[repo]]
            root = "~/Code/notes"
            "#,
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        c.repo[1].resolve(Some(RepoKey::github("SlateDB/slatedb").unwrap()));
        c.repo[2].resolve(None);
        c.drop_repeated_identities(&mut warnings);
        let slatedb = RepoKey::github("slatedb/slatedb").unwrap();
        assert_eq!(
            c.declared(),
            vec![slatedb.clone(), RepoKey::local("notes").unwrap()]
        );
        assert_eq!(
            c.root_for(&slatedb),
            None,
            "the first entry's root, which it has none of"
        );
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("[[repo]] root = \"~/Code/slatedb-checkout\""),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].contains("[[repo]] github = \"slatedb/slatedb\""),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].ends_with("the later entry was skipped"),
            "{}",
            warnings[0]
        );
    }

    #[test]
    fn display_name_finds_the_entry_whatever_the_case_and_echoes_a_stranger() {
        let mut c = Config::parse(
            r#"
            [[repo]]
            github = "slatedb/slatedb"
            name = "SlateDB"

            [[repo]]
            github = "criccomini/perch"

            [[repo]]
            root = "~/Code/notes"
            "#,
        )
        .unwrap();
        c.repo[2].resolve(None);
        assert_eq!(
            c.display_name(&RepoKey::github("slatedb/slatedb").unwrap()),
            "SlateDB"
        );
        assert_eq!(
            c.display_name(&RepoKey::github("SLATEDB/SLATEDB").unwrap()),
            "SlateDB"
        );
        assert_eq!(
            c.display_name(&RepoKey::github("criccomini/perch").unwrap()),
            "perch"
        );
        assert_eq!(c.display_name(&RepoKey::local("Notes").unwrap()), "notes");
        assert_eq!(
            c.display_name(&RepoKey::github("nobody/declared").unwrap()),
            "nobody/declared",
            "an undeclared identity is its own name"
        );
    }

    #[test]
    fn a_local_identity_is_one_whose_owner_is_local() {
        assert!(is_local("local/notes"));
        assert!(
            is_local("Local/Notes"),
            "the owner is compared like any other"
        );
        assert!(is_local("LOCAL/x/y"));
        assert!(!is_local("slatedb/slatedb"));
        assert!(!is_local("localhost/x"));
        assert!(!is_local("local"), "no slash, no owner");
        assert!(!is_local(""));
        assert_eq!(LOCAL_OWNER, "local");
    }

    #[test]
    fn a_clone_root_is_read_from_home_and_is_home_with_none() {
        let home = Path::new("/home/dev");
        let root = |text: &str| Config::parse(text).unwrap().clone_root_in(home);
        assert_eq!(root(""), home);
        assert_eq!(root("clone_root = \"\""), home);
        assert_eq!(root("clone_root = \"~\""), home);
        assert_eq!(root("clone_root = \"~/Code\""), home.join("Code"));
        assert_eq!(root("clone_root = \" ~/Code \""), home.join("Code"));
        assert_eq!(root("clone_root = \"Code\""), home.join("Code"));
        assert_eq!(root("clone_root = \"/srv/src\""), Path::new("/srv/src"));
    }

    #[test]
    fn worktrees_dir_expands_home_and_resolves_relative_paths_from_perch_home() {
        let home = Path::new("/home/dev");
        let data_root = Path::new("/var/lib/perch");
        let worktrees_dir = |text: &str| {
            Config::parse(text)
                .unwrap()
                .worktrees_dir_in(data_root, home)
        };
        assert_eq!(worktrees_dir(""), None);
        assert_eq!(worktrees_dir("worktrees_dir = ' '"), None);
        assert_eq!(
            worktrees_dir("worktrees_dir = '~/.herdr/worktrees'"),
            Some(home.join(".herdr/worktrees"))
        );
        assert_eq!(
            worktrees_dir("worktrees_dir = 'checkouts'"),
            Some(data_root.join("checkouts"))
        );
        assert_eq!(
            worktrees_dir("worktrees_dir = '/srv/worktrees'"),
            Some(PathBuf::from("/srv/worktrees"))
        );
    }

    #[test]
    fn github_hosts_is_github_com_and_the_enterprise_host_when_set() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.github_host, None);
        assert_eq!(c.github_hosts(), vec!["github.com"]);
        let c = Config::parse("github_host = \"github.example.com\"").unwrap();
        assert_eq!(c.github_hosts(), vec!["github.com", "github.example.com"]);
        let c = Config::parse("github_host = \"\"").unwrap();
        assert_eq!(
            c.github_hosts(),
            vec!["github.com"],
            "an empty host names nothing"
        );
    }

    #[test]
    fn the_old_project_key_refuses_the_file_and_names_the_new_one() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded(
            r#"
            poll_interval_secs = 5

            [[project]]
            name = "slatedb"
            repos = ["slatedb/slatedb"]
            "#,
        )
        .unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].starts_with("config.toml: [[project]] is no longer read"),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].contains("[[repo]]"),
            "the message names the new key"
        );
        assert!(
            warnings[0].contains("github = \"owner/repo\""),
            "and the key inside it: {}",
            warnings[0]
        );
        assert!(c.repo.is_empty());
        assert_eq!(
            c.poll_interval_secs, 60,
            "nothing else in the file was taken either"
        );
    }

    #[test]
    fn a_github_that_is_not_owner_and_repo_is_skipped_with_a_warning() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            github = "slatedb"
            root = "~/Code/slatedb"

            [[repo]]
            github = "slatedb/slatedb"

            [[repo]]
            github = "a/b/c"

            [[repo]]
            github = "/b"
            "#,
        )
        .unwrap();
        assert_eq!(
            c.declared(),
            vec![RepoKey::github("slatedb/slatedb").unwrap()],
            "the rest of the file loads"
        );
        assert_eq!(warnings.len(), 3);
        assert!(
            warnings[0].contains("github = \"slatedb\" is not owner/repo"),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[1].contains("github = \"a/b/c\" is not owner/repo"),
            "{}",
            warnings[1]
        );
        assert!(
            warnings[2].contains("github = \"/b\" is not owner/repo"),
            "{}",
            warnings[2]
        );
    }

    #[test]
    fn a_repeated_github_is_skipped_with_a_warning_naming_both() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            github = "slatedb/slatedb"
            root = "~/Code/slatedb"

            [[repo]]
            github = "slatedb/slatedb-go"

            [[repo]]
            github = "SlateDB/slatedb"
            name = "fork"
            root = "~/Code/slatedb-fork"

            [[repo]]
            github = "slatedb/slatedb-go"
            "#,
        )
        .unwrap();
        assert_eq!(
            c.declared(),
            vec![
                RepoKey::github("slatedb/slatedb").unwrap(),
                RepoKey::github("slatedb/slatedb-go").unwrap(),
            ],
            "the first spelling, once"
        );
        assert_eq!(
            c.repo[0].root.as_deref(),
            Some("~/Code/slatedb"),
            "the later entry's root does not replace the first's"
        );
        assert_eq!(c.repo[1].root, None);
        assert_eq!(
            c.root_for(&RepoKey::github("SLATEDB/SLATEDB").unwrap()),
            Some(home_dir().join("Code/slatedb"))
        );
        assert_eq!(warnings.len(), 2);
        assert!(
            warnings[0].contains("[[repo]] github = \"SlateDB/slatedb\" repeats [[repo]] github = \"slatedb/slatedb\""),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[1].contains("[[repo]] github = \"slatedb/slatedb-go\" repeats [[repo]] github = \"slatedb/slatedb-go\""),
            "{}",
            warnings[1]
        );
        assert!(
            warnings
                .iter()
                .all(|w| w.ends_with("the later entry was skipped")),
            "{warnings:?}"
        );
    }

    #[test]
    fn a_repeated_name_is_skipped_with_a_warning_naming_both() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            github = "slatedb/slatedb"

            [[repo]]
            github = "criccomini/slatedb"

            [[repo]]
            root = "~/Code/SlateDB"

            [[repo]]
            github = "criccomini/perch"
            name = "slatedb"

            [[repo]]
            github = "criccomini/slatedb"
            name = "my slatedb"
            "#,
        )
        .unwrap();
        assert_eq!(
            c.declared(),
            vec![
                RepoKey::github("slatedb/slatedb").unwrap(),
                RepoKey::github("criccomini/slatedb").unwrap(),
            ],
            "the first to claim a name keeps it; the last entry's github repeats nothing kept, and its name is its own"
        );
        assert_eq!(
            c.repo.len(),
            2,
            "the root-only entry went too, not just the GitHub ones"
        );
        assert_eq!(
            c.display_name(&RepoKey::github("criccomini/slatedb").unwrap()),
            "my slatedb"
        );
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(
            warnings[0].contains("[[repo]] github = \"criccomini/slatedb\" and [[repo]] github = \"slatedb/slatedb\""),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].contains("would both show as \"slatedb\""),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].contains("give one of them a name"),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].ends_with("The later entry was skipped"),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[1].contains("[[repo]] root = \"~/Code/SlateDB\""),
            "case does not tell them apart: {}",
            warnings[1]
        );
        assert!(
            warnings[2].contains("[[repo]] github = \"criccomini/perch\""),
            "a written name counts too: {}",
            warnings[2]
        );
    }

    #[test]
    fn the_local_owner_in_github_is_skipped_with_a_warning() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            github = "local/notes"
            root = "~/Code/notes"

            [[repo]]
            github = "Local/scratch"

            [[repo]]
            github = "slatedb/slatedb"
            "#,
        )
        .unwrap();
        assert_eq!(
            c.declared(),
            vec![RepoKey::github("slatedb/slatedb").unwrap()]
        );
        assert_eq!(warnings.len(), 2);
        assert!(
            warnings[0].contains("[[repo]] github = \"local/notes\" has the owner local"),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].contains("reserved for repositories with no GitHub remote"),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[1].contains("[[repo]] github = \"Local/scratch\""),
            "any case: {}",
            warnings[1]
        );
        assert!(
            warnings
                .iter()
                .all(|w| w.ends_with("the entry was skipped")),
            "{warnings:?}"
        );
    }

    #[test]
    fn an_entry_with_neither_github_nor_root_is_skipped_with_a_warning() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            name = "notes"

            [[repo]]
            base = "main"

            [[repo]]
            github = "slatedb/slatedb"
            "#,
        )
        .unwrap();
        assert_eq!(
            c.declared(),
            vec![RepoKey::github("slatedb/slatedb").unwrap()]
        );
        assert_eq!(c.repo.len(), 1);
        assert_eq!(warnings.len(), 2);
        assert!(
            warnings[0]
                .starts_with("config.toml: [[repo]] name = \"notes\" has neither github nor root"),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[1].starts_with("config.toml: [[repo]] has neither github nor root"),
            "{}",
            warnings[1]
        );
        assert!(
            warnings
                .iter()
                .all(|w| w.ends_with("the entry was skipped")),
            "{warnings:?}"
        );
    }

    #[test]
    fn an_old_name_with_a_slash_is_read_as_github_with_a_notice() {
        let LoadedConfig {
            config: c,
            warnings,
        } = Config::parse_loaded(
            r#"
            [[repo]]
            name = "slatedb/slatedb"
            root = "~/Code/slatedb"

            [[repo]]
            name = "criccomini/perch"
            github = "criccomini/perch"

            [[repo]]
            name = "a/b/c"
            "#,
        )
        .unwrap();
        assert_eq!(
            c.declared(),
            vec![
                RepoKey::github("slatedb/slatedb").unwrap(),
                RepoKey::github("criccomini/perch").unwrap(),
            ],
            "declared still lists it"
        );
        assert_eq!(c.repo[0].github.as_deref(), Some("slatedb/slatedb"));
        assert_eq!(
            c.repo[0].name, None,
            "the name defaults rather than showing the slug"
        );
        assert_eq!(c.repo[0].display_name(), "slatedb");
        assert_eq!(
            c.root_for(&RepoKey::github("slatedb/slatedb").unwrap()),
            Some(home_dir().join("Code/slatedb"))
        );
        assert_eq!(
            c.repo[1].name.as_deref(),
            Some("criccomini/perch"),
            "a name beside github is left as written"
        );
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(
            warnings[0].starts_with("config.toml: [[repo]] name = \"slatedb/slatedb\" was read as github = \"slatedb/slatedb\""),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].contains("the key is now github, and name is what the sidebar shows"),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[1].contains("name = \"a/b/c\" was read as github"),
            "{}",
            warnings[1]
        );
        assert!(
            warnings[2].contains("github = \"a/b/c\" is not owner/repo"),
            "and then judged as github: {}",
            warnings[2]
        );
    }

    #[test]
    fn a_malformed_file_is_an_error_not_a_config() {
        assert!(Config::parse("poll_interval_secs = = 3").is_err());
    }

    #[test]
    fn the_file_cannot_set_what_discovery_fills_in() {
        // Derived fields live only on runtime/wire types, so unknown keys in the
        // file schema are ignored by RawConfig and populated only after validation.
        let text = r#"
warnings = ["injected"]

[agent]
binary_version = "9.9"

[agent.codex]
binary_version = "9.9"
efforts = { gpt = ["low"] }

[agent.gemini]
efforts = { pro = ["high"] }

[agent.opencode]
binary_version = "9.9"

[[repo]]
root = "/srv/notes"
identity = "someone/else"
"#;
        let LoadedConfig { config, warnings } = Config::parse_loaded(text).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(config.agent.binary_version, None);
        assert_eq!(config.agent.codex.binary_version, None);
        assert!(config.agent.codex.efforts.is_empty());
        assert!(config.agent.gemini.efforts.is_empty());
        assert_eq!(config.agent.opencode.binary_version, None);
        assert_eq!(config.repo[0].identity(), None);

        // What discovery filled in survives a client wire round-trip (while keeping secrets out).
        let mut found = config.clone();
        found
            .agent
            .codex
            .efforts
            .insert("gpt".into(), vec!["low".into()]);
        found.repo[0].resolve(Some(RepoKey::github("me/notes").unwrap()));
        let wire = found.to_client_config();
        let back: ClientConfig =
            serde_json::from_value(serde_json::to_value(&wire).unwrap()).unwrap();
        assert_eq!(back.agent.codex.efforts, found.agent.codex.efforts);
        assert_eq!(
            back.repo[0].identity(),
            Some(RepoKey::github("me/notes").unwrap())
        );
    }

    #[test]
    fn synthesized_github_accounts_resolve_credentials_for_their_own_hosts() {
        let config = Config::parse(
            r#"
            github_host = "ghe.example"
            token = "public-only"
        "#,
        )
        .unwrap();
        let enterprise = config.forge_by_id("github-enterprise").unwrap();
        assert!(enterprise.connection.auth.token_env.is_empty());
        assert!(enterprise.connection.auth.token.is_none());
        assert_eq!(
            enterprise.connection.auth.token_command,
            ["gh", "auth", "token", "--hostname", "ghe.example"]
        );

        let public = config.forge_by_id("github").unwrap();
        assert_eq!(
            public.connection.auth.token_env,
            ["GITHUB_TOKEN", "GH_TOKEN"]
        );
        assert_eq!(public.connection.auth.token.as_deref(), Some("public-only"));
        assert_eq!(
            public.connection.auth.token_command,
            ["gh", "auth", "token", "--hostname", "github.com"]
        );
    }

    #[test]
    fn multi_forge_entries_and_nested_gitlab_paths_parse_alongside_github() {
        let LoadedConfig { config, warnings } = Config::parse_loaded(
            r#"
            [forge]
            default_provider = "work-gitlab"

            [forge.providers.work-gitlab]
            kind = "gitlab"
            host = "gitlab.internal.example"
            git_protocol = "ssh"

            [forge.providers.work-gitlab.auth]
            token_env = ["GITLAB_TOKEN"]
            token_command = ["glab", "config", "get", "token", "--host", "gitlab.internal.example"]

            [forge.providers.work-gitlab.access]
            header_name = "cf-access-token"
            header_command = ["cloudflared", "access", "token", "-app", "https://gitlab.internal.example"]
            ttl_secs = 300

            [[repo]]
            forge = "work-gitlab"
            path = "org/storage/r2/blob-gateway-worker"

            [[repo]]
            github = "perch-code/perch"
            "#,
        )
        .unwrap();

        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("[forge] default_provider"),
            "{warnings:?}"
        );
        let forges = config.resolved_forges();
        assert_eq!(forges.len(), 3);
        assert_eq!(forges[0].connection.host, "github.com");
        assert_eq!(forges[1].connection.host, "gitlab.internal.example");
        assert_eq!(forges[1].connection.kind, ForgeKind::GitLab);
        assert_eq!(
            forges[1]
                .connection
                .access
                .as_ref()
                .unwrap()
                .header_name
                .as_deref(),
            Some("cf-access-token")
        );

        assert_eq!(config.repo.len(), 2);
        assert_eq!(config.repo[0].display_name(), "blob-gateway-worker");
        assert_eq!(
            config.repo[0].identity(),
            Some(
                RepoKey::new(
                    "gitlab.internal.example",
                    "org/storage/r2/blob-gateway-worker"
                )
                .unwrap()
            )
        );
        assert_eq!(
            config.repo[0].repo_key(&config),
            Some(
                RepoKey::new(
                    "gitlab.internal.example",
                    "org/storage/r2/blob-gateway-worker"
                )
                .unwrap()
            )
        );
        assert_eq!(
            config.repo[1].repo_key(&config),
            Some(RepoKey::github("perch-code/perch").unwrap())
        );
    }

    #[test]
    fn unknown_forge_or_incomplete_forge_repo_entry_is_skipped_with_a_warning() {
        let LoadedConfig { config, warnings } = Config::parse_loaded(
            r#"
            [[repo]]
            forge = "missing"
            path = "org/sub/repo"

            [[repo]]
            forge = "github"
            "#,
        )
        .unwrap();

        assert!(config.repo.is_empty());
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn public_repo_spellings_share_declaration_grants_and_root() {
        for declaration in [
            r#"github = "Team/Project""#,
            "forge = 'github'\npath = 'Team/Project'",
        ] {
            let mut config = Config::parse(&format!(
                "[[repo]]\n{declaration}\nroot='/project'\nname='Project'\n[repo.work]\napprovals='ask'\n[repo.lsp]\ntrust=true"
            )).unwrap();
            let table = config.approvals_table();
            for identity in [
                RepoKey::github("team/project").unwrap(),
                RepoKey::new("GITHUB.COM", "TEAM/Project").unwrap(),
            ] {
                assert!(config.is_declared(&identity));
                assert_eq!(config.display_name(&identity), "Project");
                assert_eq!(config.approvals_for(&identity), Approvals::Ask);
                assert_eq!(table.for_repo(&identity), Approvals::Ask);
                assert!(config.lsp_trusted(&identity));
                assert_eq!(config.root_for(&identity), Some("/project".into()));
            }
            assert!(!config.is_declared(&RepoKey::new("ghe.example", "Team/Project").unwrap()));
            let mut discovered = RepoConfig {
                root: Some("/second".into()),
                ..Default::default()
            };
            discovered.resolve(Some(RepoKey::github("team/project").unwrap()));
            config.repo.push(discovered);
            let mut warnings = Vec::new();
            config.drop_repeated_identities(&mut warnings);
            assert_eq!(
                config.declared(),
                [RepoKey::github("Team/Project").unwrap()]
            );
        }

        let LoadedConfig {
            config: repeated,
            warnings,
        } = Config::parse_loaded("[[repo]]\ngithub='Team/Project'\nname='First'\n[[repo]]\nforge='github'\npath='team/project'\nname='Second'").unwrap();
        assert_eq!(repeated.repo.len(), 1);
        assert!(warnings.iter().any(|w| w.contains("repeats")));

        let old = ApprovalsTable {
            default: Approvals::Auto,
            repos: [(RepoKey::github("a/b").unwrap(), Approvals::Ask)].into(),
        };
        assert_eq!(
            old.for_repo(&RepoKey::github("A/B").unwrap()),
            Approvals::Ask
        );
    }

    #[test]
    fn root_only_local_names_keep_their_identity_and_repository_settings() {
        let mut config = Config::parse(
            r#"
            [[repo]]
            root = "/work/My Repo.git"
            [repo.lsp]
            trust = true
            [[repo]]
            root = "/work/My Repo"
            [[repo]]
            name = "Équipe #1"
            root = "/work/other"
        "#,
        )
        .unwrap();
        for r in &mut config.repo {
            r.resolve(None);
        }
        let mut warnings = Vec::new();
        config.drop_repeated_identities(&mut warnings);
        assert_eq!(
            config.declared(),
            [
                RepoKey::local("My Repo.git").unwrap(),
                RepoKey::local("My Repo").unwrap(),
                RepoKey::local("Équipe #1").unwrap(),
            ]
        );
        assert_eq!(
            config.root_for(&RepoKey::local("my repo.GIT").unwrap()),
            Some("/work/My Repo.git".into())
        );
        assert!(config.lsp_trusted(&RepoKey::local("my repo.git").unwrap()));
        assert!(!config.lsp_trusted(&RepoKey::local("my repo").unwrap()));
        assert_eq!(
            config.display_name(&RepoKey::local("Équipe #1").unwrap()),
            "Équipe #1"
        );
        assert_ne!(
            config.repo[0].repo_key(&config),
            config.repo[1].repo_key(&config)
        );
    }

    #[test]
    fn invalid_local_names_warn_and_only_advertise_valid_resolved_repositories() {
        for bad in ["", ".", "..", "bad\\name", "bad\nname"] {
            let LoadedConfig {
                mut config,
                warnings,
            } = Config::parse_loaded(&format!(
                "[[repo]]\nroot='/work/Notes'\nname={}",
                toml::Value::String(bad.into())
            ))
            .unwrap();
            assert!(
                warnings
                    .iter()
                    .any(|w| w.contains("using its directory basename")),
                "{bad:?}"
            );
            config.repo[0].resolve(None);
            assert_eq!(config.declared(), [RepoKey::local("Notes").unwrap()]);
        }

        let LoadedConfig {
            mut config,
            warnings,
        } = Config::parse_loaded("[[repo]]\nroot='/'").unwrap();
        assert!(warnings.iter().any(|w| w.contains("set name")));
        config.repo[0].resolve(None);
        assert!(config.declared().is_empty());
        let ghe = RepoKey::new("ghe.example", "Team/Project").unwrap();
        config.repo[0].resolve(Some(ghe.clone()));
        assert_eq!(config.declared(), [ghe]);
        assert_eq!(config.repo[0].display_name(), "Project");

        let LoadedConfig {
            config: mut named,
            warnings: named_warnings,
        } = Config::parse_loaded("[[repo]]\nroot='/'\nname='Filesystem root'").unwrap();
        named.repo[0].resolve(None);
        assert!(named_warnings.is_empty());
        assert_eq!(
            named.declared(),
            [RepoKey::local("Filesystem root").unwrap()]
        );
    }

    #[test]
    fn repeated_owners_and_defaults_are_skipped_on_their_own_host() {
        let LoadedConfig { config, warnings } = Config::parse_loaded(
            r#"
            [forge.providers.Primary]
            kind = "gitlab"
            host = "WORK.EXAMPLE"
            owners = ["Org", "org"]
            default = true

            [forge.providers.second]
            kind = "gitlab"
            host = "work.example"
            owners = ["team"]

            [forge.providers.third]
            kind = "gitlab"
            host = "work.example."
            owners = ["ORG"]

            [forge.providers.zdefault]
            kind = "gitlab"
            host = "WORK.EXAMPLE"
            default = true

            [forge.providers.another]
            kind = "gitlab"
            host = "another.example"
            owners = ["ORG"]
            default = true
        "#,
        )
        .unwrap();
        assert_eq!(warnings.len(), 4, "{warnings:?}");
        assert_eq!(
            config.forge_by_id("PRIMARY").unwrap().routing.owners,
            ["org"]
        );
        assert!(config.forge_by_id("second").is_some());
        assert!(config.forge_by_id("third").is_none());
        assert!(config.forge_by_id("zdefault").is_none());
        assert!(config.forge_for_host("work.example").is_none());
        assert!(config
            .forge_for_repo(&RepoKey::new("work.example", "org/project").unwrap())
            .is_none());
        assert_eq!(
            config
                .forge_for_repo(&RepoKey::new("work.example", "team/project").unwrap())
                .unwrap()
                .id
                .as_str(),
            "second"
        );
        assert_eq!(
            config
                .forge_for_host("another.example")
                .unwrap()
                .id
                .as_str(),
            "another"
        );
        let no_default = Config::parse(
            r#"
            [forge.providers.a]
            kind = "github"
            host = "github.com"
            [forge.providers.b]
            kind = "github"
            host = "github.com"
        "#,
        )
        .unwrap();
        assert!(no_default.forge_for_host("github.com").is_none());
    }

    #[test]
    fn case_colliding_forge_ids_reserve_all_claims_and_install_no_account() {
        let LoadedConfig { config, warnings } = Config::parse_loaded(
            r#"
            [forge.providers.Work]
            kind = "github"
            host = "github.com"
            owners = ["Secret"]
            default = true
            [forge.providers.work]
            kind = "gitlab"
            host = "git.example"
            owners = ["other"]
            [forge.providers.valid]
            kind = "gitlab"
            host = "git.example"
            default = true
            [[repo]]
            forge = "WORK"
            path = "declared/project"
        "#,
        )
        .unwrap();
        assert!(config.forge_by_id("work").is_none());
        assert!(config.forge_by_id("github").is_none());
        assert_eq!(
            warnings
                .iter()
                .filter(|w| w.contains("multiple spellings"))
                .count(),
            2
        );
        for repo in [
            RepoKey::github("secret/site").unwrap(),
            RepoKey::github("other/site").unwrap(),
            RepoKey::new("git.example", "other/site").unwrap(),
            RepoKey::new("git.example", "declared/project").unwrap(),
        ] {
            assert!(config.forge_for_repo(&repo).is_none(), "{repo}");
        }
        assert_eq!(
            config
                .forge_for_repo(&RepoKey::new("git.example", "public/site").unwrap())
                .unwrap()
                .id
                .as_str(),
            "valid"
        );
    }

    #[test]
    fn explicit_providers_reserve_both_id_and_host_even_if_misconfigured() {
        let LoadedConfig { config, warnings } = Config::parse_loaded(
            r#"
            github_host = "  ghe.Example "
            [forge.providers.GITHUB]
            kind = "gitlab"
            host = "gitlab.example"
            [forge.providers.github-enterprise]
            kind = "gitlab"
            host = "second.example"
        "#,
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert_eq!(config.github_host.as_deref(), Some("ghe.example"));
        assert_eq!(config.resolved_forges().len(), 3);
        assert!(config.forge_for_host("github.com").is_none());
        assert!(config.forge_for_host("ghe.example").is_none());

        // A declaration reserves either the built-in GitLab id or the public host,
        // even when validation skips it.
        for table in [
            "[forge.providers.GitLab]\nkind='gitlab'\nhost='work.example'",
            "[forge.providers.work]\nkind='gitlab'\nhost='gitlab.com'\nssh_port=0",
        ] {
            let cfg = Config::parse(table).unwrap();
            assert!(cfg.forge_for_host(GITLAB_COM).is_none());
        }

        let LoadedConfig {
            config: bad,
            warnings: bad_warnings,
        } = Config::parse_loaded(
            r#"
            github_host = "git@invalid"
            [forge.providers."!invalid"]
            kind = "github"
            host = "github.com"
            [forge.providers.unsafe]
            kind = "gitlab"
            host = "local"
        "#,
        )
        .unwrap();
        assert_eq!(bad_warnings.len(), 3);
        assert_eq!(
            bad.resolved_forges()
                .iter()
                .map(|f| f.id.as_str())
                .collect::<Vec<_>>(),
            ["gitlab"]
        );
        assert!(bad.github_host.is_none());
        let providers = bad.resolved_forges();
        let routes: crate::ForgeRoutes = serde_json::from_value(
            serde_json::to_value(crate::ForgeRoutes::new(&providers, &bad)).unwrap(),
        )
        .unwrap();
        assert!(routes.for_host("github.com").is_none());
        assert!(bad.to_client_config().forge.providers.is_empty());

        let LoadedConfig {
            config: partial_tls,
            warnings: tls_warnings,
        } = Config::parse_loaded(
            r#"
            [forge.providers.own]
            kind = "github"
            host = "github.com"
            [forge.providers.own.tls]
            client_key = "~/work.key"
        "#,
        )
        .unwrap();
        assert_eq!(tls_warnings.len(), 1);
        assert!(tls_warnings[0].contains("client_cert and client_key"));
        let owned = partial_tls.forge_for_host("github.com").unwrap();
        assert_eq!(owned.id.as_str(), "own");
        assert_eq!(
            owned.connection.tls.unwrap().client_key.unwrap(),
            home_dir().join("work.key")
        );
    }

    #[test]
    fn http_scheme_inference_uses_the_normalized_self_hosted_authority() {
        let infer = |kind, host, api| forge_uses_plain_http(kind, host, None, Some(api));
        assert!(infer(
            ForgeKind::GitLab,
            " LAB.EXAMPLE.:8080 ",
            "http://lab.example:8080/api/v4"
        ));
        assert!(!infer(
            ForgeKind::GitLab,
            "lab.example:8080",
            "http://lab.example:8090/api/v4"
        ));
        assert!(!infer(
            ForgeKind::GitHub,
            "github.com.",
            "http://github.com/api/v3"
        ));
        assert!(!infer(
            ForgeKind::BitbucketCloud,
            "bb.example",
            "http://bb.example/2.0"
        ));
        assert!(!forge_uses_plain_http(
            ForgeKind::BitbucketCloud,
            "bb.example",
            Some(true),
            None
        ));
    }

    #[test]
    fn self_hosted_connection_settings_normalize_and_static_credentials_are_redacted() {
        let LoadedConfig { config, warnings } = Config::parse_loaded(
            r#"
            [forge.providers.work]
            kind = "gitlab"
            host = "[::1]:8443"
            web_base_path = "/engineering/git/"
            ssh_port = 2222
            ssh_user = "team-git"
            [forge.providers.work.auth]
            token = "example-private-value"
            [forge.providers.work.tls]
            ca_cert = "~/root-ca.pem"
            client_cert = "/certs/cert.pem"
            client_key = "~/key.pem"

            [forge.providers.public]
            kind = "github"
            host = "GITHUB.COM"
            [forge.providers.public.auth]
        "#,
        )
        .unwrap();
        assert!(warnings.is_empty());
        let work = config.forge_by_id("work").unwrap();
        assert_eq!(work.connection.ssh_port, Some(2222));
        assert_eq!(work.connection.ssh_user.as_deref(), Some("team-git"));
        assert_eq!(
            work.connection.web_base_path.as_deref(),
            Some("/engineering/git")
        );
        assert!(!format!("{work:?}").contains("example-private-value"));
        assert!(!serde_json::to_string(&work)
            .unwrap()
            .contains("example-private-value"));
        let tls = work.connection.tls.unwrap();
        assert_eq!(tls.ca_cert.unwrap(), home_dir().join("root-ca.pem"));
        assert_eq!(tls.client_key.unwrap(), home_dir().join("key.pem"));
        assert_eq!(tls.client_cert.unwrap(), Path::new("/certs/cert.pem"));
        let public = config.forge_by_id("public").unwrap();
        assert_eq!(
            public.connection.auth.token_env,
            ["GITHUB_TOKEN", "GH_TOKEN"]
        );
        assert_eq!(
            public.connection.auth.token_command,
            ["gh", "auth", "token", "--hostname", "github.com"]
        );
        for setting in [
            "ssh_user = '-git'",
            "ssh_port = 0",
            "web_base_path = '/root/../elsewhere'",
            "owners = ['org/sub']",
        ] {
            let LoadedConfig {
                config: bad,
                warnings: bad_warnings,
            } = Config::parse_loaded(&format!(
                "[forge.providers.test]\nkind = 'gitlab'\nhost = 'git.example'\n{setting}"
            ))
            .unwrap();
            assert!(bad.forge_by_id("test").is_none(), "{setting}");
            assert_eq!(bad_warnings.len(), 1);
        }
    }

    #[test]
    fn repositories_reject_conflicting_keys_and_invalid_paths_even_with_a_root() {
        for repo in [
            "github = 'a/b'\nforge = 'github'\npath = 'a/b'",
            "github = 'a/b'\npath = 'a/b'",
            "github = 'a/.git'",
            "github = 'a/..'",
            "github = 'a/ b'",
            "forge = 'github'\npath = 'team/sub/repo'",
            "forge = 'github'\npath = 'a/.GIT'",
            "forge = 'github'\npath = 'a/repo.GIT.git'",
        ] {
            let LoadedConfig { config, warnings } =
                Config::parse_loaded(&format!("[[repo]]\nroot = '/tmp/root'\n{repo}")).unwrap();
            assert!(config.repo.is_empty(), "{repo}");
            assert_eq!(warnings.len(), 1, "{repo}");
        }
        let config = Config::parse("[[repo]]\ngithub = 'Org/Repo.GIT'").unwrap();
        assert_eq!(
            config.repo[0].identity(),
            Some(RepoKey::github("Org/Repo").unwrap())
        );
    }

    #[test]
    fn agent_providers_and_gateway_env_passthrough_parse_cleanly() {
        let LoadedConfig { config, warnings } = Config::parse_loaded(
            r#"
            [agent]
            default_provider = "claude-corp"
            summary_provider = "corp-http"
            env_passthrough = ["CF_AIG_TOKEN"]

            [agent.env]
            ANTHROPIC_BASE_URL = "https://gateway.internal.example/anthropic"

            [agent.opencode]
            respect_user_config = true
            env_passthrough = ["LITELLM_API_KEY"]

            [agent.providers.pi]
            adapter = "acp"
            binary = "pi"
            args = ["--acp"]
            env_passthrough = ["CF_AIG_TOKEN"]

            [agent.providers.corp-http]
            adapter = "http_openai"
            base_url = "https://gateway.internal.example/v1"
            model = "claude-sonnet-4-6"
            token_env = ["CF_AIG_TOKEN"]
            "#,
        )
        .unwrap();

        assert_eq!(warnings.len(), 4, "{warnings:?}");
        assert!(warnings
            .iter()
            .any(|s| s.contains("[agent] default_provider")));
        assert!(warnings.iter().any(|s| s.contains("acp")));
        assert!(warnings.iter().any(|s| s.contains("http_openai")));
        assert!(warnings
            .iter()
            .any(|s| s.contains("summary_provider") && s.contains("corp-http")));
        assert_eq!(config.agent.summary_provider.as_deref(), Some("corp-http"));
        assert_eq!(config.agent.env_passthrough, vec!["CF_AIG_TOKEN"]);
        assert_eq!(
            config
                .agent
                .env
                .get("ANTHROPIC_BASE_URL")
                .map(String::as_str),
            Some("https://gateway.internal.example/anthropic")
        );
        assert!(config.agent.opencode.respect_user_config);
        assert_eq!(config.agent.providers.len(), 2);
        assert_eq!(config.agent.providers["pi"].adapter, "acp");
        assert_eq!(config.agent.providers["corp-http"].adapter, "http_openai");
    }

    #[test]
    fn debug_and_client_config_redact_tokens_and_secret_agent_env() {
        let raw_toml = r#"
            token = "ghp_top_level_secret"

            [agent.env]
            SECRET_API_KEY = "agent-secret-value"

            [agent.env_commands]
            CORP_HEADER = ["echo", "cmd-secret"]

            [agent.codex.env]
            OPENAI_API_KEY = "codex-secret-value"

            [agent.codex.env_commands]
            CODEX_HDR = ["echo", "codex-cmd-secret"]

            [agent.gemini.env]
            GEMINI_API_KEY = "gemini-secret-value"

            [agent.gemini.env_commands]
            GEMINI_HDR = ["echo", "gemini-cmd-secret"]

            [agent.opencode.env]
            OPENCODE_API_KEY = "opencode-secret-value"

            [agent.opencode.env_commands]
            OPENCODE_HDR = ["echo", "opencode-cmd-secret"]

            [agent.providers.corp.env]
            PROVIDER_KEY = "provider-secret-value"

            [agent.providers.corp.env_commands]
            PROVIDER_HDR = ["echo", "provider-cmd-secret"]

            [forge.providers.lab]
            kind = "gitlab"
            host = "gitlab.example"

            [forge.providers.lab.auth]
            token = "glpat-forge-secret"
            token_env = ["LAB_TOKEN"]
            token_command = ["glab", "auth", "token", "forge-tok-cmd-arg"]

            [forge.providers.lab.access]
            header_name = "cf-access"
            header_command = ["cloudflared", "access", "forge-hdr-cmd-arg"]
            headers_json_command = ["cloudflared", "access", "forge-json-cmd-arg"]
        "#;
        let raw = RawConfig::parse(raw_toml).unwrap();
        let config = Config::parse(raw_toml).unwrap();
        let secrets = [
            "ghp_top_level_secret",
            "agent-secret-value",
            "cmd-secret",
            "codex-secret-value",
            "codex-cmd-secret",
            "gemini-secret-value",
            "gemini-cmd-secret",
            "opencode-secret-value",
            "opencode-cmd-secret",
            "provider-secret-value",
            "provider-cmd-secret",
            "glpat-forge-secret",
            "forge-tok-cmd-arg",
            "forge-hdr-cmd-arg",
            "forge-json-cmd-arg",
        ];
        let raw_debug = format!("{raw:?}");
        let cfg_debug = format!("{config:?}");
        let agent_debug = format!("{:?}", config.agent);
        let auth_debug = format!("{:?}", config.forge.providers["lab"].connection.auth);
        let access_debug = format!("{:?}", config.forge.providers["lab"].connection.access);
        for secret in secrets {
            assert!(!raw_debug.contains(secret), "raw leaked {secret}");
            assert!(!cfg_debug.contains(secret), "config leaked {secret}");
            assert!(!agent_debug.contains(secret), "agent leaked {secret}");
            assert!(!auth_debug.contains(secret), "auth leaked {secret}");
            assert!(!access_debug.contains(secret), "access leaked {secret}");
        }

        let client = config.to_client_config();
        let json = serde_json::to_string(&client).unwrap();
        for secret in [
            "ghp_top_level_secret",
            "agent-secret-value",
            "cmd-secret",
            "codex-secret-value",
            "codex-cmd-secret",
            "gemini-secret-value",
            "gemini-cmd-secret",
            "opencode-secret-value",
            "opencode-cmd-secret",
            "provider-secret-value",
            "provider-cmd-secret",
            "glpat-forge-secret",
        ] {
            assert!(!json.contains(secret), "client JSON leaked {secret}");
        }
        let lab = &client.forge.providers["lab"];
        assert!(lab.connection.auth.token.is_none());
        assert_eq!(lab.connection.auth.token_env, ["LAB_TOKEN"]);
        assert_eq!(
            lab.connection.auth.token_command,
            ["glab", "auth", "token", "forge-tok-cmd-arg"]
        );
        assert_eq!(
            lab.connection
                .access
                .as_ref()
                .unwrap()
                .header_name
                .as_deref(),
            Some("cf-access")
        );
    }

    #[test]
    fn parse_text_loaded_reports_exact_line_inside_forge_provider_table() {
        let toml = "\
[forge.providers.gh]
kind = \"github\"
host = \"github.com\"
default = true
ssh_port = \"x\"
";
        let err = Config::parse_text_loaded(toml).unwrap_err();
        assert!(
            err.starts_with("line 5: "),
            "expected exact line 5 error, got: {err}"
        );
    }

    #[test]
    fn parse_repo_block_with_honors_custom_validation_rules() {
        struct DenyAllPaths;
        impl ForgeValidationRules for DenyAllPaths {
            fn validate_auth(
                &self,
                _kind: ForgeKind,
                _auth: &ForgeAuthConfig,
            ) -> Result<(), String> {
                Ok(())
            }
            fn validate_repo_path(&self, _kind: ForgeKind, _path: &str) -> bool {
                false
            }
        }

        let config = Config::parse(
            r#"
            [forge.providers.lab]
            kind = "gitlab"
            host = "gitlab.example"
        "#,
        )
        .unwrap();
        let forges = config.resolved_forges();
        let block = r#"
[[repo]]
forge = "lab"
path = "team/repo"
"#;
        assert!(
            Config::parse_repo_block_with(block, &forges, &BuiltinForgeValidationRules).is_ok()
        );
        assert!(Config::parse_repo_block_with(block, &forges, &DenyAllPaths).is_err());
    }

    #[test]
    fn public_gitlab_nested_paths_and_github_shorthand_resolve_without_a_provider() {
        let config = Config::default();
        let gitlab = RepoKey::new(GITLAB_COM, "group/sub/repo").unwrap();
        for specs in [config.host_specs(), config.to_client_config().host_specs()] {
            assert_eq!(
                parse_user_repo_input("gitlab.com/group/sub/repo", &specs).unwrap(),
                gitlab
            );
            assert_eq!(
                parse_user_repo_input("group/repo", &specs).unwrap(),
                RepoKey::github("group/repo").unwrap()
            );
        }
        assert_eq!(
            config.forge_for_repo(&gitlab).unwrap().id.as_str(),
            "gitlab"
        );
    }

    #[test]
    fn a_sole_public_gitlab_account_with_an_explicit_token_keeps_its_own_credentials() {
        let account = Config::parse(
            "[forge.providers.work]\nkind='gitlab'\nhost='gitlab.com'\nauth.token='private'",
        )
        .unwrap()
        .forge_by_id("work")
        .unwrap();
        assert!(!account.connection.ambient_discovery);
        assert!(!account.connection.login_shell_fallback);
        assert_eq!(account.connection.auth.token.as_deref(), Some("private"));
        assert!(account.connection.auth.token_env.is_empty());
        assert!(account.connection.auth.token_command.is_empty());
    }

    #[test]
    fn only_one_account_can_inherit_cli_auth_on_each_host() {
        for (kind, host) in [
            ("gitlab", GITLAB_COM),
            ("github", GITHUB_COM),
            ("gitlab", "work.example"),
            ("github", "work.example"),
        ] {
            for (primary, sibling, expected) in [
                ("", "", false),
                ("default = true", "", true),
                ("", "ssh_port = 0", false),
                ("default = true", "ssh_port = 0\ndefault = true", false),
                ("", "auth.token = 'private'", true),
            ] {
                let cfg = Config::parse(&format!(
                    r#"
                    [forge.providers.first]
                    kind = "{kind}"
                    host = "{host}"
                    {primary}
                    [forge.providers.second]
                    kind = "{kind}"
                    host = "{host}"
                    {sibling}
                "#
                ))
                .unwrap();
                assert_eq!(
                    cfg.forge_by_id("first")
                        .unwrap()
                        .connection
                        .ambient_discovery,
                    expected
                );
                if let Some(other) = cfg.forge_by_id("second") {
                    assert!(!other.connection.ambient_discovery);
                    assert!(other.connection.auth.token_command.is_empty());
                }
            }
        }
    }

    #[test]
    fn resolved_forges_set_runtime_ambient_flags_off_the_wire() {
        let cfg = Config::parse(
            r#"
            github_host = "ghe.example"
            [forge.providers.lab]
            kind = "gitlab"
            host = "gitlab.example"
        "#,
        )
        .unwrap();
        let resolved = cfg.resolved_forges();
        let github = resolved.iter().find(|f| f.id.as_str() == "github").unwrap();
        assert!(github.connection.ambient_discovery);
        assert!(github.connection.login_shell_fallback);

        let ghe = resolved
            .iter()
            .find(|f| f.id.as_str() == "github-enterprise")
            .unwrap();
        assert!(ghe.connection.ambient_discovery);
        assert!(!ghe.connection.login_shell_fallback);
        let explicit =
            Config::parse("[forge.providers.enterprise]\nkind='github'\nhost='ghe.example'")
                .unwrap()
                .forge_by_id("enterprise")
                .unwrap();
        assert_eq!(explicit.connection.auth, ghe.connection.auth);
        assert!(explicit.connection.ambient_discovery);
        assert!(!explicit.connection.login_shell_fallback);
        assert!(explicit.connection.auth.token_env.is_empty());
        assert_eq!(
            explicit.connection.auth.token_command,
            ["gh", "auth", "token", "--hostname", "ghe.example"]
        );

        let lab = resolved.iter().find(|f| f.id.as_str() == "lab").unwrap();
        assert!(lab.connection.ambient_discovery);
        assert!(!lab.connection.login_shell_fallback);
        assert!(lab.connection.auth.token_env.is_empty());
        assert_eq!(
            lab.connection.auth.token_command,
            ["glab", "config", "get", "token", "--host", "gitlab.example"]
        );

        let public = resolved.iter().find(|f| f.id.as_str() == "gitlab").unwrap();
        assert_eq!(public.connection.host, GITLAB_COM);
        assert!(public.connection.ambient_discovery);
        assert!(public.connection.login_shell_fallback);
        assert_eq!(
            public.connection.auth.token_env,
            ["GITLAB_TOKEN", "GITLAB_ACCESS_TOKEN"]
        );
        assert_eq!(
            public.connection.auth.token_command.last().unwrap(),
            GITLAB_COM
        );
        let encoded = serde_json::to_string(&resolved).unwrap();
        assert!(!encoded.contains("ambient_discovery"));
        assert!(!encoded.contains("login_shell_fallback"));

        // ClientConfig never carries runtime flags on the wire.
        let client = cfg.to_client_config();
        let json = serde_json::to_string(&client).unwrap();
        assert!(!json.contains("ambient_discovery"));
        assert!(!json.contains("login_shell_fallback"));
    }
}
