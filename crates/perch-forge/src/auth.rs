//! Non-interactive token and corporate reverse-proxy access header resolution.
//!
//! Every subprocess runs with `stdin(Stdio::null())`, a strict timeout, and
//! `kill_on_drop(true)` so a headless daemon never blocks waiting for a
//! browser login or TTY prompt.

use std::collections::BTreeMap;
use std::fmt;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use perch_core::{ForgeAccessConfig, ForgeAuthConfig, ForgeId};
use tokio::process::Command;

use crate::error::ForgeError;

const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

/// Wrapper around a credential string that never prints its contents in
/// `Debug` output or tracing spans.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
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

/// Resolves a primary forge credential from environment variables, a
/// non-interactive CLI command, or a fallback static token.
pub struct TokenProvider {
    forge_id: ForgeId,
    config: ForgeAuthConfig,
    timeout: Duration,
    cached: Mutex<Option<SecretString>>,
}

impl TokenProvider {
    pub fn new(forge_id: ForgeId, config: ForgeAuthConfig) -> Self {
        Self {
            forge_id,
            config,
            timeout: DEFAULT_COMMAND_TIMEOUT,
            cached: Mutex::new(None),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn invalidate(&self) {
        if let Ok(mut guard) = self.cached.lock() {
            *guard = None;
        }
    }

    /// Resolve a token, returning `Ok(None)` when no token source is configured.
    pub async fn resolve(&self) -> Result<Option<SecretString>, ForgeError> {
        if let Ok(guard) = self.cached.lock() {
            if let Some(token) = guard.as_ref() {
                return Ok(Some(token.clone()));
            }
        }

        // 1. Environment variables in configured priority order.
        for var in &self.config.token_env {
            if let Ok(val) = std::env::var(var) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    let secret = SecretString::new(trimmed.to_string());
                    self.store_cache(&secret);
                    return Ok(Some(secret));
                }
            }
        }

        // 2. Non-interactive token command (e.g. `gh auth token`, `glab config get token`).
        if !self.config.token_command.is_empty() {
            if let Ok(stdout) = run_command(&self.config.token_command, self.timeout).await {
                let trimmed = stdout.trim();
                if !trimmed.is_empty() {
                    let secret = SecretString::new(trimmed.to_string());
                    self.store_cache(&secret);
                    return Ok(Some(secret));
                }
            }
        }

        // 3. Static fallback token from config.toml.
        if let Some(token) = self
            .config
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let secret = SecretString::new(token.to_string());
            self.store_cache(&secret);
            return Ok(Some(secret));
        }

        Ok(None)
    }

    pub fn forge_id(&self) -> &ForgeId {
        &self.forge_id
    }

    fn store_cache(&self, secret: &SecretString) {
        if let Ok(mut guard) = self.cached.lock() {
            *guard = Some(secret.clone());
        }
    }
}

struct CachedAccessHeaders {
    headers: Vec<(String, SecretString)>,
    expires_at: Instant,
}

/// Resolves and TTL-caches reverse-proxy / zero-trust access headers
/// (for example `cf-access-token` from `cloudflared access token -app ...`).
pub struct AccessHeaderProvider {
    forge_id: ForgeId,
    host: String,
    config: ForgeAccessConfig,
    timeout: Duration,
    cached: Mutex<Option<CachedAccessHeaders>>,
}

impl AccessHeaderProvider {
    pub fn new(forge_id: ForgeId, host: impl Into<String>, config: ForgeAccessConfig) -> Self {
        Self {
            forge_id,
            host: host.into(),
            config,
            timeout: DEFAULT_COMMAND_TIMEOUT,
            cached: Mutex::new(None),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn remediation(&self) -> String {
        if let Some(hint) = self.config.remediation.as_deref().filter(|s| !s.is_empty()) {
            return hint.to_string();
        }
        if self.config.header_command.first().map(String::as_str) == Some("cloudflared") {
            return format!("Run `cloudflared access login https://{}`", self.host);
        }
        format!(
            "Refresh your corporate access session for https://{}",
            self.host
        )
    }

    pub fn invalidate(&self) {
        if let Ok(mut guard) = self.cached.lock() {
            *guard = None;
        }
    }

    pub async fn headers(&self) -> Result<Vec<(String, SecretString)>, ForgeError> {
        if let Ok(guard) = self.cached.lock() {
            if let Some(entry) = guard.as_ref() {
                if Instant::now() < entry.expires_at {
                    return Ok(entry.headers.clone());
                }
            }
        }

        let headers = self.fetch_fresh().await?;
        let ttl = Duration::from_secs(self.config.ttl_secs.max(1));
        if let Ok(mut guard) = self.cached.lock() {
            *guard = Some(CachedAccessHeaders {
                headers: headers.clone(),
                expires_at: Instant::now() + ttl,
            });
        }
        Ok(headers)
    }

    async fn fetch_fresh(&self) -> Result<Vec<(String, SecretString)>, ForgeError> {
        if !self.config.headers_json_command.is_empty() {
            let stdout = run_command(&self.config.headers_json_command, self.timeout)
                .await
                .map_err(|_| self.expired_error())?;
            let map: BTreeMap<String, String> = serde_json::from_str(stdout.trim())
                .map_err(|e| ForgeError::Decode(format!("access headers JSON: {e}")))?;
            let headers: Vec<(String, SecretString)> = map
                .into_iter()
                .filter(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty())
                .map(|(k, v)| (k, SecretString::new(v)))
                .collect();
            if headers.is_empty() {
                return Err(self.expired_error());
            }
            return Ok(headers);
        }

        if let (Some(name), false) = (
            self.config.header_name.as_deref().filter(|s| !s.is_empty()),
            self.config.header_command.is_empty(),
        ) {
            let stdout = run_command(&self.config.header_command, self.timeout)
                .await
                .map_err(|_| self.expired_error())?;
            let value = stdout.trim();
            if value.is_empty() {
                return Err(self.expired_error());
            }
            return Ok(vec![(
                name.to_string(),
                SecretString::new(value.to_string()),
            )]);
        }

        Ok(Vec::new())
    }

    pub fn expired_error(&self) -> ForgeError {
        ForgeError::AccessExpired {
            forge: self.forge_id.clone(),
            host: self.host.clone(),
            remediation: self.remediation(),
        }
    }
}

async fn run_command(argv: &[String], timeout: Duration) -> Result<String, String> {
    let Some((program, args)) = argv.split_first() else {
        return Err("empty command".into());
    };
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let child = cmd.spawn().map_err(|e| format!("spawn `{program}`: {e}"))?;
    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| format!("command `{program}` timed out after {}s", timeout.as_secs()))?
        .map_err(|e| format!("wait `{program}`: {e}"))?;

    if !output.status.success() {
        return Err(format!(
            "command `{program}` exited with {}",
            output.status.code().unwrap_or(-1)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_string_redacts_debug_output() {
        let secret = SecretString::new("glpat-super-secret-value");
        let debug = format!("{secret:?}");
        assert_eq!(debug, "[REDACTED]");
        assert!(!debug.contains("glpat"));
    }
}
