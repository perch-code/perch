//! Non-interactive credentials for API requests and corporate access proxies.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::OsStr;
use std::fmt;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, RwLock};
use std::time::{Duration, Instant};

use perch_core::{ForgeAccessConfig, ForgeAuthConfig, ForgeId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use crate::error::HttpError;

const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

/// Where a resolved token came from, formatted for status and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedTokenSource {
    EnvVar(String),
    Command(String),
    CredentialsFile,
    ConfigFile,
    LoginShell(String),
}

impl ResolvedTokenSource {
    pub fn describe(&self) -> String {
        match self {
            Self::EnvVar(name) => name.clone(),
            Self::Command(label) => label.clone(),
            Self::CredentialsFile => "saved token".to_owned(),
            Self::ConfigFile => "config.toml".to_owned(),
            Self::LoginShell(name) => format!("{name} in the login shell"),
        }
    }
}

fn command_label(argv: &[String]) -> String {
    let program = argv
        .first()
        .and_then(|program| Path::new(program).file_name())
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("token_command");
    match program {
        "gh" if argv.get(1).is_some_and(|s| s == "auth")
            && argv.get(2).is_some_and(|s| s == "token") =>
        {
            "gh auth token"
        }
        "glab.exe" => "glab",
        name => name,
    }
    .to_owned()
}

// Only the documented, host-scoped token command opts into glab's credential
// protocol and refresh behavior. Other user-specified commands run as written.
fn glab_config_host(argv: &[String]) -> Option<&str> {
    let (host, command) = argv.split_last()?;
    let cli = perch_core::ForgeKind::GitLab.cli_auth()?;
    (command_label(command) == "glab"
        && command.get(1..)? == &cli.token_command[1..]
        && perch_core::RepoKey::normalize_host(host).is_ok())
    .then_some(host)
}

fn glab_token(value: &str) -> Option<&str> {
    let value = value.trim();
    (!matches!(value, "" | "null" | "\"null\"") && !value.contains(['\r', '\n'])).then_some(value)
}

/// A credential whose contents are hidden in diagnostics and erased on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(Zeroizing<String>);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

// Retain previous rotations for diagnostic redaction, without rerunning a
// credential helper while the user is previewing or submitting feedback.
const MAX_RECENT_SECRETS: usize = 256;
const MAX_SECRET_BYTES: usize = 64 * 1024;
static RECENT_SECRETS: std::sync::Mutex<VecDeque<SecretString>> =
    std::sync::Mutex::new(VecDeque::new());

/// Bounded, process-local credential history for feedback redaction. Reading it
/// never refreshes a credential or invokes a helper.
pub fn recent_auth_secrets() -> Vec<SecretString> {
    RECENT_SECRETS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .cloned()
        .collect()
}

/// Retain a configured secret for feedback redaction, including after it is replaced.
pub fn remember_auth_secret(value: &str) -> Result<(), HttpError> {
    remember_secret(&SecretString::new(value), true)
}

fn remember_secret(value: &SecretString, explicit_credential: bool) -> Result<(), HttpError> {
    // An access helper may supply routing flags and environment names. Short
    // ones would redact ordinary words throughout feedback and diagnostics.
    if value.expose().is_empty() || (!explicit_credential && value.expose().len() < 6) {
        return Ok(());
    }
    if value.expose().len() > MAX_SECRET_BYTES {
        return Err(HttpError::InvalidRequest(
            "credential exceeds 64 KiB".into(),
        ));
    }
    let mut recent = RECENT_SECRETS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(position) = recent.iter().position(|secret| secret == value) {
        recent.remove(position);
    } else if recent.len() == MAX_RECENT_SECRETS {
        recent.pop_front();
    }
    recent.push_back(value.clone());
    Ok(())
}

struct Cache<T> {
    generation: u64,
    entry: Option<T>,
    unavailable: bool,
}

impl<T> Default for Cache<T> {
    fn default() -> Self {
        Self {
            generation: 0,
            entry: None,
            unavailable: false,
        }
    }
}

impl<T> Cache<T> {
    fn install(&mut self, entry: T, changed: bool, revision: &AtomicU64) -> u64 {
        // Request generations reject late 401s. Identity revisions are stable
        // across successful refreshes that yielded the same credentials.
        if std::mem::take(&mut self.unavailable) || changed {
            revision.fetch_add(1, Ordering::Release);
        }
        self.generation = self.generation.wrapping_add(1);
        self.entry = Some(entry);
        self.generation
    }

    fn invalidate(&mut self, generation: u64, revision: &AtomicU64) -> bool {
        if self.generation == generation && self.entry.take().is_some() {
            revision.fetch_add(1, Ordering::Release);
            true
        } else {
            false
        }
    }

    fn failed(&mut self, revision: &AtomicU64) {
        self.unavailable = true;
        self.invalidate(self.generation, revision);
    }
}

#[cfg(unix)]
type LoginShellCell = Arc<std::sync::OnceLock<Vec<(String, SecretString)>>>;

#[cfg(unix)]
static PROCESS_LOGIN_SHELL: LazyLock<std::sync::Mutex<HashMap<Vec<String>, LoginShellCell>>> =
    LazyLock::new(Default::default);

/// Resolves a token from environment variables, a command, a static fallback,
/// or (when opted in) the user's interactive login shell.
pub struct TokenProvider {
    id: ForgeId,
    config: ForgeAuthConfig,
    ambient_discovery: bool,
    login_shell_fallback: bool,
    timeout: Duration,
    cache: Mutex<Cache<Option<SecretString>>>,
    // Updated under the cache lock. Readers of the verified viewer can observe
    // revocation even while a CLI refresh is in progress.
    rejected: AtomicBool,
    revision: AtomicU64,
    source: RwLock<Option<ResolvedTokenSource>>,
    #[cfg(all(test, unix))]
    login_shell_cache: tokio::sync::OnceCell<Vec<(String, SecretString)>>,
    #[cfg(all(test, unix))]
    test_login_shell: Option<(PathBuf, Vec<(String, String)>)>,
}

impl TokenProvider {
    pub fn forge_id(&self) -> &ForgeId {
        &self.id
    }

    pub fn new(id: ForgeId, config: ForgeAuthConfig) -> Self {
        Self {
            id,
            config,
            ambient_discovery: false,
            login_shell_fallback: false,
            rejected: AtomicBool::default(),
            timeout: DEFAULT_COMMAND_TIMEOUT,
            cache: Mutex::default(),
            revision: AtomicU64::default(),
            source: RwLock::new(None),
            #[cfg(all(test, unix))]
            login_shell_cache: tokio::sync::OnceCell::new(),
            #[cfg(all(test, unix))]
            test_login_shell: None,
        }
    }

    pub fn with_ambient_discovery(mut self, ambient: bool, login_shell: bool) -> Self {
        self.ambient_discovery = ambient;
        self.login_shell_fallback = login_shell;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    #[cfg(all(test, unix))]
    pub(crate) fn with_test_login_shell(
        mut self,
        shell: impl Into<PathBuf>,
        env: Vec<(String, String)>,
    ) -> Self {
        self.test_login_shell = Some((shell.into(), env));
        self
    }

    pub fn credential_source(&self) -> Option<String> {
        self.source
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(ResolvedTokenSource::describe)
    }

    fn set_source(&self, source: Option<ResolvedTokenSource>) {
        *self.source.write().unwrap_or_else(|e| e.into_inner()) = source;
    }

    /// Discard only the credential used by the request that received a 401.
    pub async fn invalidate(&self, generation: u64) {
        let cache = self.cache.lock().await;
        if cache.generation == generation {
            self.rejected.store(true, Ordering::Release);
            self.set_source(None);
        }
    }

    /// A passing API request can confirm a previously rejected token (for
    /// example after its access-proxy session has been renewed).
    pub(crate) async fn accept(&self, generation: u64) {
        if self.rejected.load(Ordering::Acquire) {
            let cache = self.cache.lock().await;
            if cache.generation == generation {
                self.rejected.store(false, Ordering::Release);
            }
        }
    }

    /// Hide a rejected identity immediately, independently of token rotation.
    pub(crate) fn version(&self) -> Option<u64> {
        (!self.rejected.load(Ordering::Acquire)).then(|| self.revision.load(Ordering::Acquire))
    }

    pub async fn resolve(&self) -> Result<Option<SecretString>, HttpError> {
        Ok(self.resolve_versioned().await?.1)
    }

    pub async fn resolve_versioned(&self) -> Result<(u64, Option<SecretString>), HttpError> {
        let mut cache = self.cache.lock().await;
        if !self.rejected.load(Ordering::Relaxed) {
            if let Some(entry) = &cache.entry {
                return Ok((cache.generation, entry.clone()));
            }
        }
        self.fetch_into(&mut cache).await
    }

    /// Refresh the exact credential generation rejected by the server. Hold the
    /// cache lock across both glab operations so concurrent 401s share one refresh.
    pub(crate) async fn refresh_rejected(
        &self,
        generation: u64,
    ) -> Result<Option<SecretString>, HttpError> {
        let mut cache = self.cache.lock().await;
        if cache.generation == generation {
            self.rejected.store(true, Ordering::Release);
            self.refresh_glab().await;
        } else if let Some(current) = &cache.entry {
            return Ok(current.clone());
        }
        Ok(self.fetch_into(&mut cache).await?.1)
    }

    async fn refresh_glab(&self) {
        let from_glab = matches!(
            &*self.source.read().unwrap_or_else(|e| e.into_inner()),
            Some(ResolvedTokenSource::Command(name)) if name == "glab"
        );
        if from_glab {
            let argv = &self.config.token_command;
            if let Some(host) = glab_config_host(argv) {
                let status = [
                    argv[0].clone(),
                    "auth".into(),
                    "status".into(),
                    "--hostname".into(),
                    host.into(),
                ];
                let _ = run_helper(&status, self.timeout, CommandMode::GlabStatus).await;
            }
        }
    }

    async fn fetch_into(
        &self,
        cache: &mut Cache<Option<SecretString>>,
    ) -> Result<(u64, Option<SecretString>), HttpError> {
        let resolved = self.fetch().await.inspect_err(|_| {
            self.set_source(None);
            cache.failed(&self.revision);
        })?;
        match resolved {
            Some((token, source)) => {
                remember_secret(&token, true).inspect_err(|_| {
                    self.set_source(None);
                    cache.failed(&self.revision);
                })?;
                self.set_source(Some(source));
                let same = cache.entry.as_ref().and_then(Option::as_ref) == Some(&token);
                let changed = cache.entry.is_some() && !same;
                let generation = cache.install(Some(token.clone()), changed, &self.revision);
                if !same {
                    self.rejected.store(false, Ordering::Release);
                }
                Ok((generation, Some(token)))
            }
            None if self.ambient_discovery => {
                // Never cache Ok(None) for ambient providers so post-launch
                // sign-ins are picked up automatically.
                cache.failed(&self.revision);
                self.set_source(None);
                Ok((cache.generation, None))
            }
            None => {
                self.set_source(None);
                let changed = cache.entry.as_ref().is_some_and(Option::is_some);
                let generation = cache.install(None, changed, &self.revision);
                Ok((generation, None))
            }
        }
    }

    async fn fetch(&self) -> Result<Option<(SecretString, ResolvedTokenSource)>, HttpError> {
        let gitlab_host = std::env::var_os("GITLAB_HOST");
        for name in &self.config.token_env {
            if !self.ambient_env_allowed(name, gitlab_host.as_deref()) {
                continue;
            }
            if let Ok(value) = std::env::var(name) {
                if !value.trim().is_empty() {
                    return Ok(Some((
                        SecretString::new(value.trim()),
                        ResolvedTokenSource::EnvVar(name.clone()),
                    )));
                }
            }
        }
        let fallback = self
            .config
            .saved_token
            .as_ref()
            .map(|token| token.expose().trim())
            .filter(|s| !s.is_empty())
            .map(|value| (value, ResolvedTokenSource::CredentialsFile))
            .or_else(|| {
                self.config
                    .token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|value| (value, ResolvedTokenSource::ConfigFile))
            });
        let mut config_error = None;
        if !self.config.token_command.is_empty() {
            match self.run_token_command().await {
                Ok(output) if !output.trim().is_empty() => {
                    return Ok(Some((
                        SecretString::new(output.trim()),
                        ResolvedTokenSource::Command(command_label(&self.config.token_command)),
                    )));
                }
                Err(CommandError::Config(message))
                    if !self.ambient_discovery && fallback.is_none() =>
                {
                    return Err(HttpError::InvalidRequest(message));
                }
                Err(CommandError::Config(message)) if fallback.is_none() => {
                    config_error = Some(message);
                }
                Err(CommandError::NotFound(message))
                    if !self.ambient_discovery && fallback.is_none() =>
                {
                    return Err(HttpError::InvalidRequest(message));
                }
                Ok(_) | Err(_) if !self.ambient_discovery && fallback.is_none() => {
                    return Err(HttpError::Unauthorized {
                        provider: self.id.to_string(),
                    });
                }
                _ => {}
            }
        }
        if let Some((token, source)) = fallback {
            return Ok(Some((SecretString::new(token), source)));
        }
        #[cfg(unix)]
        if self.login_shell_fallback && !self.config.token_env.is_empty() {
            if let Some(found) = self.login_shell_token().await {
                return Ok(Some(found));
            }
        }
        if let Some(message) = config_error {
            return Err(HttpError::InvalidRequest(message));
        }
        Ok(None)
    }

    async fn run_token_command(&self) -> Result<Zeroizing<String>, CommandError> {
        let argv = &self.config.token_command;
        if matches!(argv.as_slice(), [program, auth, token, flag, host]
            if matches!(Path::new(program).file_name().and_then(OsStr::to_str), Some("gh" | "gh.exe"))
                && auth == "auth" && token == "token"
                && flag == "--hostname" && !host.eq_ignore_ascii_case(perch_core::GITHUB_COM))
        {
            return run_helper(argv, self.timeout, CommandMode::EnterpriseGhToken).await;
        }
        let Some(host) = glab_config_host(argv) else {
            return run_command(argv, self.timeout).await;
        };
        if self.ambient_discovery {
            let get = [
                argv[0].clone(),
                "auth".into(),
                "git-credential".into(),
                "get".into(),
            ];
            let input = format!("protocol=https\nhost={host}\n\n");
            match run_helper(&get, self.timeout, CommandMode::GlabCredential(&input)).await {
                Ok(output) => {
                    if let Some(token) = output
                        .lines()
                        .find_map(|line| line.strip_prefix("password=").and_then(glab_token))
                    {
                        return Ok(Zeroizing::new(token.to_owned()));
                    }
                }
                Err(error @ CommandError::NotFound(_)) => return Err(error),
                Err(_) => {}
            }
        }
        // Older glab versions may not implement the Git credential protocol.
        let mut output = run_helper(argv, self.timeout, CommandMode::GlabToken).await?;
        if glab_token(&output).is_none() {
            output.clear();
        }
        Ok(output)
    }

    // Only public accounts receive the implicit GitLab token variables. A
    // self-managed login may export the same names along with its target host.
    fn ambient_env_allowed(&self, name: &str, host: Option<&std::ffi::OsStr>) -> bool {
        !self.ambient_discovery
            || !matches!(name, "GITLAB_TOKEN" | "GITLAB_ACCESS_TOKEN")
            || host.is_none_or(|h| h.eq_ignore_ascii_case("gitlab.com"))
    }

    #[cfg(unix)]
    async fn login_shell_token(&self) -> Option<(SecretString, ResolvedTokenSource)> {
        // Both built-in accounts share one shell invocation, including across
        // config reloads. Keep supporting additional requested variables.
        let mut wanted = self.config.token_env.clone();
        for kind in perch_core::ForgeKind::ALL {
            if let Some(cli) = kind.cli_auth() {
                wanted.extend(cli.token_env.map(String::from));
            }
        }
        wanted.push("GITLAB_HOST".into());
        wanted.sort_unstable();
        wanted.dedup();
        #[cfg(test)]
        if let Some((shell, env)) = self.test_login_shell.clone() {
            let cached = self
                .login_shell_cache
                .get_or_init(|| async move {
                    tokio::task::spawn_blocking(move || {
                        read_login_shell_env_from(&shell, &env, &wanted)
                    })
                    .await
                    .unwrap_or_default()
                })
                .await;
            return self.match_login_shell_token(cached);
        }
        // Cache production login-shell lookups process-wide so config reloads
        // reconstructing TokenProvider do not re-spawn an interactive login shell.
        let cell = PROCESS_LOGIN_SHELL
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(wanted.clone())
            .or_default()
            .clone();
        if cell.get().is_none() {
            let snapshot = cell.clone();
            // Own initialization on the blocking thread. Cancelling the caller
            // must not abandon a still-running shell and start a second one.
            tokio::task::spawn_blocking(move || {
                snapshot.get_or_init(|| read_login_shell_env(&wanted));
            })
            .await
            .ok()?;
        }
        self.match_login_shell_token(cell.get()?)
    }

    #[cfg(unix)]
    fn match_login_shell_token(
        &self,
        cached: &[(String, SecretString)],
    ) -> Option<(SecretString, ResolvedTokenSource)> {
        for (name, secret) in cached {
            if name != "GITLAB_HOST" {
                let _ = remember_secret(secret, true);
            }
        }
        let shell_host = cached
            .iter()
            .find(|(name, _)| name == "GITLAB_HOST")
            .map(|(_, value)| std::ffi::OsStr::new(value.expose()));
        let process_host = std::env::var_os("GITLAB_HOST");
        self.config.token_env.iter().find_map(|name| {
            if !self.ambient_env_allowed(name, shell_host)
                || !self.ambient_env_allowed(name, process_host.as_deref())
            {
                return None;
            }
            cached
                .iter()
                .find(|(found, _)| found == name)
                .map(|(found, secret)| {
                    (
                        secret.clone(),
                        ResolvedTokenSource::LoginShell(found.clone()),
                    )
                })
        })
    }
}

#[derive(Default)]
pub struct ResolvedCredentials {
    pub token: Option<SecretString>,
    pub access_headers: AccessHeaders,
}

pub type AccessHeaders = Vec<(String, SecretString)>;

/// Providers return headers in case-insensitive name order.
pub(crate) fn same_access_headers(left: &AccessHeaders, right: &AccessHeaders) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|((a, av), (b, bv))| a.eq_ignore_ascii_case(b) && av == bv)
}

/// Resolves and caches the additional headers required by an access proxy.
pub struct AccessHeaderProvider {
    id: ForgeId,
    host: String,
    config: ForgeAccessConfig,
    timeout: Duration,
    cache: Mutex<Cache<(Instant, AccessHeaders)>>,
    revision: AtomicU64,
}

impl AccessHeaderProvider {
    pub fn new(id: ForgeId, host: impl Into<String>, config: ForgeAccessConfig) -> Self {
        Self {
            id,
            host: host.into(),
            config,
            timeout: DEFAULT_COMMAND_TIMEOUT,
            cache: Mutex::default(),
            revision: AtomicU64::default(),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn remediation(&self) -> String {
        if let Some(hint) = self
            .config
            .remediation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return hint.to_owned();
        }
        if self.config.header_command.first().map(String::as_str) == Some("cloudflared") {
            return format!("Run `cloudflared access login https://{}`", self.host);
        }
        format!(
            "Refresh your corporate access session for https://{}",
            self.host
        )
    }

    pub async fn invalidate(&self, generation: u64) {
        self.cache
            .lock()
            .await
            .invalidate(generation, &self.revision);
    }

    pub(crate) fn version(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub async fn headers(&self) -> Result<AccessHeaders, HttpError> {
        Ok(self.headers_versioned().await?.1)
    }

    pub async fn headers_versioned(&self) -> Result<(u64, AccessHeaders), HttpError> {
        self.headers_after_rejection(None).await
    }

    pub(crate) async fn headers_after_rejection(
        &self,
        rejected: Option<u64>,
    ) -> Result<(u64, AccessHeaders), HttpError> {
        let mut cache = self.cache.lock().await;
        if let Some((loaded, headers)) = &cache.entry {
            if rejected != Some(cache.generation)
                && loaded.elapsed() < Duration::from_secs(self.config.ttl_secs)
            {
                return Ok((cache.generation, headers.clone()));
            }
        }
        let headers = self
            .fetch()
            .await
            .inspect_err(|_| cache.failed(&self.revision))?;
        for (name, value) in &headers {
            let name = name.to_ascii_lowercase();
            let credential = name == "authorization"
                || name.ends_with("-authorization")
                || name.ends_with("-token")
                || name.ends_with("-key")
                || name.ends_with("-secret");
            remember_secret(value, credential).inspect_err(|_| cache.failed(&self.revision))?;
            if let Some((scheme, payload)) = value.expose().split_once(' ') {
                if (scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("basic"))
                    && !payload.is_empty()
                {
                    remember_secret(&SecretString::new(payload), true)?;
                }
            }
        }
        // A zero TTL reruns the command for each request. Only a new value
        // (or an explicit invalidation) revokes an existing verified viewer.
        let changed = cache
            .entry
            .as_ref()
            .is_some_and(|(_, old)| !same_access_headers(old, &headers));
        let generation = cache.install((Instant::now(), headers.clone()), changed, &self.revision);
        Ok((generation, headers))
    }

    async fn fetch(&self) -> Result<AccessHeaders, HttpError> {
        let name = self
            .config
            .header_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if !self.config.header_command.is_empty() && name.is_none() {
            return Err(HttpError::InvalidRequest(
                "header_command requires header_name".into(),
            ));
        }
        if !self.config.headers_json_command.is_empty() {
            let out = self.command(&self.config.headers_json_command).await?;
            let map: BTreeMap<String, String> = serde_json::from_str(&out)
                .map_err(|e| HttpError::Decode(format!("access headers JSON: {e}")))?;
            let mut headers = Vec::with_capacity(map.len());
            for (name, value) in map {
                let name = name.trim();
                let value = value.trim();
                if name.is_empty() || value.is_empty() {
                    return Err(HttpError::InvalidRequest(
                        "access headers require non-empty names and values".into(),
                    ));
                }
                headers.push((name.to_owned(), SecretString::new(value)));
            }
            if headers.is_empty() {
                return Err(self.expired_error());
            }
            headers.sort_by_cached_key(|(name, _)| name.to_ascii_lowercase());
            return Ok(headers);
        }
        if let Some(name) = name {
            let out = self.command(&self.config.header_command).await?;
            if out.trim().is_empty() {
                return Err(self.expired_error());
            }
            return Ok(vec![(name.to_owned(), SecretString::new(out.trim()))]);
        }
        Ok(Vec::new())
    }

    async fn command(&self, argv: &[String]) -> Result<Zeroizing<String>, HttpError> {
        run_command(argv, self.timeout)
            .await
            .map_err(|error| match error {
                CommandError::Config(message) | CommandError::NotFound(message) => {
                    HttpError::InvalidRequest(message)
                }
                CommandError::Unavailable => self.expired_error(),
            })
    }

    pub fn expired_error(&self) -> HttpError {
        HttpError::AccessExpired {
            provider: self.id.to_string(),
            host: self.host.clone(),
            remediation: self.remediation(),
        }
    }
}

#[derive(Debug)]
enum CommandError {
    Config(String),
    NotFound(String),
    Unavailable,
}

/// Where Homebrew, MacPorts, Nix, and user-local installs place tools such as
/// `gh`. A Finder launch on macOS only receives `/usr/bin:/bin:/usr/sbin:/sbin`
/// on `PATH`, which holds none of them.
fn extra_install_dirs() -> Vec<PathBuf> {
    let mut dirs = ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"]
        .map(PathBuf::from)
        .to_vec();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join(".nix-profile/bin"));
        dirs.push(home.join(".local/bin"));
    }
    dirs
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn resolve_program_in(program: &str, path: Option<&OsStr>, extra: &[PathBuf]) -> PathBuf {
    let is_bare = !program.contains('/') && !program.contains('\\');
    if !is_bare || program.is_empty() {
        return PathBuf::from(program);
    }
    let on_path = path
        .into_iter()
        .flat_map(std::env::split_paths)
        .collect::<Vec<_>>();
    on_path
        .iter()
        .chain(extra)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable_file(candidate))
        .unwrap_or_else(|| PathBuf::from(program))
}

fn augmented_path(path: Option<&OsStr>, extra: &[PathBuf]) -> Option<std::ffi::OsString> {
    let mut dirs = path
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect::<Vec<_>>();
    #[cfg(unix)]
    if path.is_none() {
        for dir in ["/usr/bin", "/bin"].map(PathBuf::from) {
            if !dirs.iter().any(|existing| existing == &dir) {
                dirs.push(dir);
            }
        }
    }
    for dir in extra {
        if !dirs.iter().any(|existing| existing == dir) {
            dirs.push(dir.clone());
        }
    }
    std::env::join_paths(dirs).ok()
}

// A helper can spawn a child that inherits its output pipes. Killing just the
// helper would leave the child running after our timeout or task cancellation.
#[cfg(unix)]
struct CommandGroup(Option<u32>);

#[cfg(unix)]
impl Drop for CommandGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // SAFETY: The child is the leader of the new process group we created.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum CommandMode<'a> {
    Normal,
    EnterpriseGhToken,
    GlabToken,
    GlabCredential(&'a str),
    GlabStatus,
}

async fn run_command(
    argv: &[String],
    timeout: Duration,
) -> Result<Zeroizing<String>, CommandError> {
    run_helper(argv, timeout, CommandMode::Normal).await
}

async fn run_helper(
    argv: &[String],
    timeout: Duration,
    mode: CommandMode<'_>,
) -> Result<Zeroizing<String>, CommandError> {
    let path_env = std::env::var_os("PATH");
    run_command_with_path(
        argv,
        timeout,
        path_env.as_deref(),
        &extra_install_dirs(),
        mode,
    )
    .await
}

async fn run_command_with_path(
    argv: &[String],
    timeout: Duration,
    path_env: Option<&OsStr>,
    extra_dirs: &[PathBuf],
    mode: CommandMode<'_>,
) -> Result<Zeroizing<String>, CommandError> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| CommandError::Config("empty credential command".into()))?;
    let resolved = resolve_program_in(program, path_env, extra_dirs);
    let mut cmd = Command::new(&resolved);
    if let Some(child_path) = augmented_path(path_env, extra_dirs) {
        cmd.env("PATH", child_path);
    }
    if matches!(mode, CommandMode::EnterpriseGhToken) {
        // Environment tokens are process-wide. Only the CLI store selects a token by host.
        for name in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_HOST",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
        ] {
            cmd.env_remove(name);
        }
    }
    let stored_glab = matches!(
        mode,
        CommandMode::GlabCredential(_) | CommandMode::GlabToken | CommandMode::GlabStatus
    );
    if command_label(argv) == "glab" {
        // Deprecated prompt flags can make glab print warnings alongside the token.
        cmd.env_remove("NO_PROMPT").env_remove("PROMPT_DISABLED");
    }
    if stored_glab {
        // Even a signed-out `glab config get` can send usage telemetry.
        cmd.env("GLAB_SEND_TELEMETRY", "false")
            .env("GLAB_ENABLE_CI_AUTOLOGIN", "false");
        for name in [
            "GITLAB_TOKEN",
            "GITLAB_ACCESS_TOKEN",
            "OAUTH_TOKEN",
            "GITLAB_HOST",
            "GITLAB_API_HOST",
            "GITLAB_REPO",
        ] {
            cmd.env_remove(name);
        }
    }
    cmd.args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GLAB_NO_PROMPT", "1")
        .env("GLAB_CHECK_UPDATE", "false")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("NO_COLOR", "1")
        .stdin(if matches!(mode, CommandMode::GlabCredential(_)) {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(if matches!(mode, CommandMode::GlabStatus) {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stderr(if stored_glab {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| {
        let msg = format!("start credential command {program}: {e}");
        if e.kind() == std::io::ErrorKind::NotFound {
            CommandError::NotFound(msg)
        } else {
            CommandError::Config(msg)
        }
    })?;
    #[cfg(unix)]
    let mut group = CommandGroup(child.id());
    // Keep ownership of the leader until its pipes reach EOF. Its PID cannot be
    // recycled while the group guard is armed, even if a descendant holds a pipe
    // open after the leader exits. On cancellation the guard drops before child.

    async fn read_pipe(
        pipe: Option<impl tokio::io::AsyncRead + Unpin>,
    ) -> std::io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            pipe.read_to_end(&mut bytes).await?;
        }
        Ok(bytes)
    }

    let capture = async {
        if let CommandMode::GlabCredential(input) = mode {
            let mut stdin = child.stdin.take().expect("piped glab stdin");
            stdin.write_all(input.as_bytes()).await?;
        }
        let (output, diagnostic) = tokio::try_join!(
            read_pipe(child.stdout.take()),
            read_pipe(child.stderr.take())
        )?;
        let status = child.wait().await?;
        #[cfg(unix)]
        {
            group.0 = None;
        }
        Ok::<_, std::io::Error>(std::process::Output {
            status,
            stdout: output,
            stderr: diagnostic,
        })
    };
    let output = tokio::time::timeout(timeout, capture)
        .await
        .map_err(|_| {
            tracing::warn!(%program, ?timeout, "credential command timed out");
            CommandError::Unavailable
        })?
        .map_err(|e| CommandError::Config(format!("wait for credential command {program}: {e}")))?;
    if !stored_glab && (!output.status.success() || !output.stderr.is_empty()) {
        // Helpers sometimes echo credentials in diagnostics. Only surface known
        // diagnostic phrases; stdout and arbitrary stderr must stay private.
        let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        let reason = [
            "not logged in",
            "permission denied",
            "session expired",
            "login required",
            "authentication failed",
        ]
        .into_iter()
        .find(|msg| stderr.contains(msg))
        .unwrap_or("no recognized diagnostic");
        tracing::warn!(%program, %reason, status = %output.status, stderr_bytes = output.stderr.len(), "credential command diagnostic");
    }
    if !output.status.success() {
        return Err(CommandError::Unavailable);
    }
    String::from_utf8(output.stdout)
        .map(Zeroizing::new)
        .map_err(|_| {
            CommandError::Config(format!(
                "credential command {program} returned invalid UTF-8"
            ))
        })
}

/// Printed either side of the shell's environment, so what a startup file
/// prints of its own is passed over.
#[cfg(unix)]
const MARK: &str = "__perch_shell_env__";

/// How long the login shell gets, startup files and all.
#[cfg(unix)]
const SHELL_WAIT: Duration = Duration::from_secs(5);

/// As much as is read of what the shell prints.
#[cfg(unix)]
const SHELL_SAYS_AT_MOST: usize = 1024 * 1024;

#[cfg(unix)]
fn read_login_shell_env(wanted: &[String]) -> Vec<(String, SecretString)> {
    let Some(shell) = std::env::var("SHELL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    else {
        return Vec::new();
    };
    let said = said_within(shell_command(Path::new(&shell)), SHELL_WAIT);
    let found = tokens_in(&said, wanted);
    tracing::info!(%shell, found = !found.is_empty(), "login shell asked for a token");
    found
}

#[cfg(all(test, unix))]
fn read_login_shell_env_from(
    shell: &Path,
    env: &[(String, String)],
    wanted: &[String],
) -> Vec<(String, SecretString)> {
    let mut command = shell_command(shell);
    for (key, value) in env {
        command.env(key, value);
    }
    let said = said_within(command, SHELL_WAIT);
    tokens_in(&said, wanted)
}

#[cfg(unix)]
fn shell_command(shell: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(shell);
    command.args([
        "-l",
        "-i",
        "-c",
        &format!("printf {MARK}; /usr/bin/env; printf {MARK}"),
    ]);
    command
}

#[cfg(unix)]
fn said_within(mut command: std::process::Command, wait: Duration) -> String {
    use std::os::unix::process::CommandExt;

    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: `setsid` is async-signal-safe, and reading `errno` neither
    // allocates nor locks, so both may run between `fork` and `exec`.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let Ok(mut child) = command.spawn() else {
        return String::new();
    };
    let said = child
        .stdout
        .take()
        .map(|mut stdout| read_marked(&mut stdout, std::time::Instant::now() + wait))
        .unwrap_or_default();
    // SAFETY: the child is not yet reaped, so its id still names it and
    // the group it leads, and nothing else.
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
    let _ = child.wait();
    String::from_utf8_lossy(&said).into_owned()
}

#[cfg(unix)]
fn read_marked(stdout: &mut std::process::ChildStdout, deadline: std::time::Instant) -> Vec<u8> {
    use std::io::Read;
    use std::os::fd::AsRawFd;

    let mark = MARK.as_bytes();
    let mut said = Vec::new();
    let mut chunk = [0_u8; 8192];
    let (mut marks, mut from) = (0, 0);
    while marks < 2 && said.len() < SHELL_SAYS_AT_MOST {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let mut poll = libc::pollfd {
            fd: stdout.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = libc::c_int::try_from(left.as_millis()).unwrap_or(libc::c_int::MAX);
        // SAFETY: `poll` is one valid `pollfd`, alive for the call, on a
        // descriptor `stdout` keeps open.
        let ready = unsafe { libc::poll(&mut poll, 1, millis) };
        if ready < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if ready <= 0 {
            break;
        }
        match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => said.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
        while let Some(at) = said[from..].windows(mark.len()).position(|w| w == mark) {
            marks += 1;
            from += at + mark.len();
        }
        from = from.max(said.len().saturating_sub(mark.len() - 1));
    }
    said
}

#[cfg(unix)]
fn tokens_in(said: &str, wanted: &[String]) -> Vec<(String, SecretString)> {
    let Some((_, rest)) = said.split_once(MARK) else {
        return Vec::new();
    };
    let Some((env, _)) = rest.rsplit_once(MARK) else {
        return Vec::new();
    };
    wanted
        .iter()
        .filter_map(|key| {
            let value = env
                .lines()
                .find_map(|line| line.strip_prefix(key.as_str())?.strip_prefix('='))
                .map(str::trim)
                .filter(|value| !value.is_empty())?;
            Some((key.clone(), SecretString::new(value)))
        })
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn id() -> ForgeId {
        ForgeId::new("test").expect("valid forge ID")
    }

    #[test]
    fn feedback_secret_history_distinguishes_short_credentials_from_routing_flags() {
        remember_secret(&SecretString::new("~"), false).unwrap();
        remember_secret(&SecretString::new("s-42"), true).unwrap();
        let history = recent_auth_secrets();
        assert!(!history.iter().any(|s| s.expose() == "~"));
        assert!(history.iter().any(|s| s.expose() == "s-42"));
    }

    #[test]
    fn secrets_are_redacted() {
        assert_eq!(format!("{:?}", SecretString::new("private")), "[REDACTED]");
    }

    #[tokio::test]
    async fn feedback_can_redact_resolved_tokens_and_individual_proxy_headers() {
        let id = ForgeId::new("redaction").unwrap();
        let token = TokenProvider::new(
            id.clone(),
            ForgeAuthConfig {
                token_command: vec!["printf".into(), "rotated-secret-236".into()],
                ..Default::default()
            },
        );
        token.resolve().await.unwrap();
        let access = AccessHeaderProvider::new(
            id,
            "local",
            ForgeAccessConfig {
                header_name: None,
                header_command: vec![],
                headers_json_command: vec![
                    "printf".into(),
                    r#"{"Authorization":"Bearer temporary-236","Other":"private-236"}"#.into(),
                ],
                ttl_secs: 0,
                remediation: None,
            },
        );
        access.headers().await.unwrap();
        let secrets = recent_auth_secrets();
        for value in [
            "rotated-secret-236",
            "Bearer temporary-236",
            "temporary-236",
            "private-236",
        ] {
            assert!(secrets.iter().any(|secret| secret.expose() == value));
        }
    }

    #[tokio::test]
    async fn concurrent_requests_share_a_refresh_and_stale_responses_cannot_evict_it() {
        let dir = tempfile::tempdir().unwrap();
        let count = dir.path().join("count");
        let provider = Arc::new(TokenProvider::new(
            id(),
            ForgeAuthConfig {
                token_command: vec![
                    "sh".into(),
                    "-c".into(),
                    "echo x >> \"$1\"; wc -l < \"$1\"".into(),
                    "sh".into(),
                    count.to_str().unwrap().into(),
                ],
                ..Default::default()
            },
        ));
        let mut callers = tokio::task::JoinSet::new();
        for _ in 0..12 {
            let provider = provider.clone();
            callers.spawn(async move { provider.resolve_versioned().await.unwrap() });
        }
        let mut generation = 0;
        while let Some(answer) = callers.join_next().await {
            let (version, token) = answer.unwrap();
            generation = version;
            assert_eq!(token.unwrap().expose(), "1");
        }
        provider.invalidate(generation).await;
        let next = provider.resolve_versioned().await.unwrap();
        assert_ne!(generation, next.0);
        assert_eq!(next.1.unwrap().expose(), "2");
        provider.invalidate(generation).await;
        assert_eq!(provider.resolve().await.unwrap().unwrap().expose(), "2");
    }

    fn access() -> ForgeAccessConfig {
        ForgeAccessConfig {
            header_name: None,
            header_command: Vec::new(),
            headers_json_command: Vec::new(),
            ttl_secs: 300,
            remediation: None,
        }
    }

    #[tokio::test]
    async fn access_configuration_and_session_errors_are_distinct() {
        let config = ForgeAccessConfig {
            header_command: vec!["unused".into()],
            ..access()
        };
        let provider = AccessHeaderProvider::new(id(), "example.com", config.clone());
        assert!(matches!(
            provider.headers().await,
            Err(HttpError::InvalidRequest(_))
        ));
        let dir = tempfile::tempdir().unwrap();
        let mut config = ForgeAccessConfig {
            header_name: Some("X-Access".into()),
            header_command: vec![dir.path().join("missing").to_str().unwrap().into()],
            ..config
        };
        let provider = AccessHeaderProvider::new(id(), "example.com", config.clone());
        assert!(matches!(
            provider.headers().await,
            Err(HttpError::InvalidRequest(_))
        ));
        config.header_command = vec!["sh".into(), "-c".into(), "exit 1".into()];
        let provider = AccessHeaderProvider::new(id(), "example.com", config);
        assert!(matches!(
            provider.headers().await,
            Err(HttpError::AccessExpired { .. })
        ));
    }

    #[tokio::test]
    async fn access_headers_trim_json_and_zero_ttl_refreshes_every_time() {
        let config = ForgeAccessConfig {
            headers_json_command: vec!["sh".into(), "-c".into(),
                r#"printf '{" X-Access ": " %s "}' "$GH_PROMPT_DISABLED:$GIT_TERMINAL_PROMPT:$NO_COLOR""#.into()],
            ttl_secs: 0,
            ..access()
        };
        let provider = AccessHeaderProvider::new(id(), "example.com", config);
        let (first, headers) = provider.headers_versioned().await.unwrap();
        assert_eq!(headers[0].0, "X-Access");
        assert_eq!(headers[0].1.expose(), "1:0:1");
        assert_ne!(first, provider.headers_versioned().await.unwrap().0);
    }

    #[tokio::test]
    async fn cancellation_terminates_a_descendant_after_the_helper_leader_exits() {
        let dir = tempfile::tempdir().unwrap();
        let started = dir.path().join("started");
        let survived = dir.path().join("survived");
        let argv = vec![
            "sh".into(),
            "-c".into(),
            r#"(sleep 0.5; touch "$2") & touch "$1"; exit 0"#.into(),
            "sh".into(),
            started.display().to_string(),
            survived.display().to_string(),
        ];
        let command =
            tokio::spawn(async move { run_command(&argv, Duration::from_secs(10)).await });
        tokio::time::timeout(Duration::from_secs(3), async {
            while !started.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        command.abort();
        assert!(command.await.is_err());
        tokio::time::sleep(Duration::from_millis(550)).await;
        assert!(!survived.exists());
    }

    #[tokio::test]
    async fn normal_exit_disarms_the_group_guard() {
        let dir = tempfile::tempdir().unwrap();
        let survived = dir.path().join("done");
        let argv = vec![
            "sh".into(),
            "-c".into(),
            r#"(sleep 0.2; touch "$1") >/dev/null 2>&1 & printf token"#.into(),
            "sh".into(),
            survived.display().to_string(),
        ];
        assert!(run_command(&argv, Duration::from_secs(3)).await.is_ok());
        tokio::time::timeout(Duration::from_secs(3), async {
            while !survived.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn timeout_terminates_child_processes_holding_the_pipes() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("survived");
        let argv = [
            "sh",
            "-c",
            "(sleep 0.4; touch \"$1\") & wait",
            "sh",
            marker.to_str().unwrap(),
        ]
        .map(str::to_owned);
        assert!(matches!(
            run_command(&argv, Duration::from_millis(100)).await,
            Err(CommandError::Unavailable)
        ));
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert!(!marker.exists());
    }

    #[test]
    fn resolved_token_source_renders_exact_status_strings() {
        assert_eq!(
            ResolvedTokenSource::EnvVar("GITHUB_TOKEN".into()).describe(),
            "GITHUB_TOKEN"
        );
        assert_eq!(
            ResolvedTokenSource::EnvVar("GH_TOKEN".into()).describe(),
            "GH_TOKEN"
        );
        assert_eq!(
            ResolvedTokenSource::Command(command_label(&[
                "gh".into(),
                "auth".into(),
                "token".into(),
                "--hostname".into(),
                "github.com".into()
            ]))
            .describe(),
            "gh auth token"
        );
        assert_eq!(ResolvedTokenSource::ConfigFile.describe(), "config.toml");
        assert_eq!(
            ResolvedTokenSource::LoginShell("GITHUB_TOKEN".into()).describe(),
            "GITHUB_TOKEN in the login shell"
        );
        assert_eq!(
            ResolvedTokenSource::LoginShell("GH_TOKEN".into()).describe(),
            "GH_TOKEN in the login shell"
        );
    }

    #[tokio::test]
    async fn ambient_provider_falls_through_on_enoent_nonzero_and_empty_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let rc = home.path().join("rc");
        std::fs::write(home.path().join(".profile"), "").unwrap();
        std::fs::write(
            &rc,
            "export PERCH_TEST_SHELL_TOKEN=shell-fallback-secret\nexport UNRELATED_VAR=should-not-leak\n",
        )
        .unwrap();

        let shell_env = vec![
            ("HOME".into(), home.path().to_string_lossy().into_owned()),
            ("ENV".into(), rc.to_string_lossy().into_owned()),
        ];

        // 1. Missing binary (ENOENT) falls through to static config.token.
        let missing_cmd = dir
            .path()
            .join("nonexistent-gh")
            .to_string_lossy()
            .into_owned();
        let provider = TokenProvider::new(
            id(),
            ForgeAuthConfig {
                token_env: vec!["PERCH_TEST_UNSET_A".into()],
                token_command: vec![missing_cmd.clone()],
                token: Some("static-fallback-token".into()),
                ..Default::default()
            },
        )
        .with_ambient_discovery(true, true);
        assert_eq!(
            provider.resolve().await.unwrap().unwrap().expose(),
            "static-fallback-token"
        );
        assert_eq!(provider.credential_source().as_deref(), Some("config.toml"));

        // 2. Non-zero exit and empty stdout fall through to login shell when config.token is absent.
        for cmd in [
            vec![missing_cmd],
            vec!["sh".into(), "-c".into(), "exit 1".into()],
            vec!["sh".into(), "-c".into(), "printf '   '".into()],
        ] {
            let provider = TokenProvider::new(
                id(),
                ForgeAuthConfig {
                    token_env: vec!["PERCH_TEST_SHELL_TOKEN".into()],
                    token_command: cmd,
                    token: None,
                    ..Default::default()
                },
            )
            .with_ambient_discovery(true, true)
            .with_test_login_shell("/bin/sh", shell_env.clone());
            assert_eq!(
                provider.resolve().await.unwrap().unwrap().expose(),
                "shell-fallback-secret"
            );
            assert_eq!(
                provider.credential_source().as_deref(),
                Some("PERCH_TEST_SHELL_TOKEN in the login shell")
            );
        }

        // Only requested token_env was recorded as a secret, never unrelated env vars.
        let secrets = recent_auth_secrets();
        assert!(secrets
            .iter()
            .any(|s| s.expose() == "shell-fallback-secret"));
        assert!(!secrets.iter().any(|s| s.expose() == "should-not-leak"));

        // 3. Without login shell token or config.token, returns Ok(None) rather than Unauthorized.
        std::fs::write(&rc, "").unwrap();
        let provider = TokenProvider::new(
            id(),
            ForgeAuthConfig {
                token_env: vec!["PERCH_TEST_SHELL_TOKEN".into()],
                token_command: vec!["sh".into(), "-c".into(), "exit 1".into()],
                token: None,
                ..Default::default()
            },
        )
        .with_ambient_discovery(true, true)
        .with_test_login_shell("/bin/sh", shell_env);
        assert!(provider.resolve().await.unwrap().is_none());
        assert_eq!(provider.credential_source(), None);
    }

    #[tokio::test]
    async fn ambient_provider_never_caches_none_and_picks_up_later_login() {
        let dir = tempfile::tempdir().unwrap();
        let token_file = dir.path().join("gh-token");
        let provider = TokenProvider::new(
            id(),
            ForgeAuthConfig {
                token_command: vec![
                    "sh".into(),
                    "-c".into(),
                    "cat \"$1\"".into(),
                    "sh".into(),
                    token_file.to_string_lossy().into_owned(),
                ],
                ..Default::default()
            },
        )
        .with_ambient_discovery(true, false);

        // First resolve fails (non-zero exit because file does not exist yet) -> Ok(None).
        let (gen0, tok0) = provider.resolve_versioned().await.unwrap();
        assert!(tok0.is_none());
        let v0 = provider.version();

        // Write token (simulating `gh auth login` after launch).
        std::fs::write(&token_file, "logged-in-after-launch\n").unwrap();
        let (gen1, tok1) = provider.resolve_versioned().await.unwrap();
        assert_ne!(gen0, gen1);
        assert_eq!(tok1.unwrap().expose(), "logged-in-after-launch");
        assert_ne!(v0, provider.version());
    }

    #[tokio::test]
    async fn run_command_searches_extra_install_dirs_and_augments_child_path() {
        use std::os::unix::fs::PermissionsExt;

        let empty = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let sub_dir = tempfile::tempdir().unwrap();

        let helper = install.path().join("fake-gh");
        let sub_tool = sub_dir.path().join("fake-subtool");
        std::fs::write(&sub_tool, "#!/bin/sh\nprintf subtool-token\n").unwrap();
        std::fs::set_permissions(&sub_tool, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Wrapper invokes `fake-subtool` by bare name, relying on augmented PATH.
        std::fs::write(&helper, "#!/bin/sh\nfake-subtool\n").unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();

        let bare = OsStr::new("/nonexistent-a:/nonexistent-b");
        assert_eq!(
            resolve_program_in(
                "fake-gh",
                Some(bare),
                &[empty.path().to_path_buf(), install.path().to_path_buf()]
            ),
            helper
        );
        assert_eq!(
            resolve_program_in("fake-gh", Some(bare), &[empty.path().to_path_buf()]),
            PathBuf::from("fake-gh")
        );

        let extra = vec![install.path().to_path_buf(), sub_dir.path().to_path_buf()];
        let out = run_command_with_path(
            &["fake-gh".into()],
            Duration::from_secs(3),
            Some(bare),
            &extra,
            CommandMode::Normal,
        )
        .await
        .unwrap();
        assert_eq!(out.as_str(), "subtool-token");
    }

    #[test]
    fn login_shell_handles_marks_timeouts_and_background_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let beat = dir.path().join("beat");
        let mut command = std::process::Command::new("/bin/sh");
        command.args([
            "-c",
            &format!(
                "(while :; do : > '{}'; sleep 0.05; done) & \
                 printf '{MARK}GITHUB_TOKEN=ghp_prompt\\n{MARK}'; wait",
                beat.display()
            ),
        ]);
        let started = std::time::Instant::now();
        let said = said_within(command, Duration::from_secs(30));
        assert!(started.elapsed() < Duration::from_secs(10));
        let found = tokens_in(&said, &["GITHUB_TOKEN".into(), "GH_TOKEN".into()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "GITHUB_TOKEN");
        assert_eq!(found[0].1.expose(), "ghp_prompt");

        let _ = std::fs::remove_file(&beat);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!beat.exists(), "the job outlived the shell");

        let mut slow = std::process::Command::new("/bin/sh");
        slow.args(["-c", "sleep 30"]);
        let started = std::time::Instant::now();
        assert_eq!(said_within(slow, Duration::from_millis(200)), "");
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(
            said_within(std::process::Command::new("/nonexistent/sh"), SHELL_WAIT),
            ""
        );
    }

    #[test]
    fn resolve_program_in_skips_non_executable_path_entries() {
        let non_exec_dir = tempfile::tempdir().unwrap();
        let exec_dir = tempfile::tempdir().unwrap();

        let decoy = non_exec_dir.path().join("fake-gh");
        std::fs::write(&decoy, "#!/bin/sh\necho no\n").unwrap();
        std::fs::set_permissions(&decoy, std::fs::Permissions::from_mode(0o644)).unwrap();

        let real = exec_dir.path().join("fake-gh");
        std::fs::write(&real, "#!/bin/sh\necho yes\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path_env = std::env::join_paths([non_exec_dir.path(), exec_dir.path()]).unwrap();
        assert_eq!(resolve_program_in("fake-gh", Some(&path_env), &[]), real);
    }

    #[test]
    fn augmented_path_seeds_system_dirs_when_unset() {
        let extra = PathBuf::from("/opt/custom/bin");
        let joined = augmented_path(None, std::slice::from_ref(&extra)).unwrap();
        let dirs: Vec<_> = std::env::split_paths(&joined).collect();
        assert_eq!(
            dirs,
            vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin"), extra]
        );
    }

    #[tokio::test]
    async fn ambient_command_config_error_is_preserved_after_login_shell_miss() {
        let dir = tempfile::tempdir().unwrap();
        let unexecutable = dir.path().join("not-executable");
        std::fs::write(&unexecutable, "#!/bin/sh\necho token\n").unwrap();
        std::fs::set_permissions(&unexecutable, std::fs::Permissions::from_mode(0o644)).unwrap();

        let provider = TokenProvider::new(
            id(),
            ForgeAuthConfig {
                token_env: vec!["PERCH_TEST_UNSET_ENV_VAR_FOR_CONFIG_ERR".into()],
                token_command: vec![unexecutable.display().to_string()],
                ..Default::default()
            },
        )
        .with_ambient_discovery(true, true)
        .with_test_login_shell("/nonexistent/sh", vec![]);

        let err = provider.resolve().await.unwrap_err();
        assert!(
            matches!(err, HttpError::InvalidRequest(_)),
            "expected InvalidRequest for invalid token_command after empty login shell, got {err:?}"
        );
    }
}
