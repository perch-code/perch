//! Resolve a gateway environment before reserving or starting an agent process.
use crate::{is_hard_scrubbed_env, is_scrubbed_env_with_passthrough, Backend};
use futures_util::{stream, StreamExt, TryStreamExt};
use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_OUTPUT: usize = 32 * 1024;
const MAX_STDERR: usize = 1024;
const MAX_HISTORY: usize = 256;
const CONFIG_DIR_VARS: [&str; 3] = ["HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME"];

type Values = BTreeMap<String, String>;
type CacheSlot = Arc<tokio::sync::Mutex<Option<(Instant, Values)>>>;
static CACHE: LazyLock<Mutex<VecDeque<(AgentEnvConfig, CacheSlot)>>> =
    LazyLock::new(Mutex::default);
static SECRET_HISTORY: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

#[derive(Clone, Default, PartialEq, Eq)]
pub struct AgentEnvConfig {
    pub env_passthrough: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub env_commands: BTreeMap<String, Vec<String>>,
    pub hard_scrub: Vec<String>,
    pub respect_user_config: bool,
}

/// Only a fully resolved environment can be passed to a backend.
#[derive(Clone, Default)]
pub struct ResolvedAgentEnv {
    pub(crate) config: Arc<AgentEnvConfig>,
    values: Values,
}

impl fmt::Debug for AgentEnvConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentEnvConfig")
            .field("env", &self.env.keys())
            .field("env_commands", &self.env_commands.keys())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ResolvedAgentEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedAgentEnv")
            .field("env", &self.values.keys())
            .finish_non_exhaustive()
    }
}

fn hard_scrubbed(name: &str, custom: &[String]) -> bool {
    is_hard_scrubbed_env(name) || custom.iter().any(|key| key.eq_ignore_ascii_case(name))
}

fn cache_slot(config: &AgentEnvConfig) -> CacheSlot {
    let mut entries = CACHE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(index) = entries.iter().position(|(key, _)| key == config) {
        if let Some(entry) = entries.remove(index) {
            let slot = entry.1.clone();
            entries.push_back(entry);
            return slot;
        }
    }
    let slot = CacheSlot::default();
    if entries.len() == 64 {
        // Don't evict an in-progress resolution while its waiters still need it.
        let Some(index) = entries
            .iter()
            .position(|(_, slot)| Arc::strong_count(slot) == 1)
        else {
            return slot;
        };
        entries.remove(index);
    }
    entries.push_back((config.clone(), slot.clone()));
    slot
}

impl AgentEnvConfig {
    /// Forget successful helper results when the user explicitly reloads configuration.
    pub fn clear_command_cache() {
        CACHE
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }

    pub async fn resolve_async(&self) -> Result<ResolvedAgentEnv, String> {
        self.resolve(COMMAND_TIMEOUT, CACHE_TTL).await
    }

    async fn resolve(&self, timeout: Duration, ttl: Duration) -> Result<ResolvedAgentEnv, String> {
        for key in self.env.keys().chain(self.env_commands.keys()) {
            if key.is_empty() || key.contains(['=', '\0']) {
                return Err("invalid environment variable name in agent configuration".into());
            }
        }
        let mut values = Values::new();
        for (key, value) in &self.env {
            if hard_scrubbed(key, &self.hard_scrub) {
                continue;
            }
            if value.contains('\0') {
                return Err(format!("invalid environment value for {key}"));
            }
            values.insert(key.clone(), value.clone());
        }
        if !self.env_commands.is_empty() {
            let slot = cache_slot(self);
            let mut cached = slot.lock().await;
            if let Some((_, commands)) = cached.as_ref().filter(|(at, _)| at.elapsed() < ttl) {
                values.extend(commands.clone());
            } else {
                let mut helpers = Vec::new();
                for (key, argv) in &self.env_commands {
                    if !hard_scrubbed(key, &self.hard_scrub) {
                        helpers.push(async move {
                            let value = run_helper(key, argv, self, timeout).await?;
                            if CONFIG_DIR_VARS.contains(&key.as_str()) {
                                validate_dir(key, value.as_ref())?;
                            }
                            remember_secret(key, &value);
                            Ok::<_, String>((key.clone(), value))
                        });
                    }
                }
                let commands: Values = stream::iter(helpers)
                    .buffer_unordered(16)
                    .try_collect()
                    .await?;
                values.extend(commands.clone());
                *cached = Some((Instant::now(), commands));
            }
        }
        let resolved = ResolvedAgentEnv {
            values,
            config: Arc::new(self.clone()),
        };
        resolved.validate_config_dirs()?;
        Ok(resolved)
    }
}

fn validate_dir(name: &str, value: &std::ffi::OsStr) -> Result<(), String> {
    if !value.is_empty() && !Path::new(value).is_absolute() {
        return Err(format!("{name} must be an absolute path"));
    }
    Ok(())
}

impl ResolvedAgentEnv {
    pub fn apply(&self, command: &mut Command) {
        self.apply_inner(command, None);
    }

    pub fn apply_for(&self, backend: Backend, command: &mut Command) {
        self.apply_inner(command, Some(backend));
    }

    fn apply_inner(&self, command: &mut Command, backend: Option<Backend>) {
        remove_names(command, |name| {
            hard_scrubbed(name, &self.config.hard_scrub)
                || (is_scrubbed_env_with_passthrough(name, &self.config.env_passthrough)
                    && !(backend == Some(Backend::OpenCode) && name == "OPENCODE_API_KEY"))
        });
        command.envs(&self.values);
    }

    /// Look up a value as a child would see it, including a configured HOME.
    pub fn var_os(&self, name: &str) -> Option<OsString> {
        self.values.get(name).map(Into::into).or_else(|| {
            if hard_scrubbed(name, &self.config.hard_scrub)
                || is_scrubbed_env_with_passthrough(name, &self.config.env_passthrough)
            {
                None
            } else {
                std::env::var_os(name)
            }
        })
    }

    pub(crate) fn validate_config_dirs(&self) -> Result<(), String> {
        for name in CONFIG_DIR_VARS {
            if let Some(value) = self.var_os(name) {
                validate_dir(name, &value)?;
            }
        }
        Ok(())
    }

    pub fn home(&self) -> Option<PathBuf> {
        self.var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    }

    pub fn codex_home(&self) -> Option<PathBuf> {
        self.var_os("CODEX_HOME")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| self.home().map(|home| home.join(".codex")))
            .filter(|path| path.is_absolute())
    }

    pub fn claude_user_settings_file(&self, _cwd: &Path) -> Option<PathBuf> {
        let dir = self
            .var_os("CLAUDE_CONFIG_DIR")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| self.home().map(|h| h.join(".claude")))?;
        dir.is_absolute().then(|| dir.join("settings.json"))
    }

    /// Forward safe `env` entries from the user's Claude settings file into the
    /// child process environment when `--setting-sources ""` skips that file.
    /// Keeps gateway tokens out of `argv` and run logs while letting Perch's
    /// explicit `[agent.env]` values and forge-token scrubbing take precedence.
    pub(crate) fn apply_claude_user_settings_env(&self, cwd: &Path, command: &mut Command) {
        let Some(file) = self.claude_user_settings_file(cwd) else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(file) else {
            return;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            return;
        };
        let Some(env_map) = value.get("env").and_then(serde_json::Value::as_object) else {
            return;
        };
        for (key, raw) in env_map {
            let Some(val) = raw.as_str() else {
                continue;
            };
            if key.is_empty()
                || key.contains(['=', '\0'])
                || val.contains('\0')
                || hard_scrubbed(key, &self.config.hard_scrub)
                || self.values.contains_key(key)
                || matches!(
                    key.as_str(),
                    "HOME"
                        | "PATH"
                        | "CLAUDE_CONFIG_DIR"
                        | "CODEX_HOME"
                        | "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD"
                )
            {
                continue;
            }
            command.env(key, val);
        }
    }
}

/// Legacy callers applying static configuration only.
pub fn apply_agent_env(command: &mut Command, passthrough: &[String], overrides: &Values) {
    ResolvedAgentEnv {
        config: Arc::new(AgentEnvConfig {
            env_passthrough: passthrough.to_owned(),
            ..Default::default()
        }),
        values: overrides
            .iter()
            .filter(|(k, _)| !is_hard_scrubbed_env(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    }
    .apply(command);
}

fn remove_names(command: &mut Command, remove: impl Fn(&str) -> bool) {
    let names: Vec<_> = std::env::vars_os()
        .map(|(name, _)| name)
        .chain(command.as_std().get_envs().map(|(name, _)| name.to_owned()))
        .filter(|name| name.to_str().is_some_and(&remove))
        .collect();
    for name in names {
        command.env_remove(name);
    }
}

/// Credentials a CLI can legitimately receive still need redaction in diagnostics.
pub fn is_sensitive_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    crate::is_scrubbed_env(&upper)
        || ["KEY", "TOKEN", "AUTH", "AUTHORIZATION", "HEADER", "HEADERS"]
            .iter()
            .any(|suffix| {
                upper == *suffix
                    || upper
                        .strip_suffix(suffix)
                        .is_some_and(|prefix| prefix.ends_with('_'))
            })
}

/// Both the full configured value and credentials a CLI may log separately,
/// such as the payload of an Authorization header in a multiline header list.
pub fn credential_values(value: &str, explicit_credential: bool) -> Vec<&str> {
    let value = value.trim();
    let mut values = Vec::new();
    if !value.is_empty() && (explicit_credential || value.len() >= 6) {
        values.push(value);
    }
    for line in value.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let (payload, explicitly_secret) = line
            .split_once(':')
            .filter(|(name, rest)| {
                http::HeaderName::from_bytes(name.as_bytes()).is_ok() && !rest.starts_with("//")
            })
            .map_or((line, explicit_credential), |(name, payload)| {
                (payload.trim(), is_sensitive_env(&name.replace('-', "_")))
            });
        if !payload.is_empty() && payload != value && (explicitly_secret || payload.len() >= 6) {
            values.push(payload);
        }
        if let Some((scheme, credential)) = payload.split_once(char::is_whitespace) {
            let credential = credential.trim();
            if !credential.is_empty()
                && (scheme.eq_ignore_ascii_case("Bearer") || scheme.eq_ignore_ascii_case("Basic"))
            {
                values.push(credential);
            }
        }
    }
    values
}

/// Short credentials must occur as standalone tokens. This avoids rewriting
/// status codes, words and the home-directory abbreviation on a second pass.
pub fn credential_matches<'a>(
    text: &'a str,
    value: &'a str,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    text.match_indices(value)
        .filter_map(move |(start, matched)| {
            let end = start + matched.len();
            let word = |ch: char| ch.is_alphanumeric() || ch == '_';
            let standalone = !text[..start].chars().next_back().is_some_and(word)
                && !text[end..].starts_with(word)
                && !(value == "~" && text[end..].starts_with('/'));
            (!value.is_empty() && (value.len() >= 6 || standalone)).then_some((start, end))
        })
}

fn remember_secret(name: &str, value: &str) {
    let mut history = SECRET_HISTORY
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for secret in credential_values(value, is_sensitive_env(name)) {
        if let Some(index) = history.iter().position(|previous| previous == secret) {
            history.remove(index);
        } else if history.len() == MAX_HISTORY {
            history.pop_front();
        }
        history.push_back(secret.to_owned());
    }
}

/// Values actually produced by gateway helpers, including previous rotations.
/// Reading this bounded history never executes a command.
pub fn recent_env_command_secrets() -> Vec<String> {
    SECRET_HISTORY
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .cloned()
        .collect()
}

struct HelperGroup(Option<u32>);
impl Drop for HelperGroup {
    fn drop(&mut self) {
        crate::kill_group(self.0);
    }
}

async fn capture(
    mut pipe: impl AsyncRead + Unpin,
    bytes: &mut Vec<u8>,
    limit: usize,
    reject_excess: bool,
) -> std::io::Result<()> {
    let mut buffer = [0; 4096];
    loop {
        let n = pipe.read(&mut buffer).await?;
        if n == 0 {
            return Ok(());
        }
        let keep = n.min(limit - bytes.len());
        bytes.extend_from_slice(&buffer[..keep]);
        if reject_excess && keep < n {
            return Err(std::io::Error::other(
                "helper output exceeded the size limit",
            ));
        }
    }
}

fn diagnostic(key: &str, stderr: &[u8], stdout: &[u8], config: &AgentEnvConfig) -> String {
    let mut message = String::from_utf8_lossy(stderr).into_owned();
    let mut secrets = recent_env_command_secrets();
    let mut collect = |name: &str, value: &str, helper: bool| {
        let sensitive = hard_scrubbed(name, &config.hard_scrub) || is_sensitive_env(name);
        if sensitive || helper {
            secrets.extend(
                credential_values(value, sensitive)
                    .into_iter()
                    .map(str::to_owned),
            );
        }
    };
    for (name, value) in &config.env {
        collect(name, value, false);
    }
    for (name, value) in std::env::vars_os() {
        if let (Some(name), Some(value)) = (name.to_str(), value.to_str()) {
            collect(name, value, false);
        }
    }
    collect(key, &String::from_utf8_lossy(stdout), true);
    secrets.sort_unstable_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.dedup();
    message.retain(|c| c != '\0');
    for secret in secrets {
        let ranges: Vec<_> = credential_matches(&message, &secret).collect();
        for (start, end) in ranges.into_iter().rev() {
            message.replace_range(start..end, "\0");
        }
    }
    message = message.replace('\0', "[redacted]");
    message.retain(|c| !c.is_control() || c == '\n' || c == '\t');
    message.trim().chars().take(MAX_STDERR).collect()
}

async fn run_helper(
    key: &str,
    argv: &[String],
    config: &AgentEnvConfig,
    timeout: Duration,
) -> Result<String, String> {
    let (program, args) = argv
        .split_first()
        .filter(|(program, _)| !program.is_empty())
        .ok_or_else(|| format!("env_commands.{key} has no executable"))?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    remove_names(&mut cmd, |name| hard_scrubbed(name, &config.hard_scrub));
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("env_commands.{key} failed to start: {e}"))?;
    let mut group = HelperGroup(child.id());
    let out = child.stdout.take().expect("piped stdout");
    let err = child.stderr.take().expect("piped stderr");
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let result = tokio::time::timeout(timeout, async {
        tokio::try_join!(
            capture(out, &mut stdout, MAX_OUTPUT, true),
            capture(err, &mut stderr, MAX_STDERR, false)
        )?;
        // Keep the leader unreaped until descendants have closed the pipes.
        // Timeout or cancellation drops the group guard before the child.
        let status = child.wait().await?;
        group.0 = None;
        Ok::<_, std::io::Error>(status)
    })
    .await;
    let failure = match result {
        Ok(Ok(status)) if status.success() => {
            let value = std::str::from_utf8(&stdout)
                .map(str::trim)
                .ok()
                .filter(|value| !value.is_empty() && !value.contains('\0'));
            if let Some(value) = value {
                return Ok(value.to_owned());
            }
            "returned an empty or invalid environment value".into()
        }
        Ok(Ok(status)) => format!("exited with {status}"),
        Ok(Err(error)) => error.to_string(),
        Err(_) => format!("timed out after {} ms", timeout.as_millis()),
    };
    let details = diagnostic(key, &stderr, &stdout, config);
    let mut message = format!("env_commands.{key} {failure}");
    if !details.is_empty() {
        message.push_str(": ");
        message.push_str(&details);
    }
    Err(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str, args: &[&Path]) -> Vec<String> {
        ["sh", "-c", script, "env-command"]
            .into_iter()
            .map(str::to_owned)
            .chain(args.iter().map(|p| p.to_str().unwrap().to_owned()))
            .collect()
    }

    #[test]
    fn diagnostics_keep_status_codes_and_split_static_and_generated_gateway_headers() {
        let config = AgentEnvConfig {
            env: BTreeMap::from([
                ("NO_COLOR".into(), "1".into()),
                (
                    "ANTHROPIC_CUSTOM_HEADERS".into(),
                    "X-Gateway: static-opaque\nAuthorization: Basic static-basic-auth".into(),
                ),
            ]),
            ..Default::default()
        };
        remember_secret(
            "DYNAMIC_GATEWAY",
            "Authorization: Bearer rotating-opaque\nX-Company: extracted-opaque",
        );
        let stderr = b"HTTP 401: exit 1 at ~/.cli dev on; static-opaque static-basic-auth rotating-opaque extracted-opaque";
        let error = diagnostic("GATEWAY_REGION", stderr, b"dev", &config);
        assert_eq!(
            error,
            "HTTP 401: exit 1 at ~/.cli dev on; [redacted] [redacted] [redacted] [redacted]"
        );
        assert!(credential_values("~", false).is_empty());
        assert!(credential_values("on", false).is_empty());
        assert!(credential_values("Authorization: Basic abc", false).contains(&"abc"));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_helper_group_leader_is_unreaped_while_descendants_hold_its_pipes() {
        let temp = tempfile::tempdir().unwrap();
        let leader = temp.path().join("leader");
        let release = temp.path().join("release");
        let cfg = AgentEnvConfig {
            env_commands: BTreeMap::from([(
                "PROBE".into(),
                shell(
                    r#"echo $$ > "$1"; (while ! test -f "$2"; do sleep 0.02; done; echo value) & exit 0"#,
                    &[&leader, &release],
                ),
            )]),
            ..Default::default()
        };
        let resolved = tokio::spawn(async move { cfg.resolve_async().await });
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(pid) = std::fs::read_to_string(&leader) {
                    if std::fs::read_to_string(format!("/proc/{}/stat", pid.trim()))
                        .is_ok_and(|stat| stat.contains(") Z "))
                    {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        std::fs::write(release, "").unwrap();
        assert_eq!(
            resolved.await.unwrap().unwrap().var_os("PROBE").unwrap(),
            "value"
        );
    }

    #[tokio::test]
    async fn an_empty_home_cannot_resolve_user_configs_in_the_checkout() {
        let env = AgentEnvConfig {
            env: BTreeMap::from([
                ("HOME".into(), String::new()),
                ("CLAUDE_CONFIG_DIR".into(), String::new()),
                ("CODEX_HOME".into(), String::new()),
            ]),
            ..Default::default()
        }
        .resolve_async()
        .await
        .unwrap();
        assert!(env
            .claude_user_settings_file(Path::new("/checkout"))
            .is_none());
        assert!(env.codex_home().is_none());
    }

    #[tokio::test]
    async fn agent_configuration_directories_must_be_absolute() {
        for name in ["HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME"] {
            let cfg = AgentEnvConfig {
                env: BTreeMap::from([(name.into(), "checkout/config".into())]),
                ..Default::default()
            };
            assert_eq!(
                cfg.resolve_async().await.unwrap_err(),
                format!("{name} must be an absolute path")
            );
        }
    }

    #[tokio::test]
    async fn concurrent_helpers_and_waiters_share_only_successful_results_until_expiry() {
        let temp = tempfile::tempdir().unwrap();
        let count = temp.path().join("count");
        let ready = temp.path().join("ready");
        let value = temp.path().join("value");
        std::fs::write(&value, "first-fixture-value").unwrap();
        // A serial resolver deadlocks because A depends on B starting.
        let cfg = AgentEnvConfig {
            env_commands: BTreeMap::from([
                (
                    "A".into(),
                    shell(
                        r#"while ! test -f "$1"; do sleep 0.01; done; echo run >> "$2"; cat "$3""#,
                        &[&ready, &count, &value],
                    ),
                ),
                ("B".into(), shell(r#"touch "$1"; echo ready"#, &[&ready])),
            ]),
            ..Default::default()
        };
        let (first, concurrent) = tokio::join!(cfg.resolve_async(), cfg.resolve_async());
        for result in [first, concurrent] {
            assert_eq!(result.unwrap().var_os("A").unwrap(), "first-fixture-value");
        }
        assert_eq!(std::fs::read_to_string(&count).unwrap(), "run\n");
        std::fs::write(&value, "rotated-fixture-value").unwrap();
        assert_eq!(
            cfg.resolve(COMMAND_TIMEOUT, Duration::ZERO)
                .await
                .unwrap()
                .var_os("A")
                .unwrap(),
            "rotated-fixture-value"
        );
        let secrets = recent_env_command_secrets();
        for value in ["first-fixture-value", "rotated-fixture-value"] {
            assert!(secrets.iter().any(|s| s == value));
        }
        std::fs::remove_file(&value).unwrap();
        assert!(cfg.resolve(COMMAND_TIMEOUT, Duration::ZERO).await.is_err());
    }

    #[tokio::test]
    async fn helper_failure_reports_bounded_stderr_and_excludes_secrets_and_arguments() {
        let config = AgentEnvConfig {
            env: BTreeMap::from([("GATEWAY_HEADER".into(), "test-credential".into())]),
            env_commands: BTreeMap::from([("HEADER".into(), shell("echo 'gateway rejected test-credential' >&2; head -c 65536 /dev/zero | tr '\\000' x >&2; exit 9", &[]))]),
            ..Default::default()
        };
        let error = config.resolve_async().await.unwrap_err();
        assert!(
            error.contains("HEADER") && error.contains("9") && error.contains("gateway rejected")
        );
        assert!(!error.contains("test-credential") && !error.contains("/dev/zero"));
        assert!(error.len() < MAX_STDERR + 100);
        assert!(!format!("{config:?}").contains("test-credential"));
    }

    #[tokio::test]
    async fn timeout_and_cancellation_stop_descendants_holding_the_output_pipes() {
        let temp = tempfile::tempdir().unwrap();
        for cancel in [true, false] {
            let ready = temp.path().join(format!("ready-{cancel}"));
            let leaked = temp.path().join(format!("leaked-{cancel}"));
            let cfg = AgentEnvConfig {
                env_commands: BTreeMap::from([(
                    "LATE".into(),
                    shell(
                        r#"(sleep 0.6; touch "$2") & echo waiting >&2; touch "$1"; wait"#,
                        &[&ready, &leaked],
                    ),
                )]),
                ..Default::default()
            };
            let timeout = if cancel {
                Duration::from_secs(2)
            } else {
                Duration::from_millis(200)
            };
            let task = tokio::spawn(async move { cfg.resolve(timeout, Duration::ZERO).await });
            tokio::time::timeout(Duration::from_secs(2), async {
                while !ready.exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            if cancel {
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                let error = task.await.unwrap().unwrap_err();
                assert!(error.contains("timed out") && error.contains("waiting"));
            }
            tokio::time::sleep(Duration::from_millis(650)).await;
            assert!(!leaked.exists());
        }
    }

    #[tokio::test]
    async fn a_large_or_empty_or_invalid_result_refuses_the_launch() {
        for script in ["head -c 32769 /dev/zero", "true", "printf '\\377'"] {
            let cfg = AgentEnvConfig {
                env_commands: BTreeMap::from([("GATEWAY".into(), shell(script, &[]))]),
                ..Default::default()
            };
            assert!(cfg.resolve_async().await.unwrap_err().contains("GATEWAY"));
        }
    }

    #[tokio::test]
    async fn claude_user_settings_env_forwards_gateway_vars_safely() {
        let dir = tempfile::tempdir().unwrap();
        let claude_dir = dir.path().join(".claude");
        std::fs::create_dir(&claude_dir).unwrap();
        std::fs::write(
            claude_dir.join("settings.json"),
            serde_json::json!({
                "env": {
                    "ANTHROPIC_BASE_URL": "https://gateway.internal",
                    "ANTHROPIC_API_KEY": "from-user-settings",
                    "PERCH_EXPLICIT": "from-settings-should-lose",
                    "GITHUB_TOKEN": "scrubbed-forge-token",
                    "HOME": "/tmp/hijacked-home",
                    "CLAUDE_CONFIG_DIR": "/tmp/hijacked-config",
                    "CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD": "1"
                }
            })
            .to_string(),
        )
        .unwrap();

        let resolved = AgentEnvConfig {
            env: BTreeMap::from([
                ("HOME".into(), dir.path().to_string_lossy().into_owned()),
                ("PERCH_EXPLICIT".into(), "from-perch-config".into()),
            ]),
            ..Default::default()
        }
        .resolve_async()
        .await
        .unwrap();

        let mut cmd = Command::new("true");
        resolved.apply_for(Backend::ClaudeCode, &mut cmd);
        resolved.apply_claude_user_settings_env(dir.path(), &mut cmd);
        let envs: BTreeMap<String, Option<String>> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(
            envs.get("ANTHROPIC_BASE_URL").and_then(Option::as_deref),
            Some("https://gateway.internal")
        );
        assert_eq!(
            envs.get("ANTHROPIC_API_KEY").and_then(Option::as_deref),
            Some("from-user-settings")
        );
        assert_eq!(
            envs.get("PERCH_EXPLICIT").and_then(Option::as_deref),
            Some("from-perch-config")
        );
        assert_ne!(
            envs.get("GITHUB_TOKEN").and_then(Option::as_deref),
            Some("scrubbed-forge-token")
        );
        assert_eq!(
            envs.get("HOME").and_then(Option::as_deref),
            Some(dir.path().to_str().unwrap())
        );
        assert_ne!(
            envs.get("CLAUDE_CONFIG_DIR").and_then(Option::as_deref),
            Some("/tmp/hijacked-config")
        );
        assert!(envs
            .get("CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD")
            .and_then(Option::as_deref)
            .is_none());
    }
}
