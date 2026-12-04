//! Non-interactive credentials for API requests and corporate access proxies.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use perch_core::{ForgeAccessConfig, ForgeAuthConfig, ForgeId};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use crate::error::HttpError;

const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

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

    fn invalidate(&mut self, generation: u64, revision: &AtomicU64) {
        if self.generation == generation && self.entry.take().is_some() {
            revision.fetch_add(1, Ordering::Release);
        }
    }

    fn failed(&mut self, revision: &AtomicU64) {
        self.unavailable = true;
        self.invalidate(self.generation, revision);
    }
}

/// Resolves a token from environment variables, a command, or a static fallback.
pub struct TokenProvider<I = ForgeId> {
    id: I,
    config: ForgeAuthConfig,
    require_token: bool,
    timeout: Duration,
    cache: Mutex<Cache<Option<SecretString>>>,
    revision: AtomicU64,
}

impl TokenProvider<ForgeId> {
    pub fn forge_id(&self) -> &ForgeId {
        &self.id
    }
}

impl<I: fmt::Display> TokenProvider<I> {
    pub fn new(id: I, config: ForgeAuthConfig) -> Self {
        Self {
            id,
            config,
            require_token: false,
            timeout: DEFAULT_COMMAND_TIMEOUT,
            cache: Mutex::default(),
            revision: AtomicU64::default(),
        }
    }

    /// A configured credential source must produce a token on initial resolution
    /// and after authentication is invalidated. Failed resolutions are retried.
    pub fn require_token(mut self) -> Self {
        self.require_token = true;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub(crate) fn into_service(self) -> TokenProvider<String> {
        TokenProvider {
            id: self.id.to_string(),
            config: self.config,
            require_token: self.require_token,
            timeout: self.timeout,
            cache: self.cache,
            revision: self.revision,
        }
    }

    /// Discard only the credential used by the request that received a 401.
    pub async fn invalidate(&self, generation: u64) {
        self.cache
            .lock()
            .await
            .invalidate(generation, &self.revision);
    }

    /// The committed credential identity, available even while a command runs.
    pub(crate) fn version(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub async fn resolve(&self) -> Result<Option<SecretString>, HttpError> {
        Ok(self.resolve_versioned().await?.1)
    }

    pub async fn resolve_versioned(&self) -> Result<(u64, Option<SecretString>), HttpError> {
        let mut cache = self.cache.lock().await;
        if let Some(entry) = &cache.entry {
            return Ok((cache.generation, entry.clone()));
        }
        let token = self
            .fetch()
            .await
            .inspect_err(|_| cache.failed(&self.revision))?;
        if let Some(token) = &token {
            remember_secret(token, true).inspect_err(|_| cache.failed(&self.revision))?;
        }
        let generation = cache.install(token.clone(), false, &self.revision);
        Ok((generation, token))
    }

    async fn fetch(&self) -> Result<Option<SecretString>, HttpError> {
        for name in &self.config.token_env {
            if let Ok(value) = std::env::var(name) {
                if !value.trim().is_empty() {
                    return Ok(Some(SecretString::new(value.trim())));
                }
            }
        }
        let fallback = self
            .config
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if !self.config.token_command.is_empty() {
            match run_command(&self.config.token_command, self.timeout).await {
                Ok(output) if !output.trim().is_empty() => {
                    return Ok(Some(SecretString::new(output.trim())));
                }
                Err(CommandError::Config(message)) if fallback.is_none() => {
                    return Err(HttpError::InvalidRequest(message));
                }
                Ok(_) | Err(_) if self.require_token && fallback.is_none() => {
                    return Err(HttpError::InvalidRequest(
                        "configured token_command failed to produce a token".into(),
                    ));
                }
                Ok(_) | Err(_) if fallback.is_none() => {
                    return Err(HttpError::Unauthorized {
                        provider: self.id.to_string(),
                    });
                }
                _ => {}
            }
        }
        if self.require_token && fallback.is_none() {
            return Err(HttpError::InvalidRequest(format!(
                "no token available from token_env ({})",
                self.config.token_env.join(", ")
            )));
        }
        Ok(fallback.map(SecretString::new))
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
    id: String,
    host: String,
    config: ForgeAccessConfig,
    timeout: Duration,
    cache: Mutex<Cache<(Instant, AccessHeaders)>>,
    revision: AtomicU64,
}

impl AccessHeaderProvider {
    pub fn new(id: impl fmt::Display, host: impl Into<String>, config: ForgeAccessConfig) -> Self {
        Self {
            id: id.to_string(),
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
        let mut cache = self.cache.lock().await;
        if let Some((loaded, headers)) = &cache.entry {
            if loaded.elapsed() < Duration::from_secs(self.config.ttl_secs) {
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
                CommandError::Config(message) => HttpError::InvalidRequest(message),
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

enum CommandError {
    Config(String),
    Unavailable,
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

async fn run_command(
    argv: &[String],
    timeout: Duration,
) -> Result<Zeroizing<String>, CommandError> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| CommandError::Config("empty credential command".into()))?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| CommandError::Config(format!("start credential command {program}: {e}")))?;
    #[cfg(unix)]
    let mut group = CommandGroup(child.id());
    // Keep ownership of the leader until its pipes reach EOF. Its PID cannot be
    // recycled while the group guard is armed, even if a descendant holds a pipe
    // open after the leader exits. On cancellation the guard drops before child.
    let mut stdout = child.stdout.take().expect("piped credential stdout");
    let mut stderr = child.stderr.take().expect("piped credential stderr");
    let capture = async {
        let mut output = Vec::new();
        let mut diagnostic = Vec::new();
        tokio::try_join!(
            stdout.read_to_end(&mut output),
            stderr.read_to_end(&mut diagnostic)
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
    if !output.status.success() || !output.stderr.is_empty() {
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Arc;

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

    #[cfg(unix)]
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
}
