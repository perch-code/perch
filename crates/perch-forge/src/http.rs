//! Shared HTTP transport for all forges, with custom TLS/mTLS, non-interactive
//! reverse-proxy access header injection, SSO interception detection, and
//! normalized error mapping.

use std::time::Duration;

use http::header::{
    HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, LOCATION, RETRY_AFTER,
};
use http::{Method, StatusCode};
use perch_core::{ForgeConfig, ForgeId, ForgeTlsConfig};
use reqwest::redirect::Policy;
use serde::de::DeserializeOwned;

use crate::auth::{AccessHeaderProvider, SecretString, TokenProvider};
use crate::error::ForgeError;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How a forge expects its primary API credential in HTTP headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenScheme {
    /// `Authorization: Bearer <token>` (GitHub, Bitbucket Cloud/DC, GitLab OAuth2 & PATs)
    Bearer,
    /// `PRIVATE-TOKEN: <token>` for `glpat-*` personal access tokens, and
    /// `Authorization: Bearer <token>` for OAuth2 tokens (such as `glab auth login`).
    GitLabPrivateToken,
}

/// Raw HTTP response returned by [`ForgeHttpClient::send`].
#[derive(Debug)]
pub struct HttpResponse {
    pub status: StatusCode,
    pub headers: http::HeaderMap,
    pub body: bytes::Bytes,
}

/// Shared HTTP client used by `perch-forge-gitlab`, `perch-forge-bitbucket`,
/// and future forge/gateway adapters.
pub struct ForgeHttpClient {
    forge_id: ForgeId,
    host: String,
    token_scheme: TokenScheme,
    http: reqwest::Client,
    tokens: TokenProvider,
    access: Option<AccessHeaderProvider>,
}

impl ForgeHttpClient {
    pub fn from_config(
        config: &ForgeConfig,
        token_scheme: TokenScheme,
    ) -> Result<Self, ForgeError> {
        let http = build_reqwest_client(config.tls.as_ref())?;
        let tokens = TokenProvider::new(config.id.clone(), config.auth.clone());
        let access = config
            .access
            .clone()
            .map(|a| AccessHeaderProvider::new(config.id.clone(), config.host.clone(), a));
        Ok(Self {
            forge_id: config.id.clone(),
            host: config.host.clone(),
            token_scheme,
            http,
            tokens,
            access,
        })
    }

    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.tokens = self.tokens.with_timeout(timeout);
        if let Some(access) = self.access {
            self.access = Some(access.with_timeout(timeout));
        }
        self
    }

    pub fn forge_id(&self) -> &ForgeId {
        &self.forge_id
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// Execute an HTTP request with token + optional corporate access headers.
    ///
    /// If a corporate reverse proxy intercepts the request (SSO redirect or
    /// HTML auth challenge), invalidates the cached access headers, retries
    /// once, and returns `ForgeError::AccessExpired` if still intercepted.
    pub async fn send(
        &self,
        method: Method,
        url: &str,
        body: Option<&[u8]>,
        extra_headers: &[(&str, &str)],
    ) -> Result<HttpResponse, ForgeError> {
        let mut attempted_access_refresh = false;

        loop {
            let token = self.tokens.resolve().await?;
            let access_headers = match &self.access {
                Some(provider) => provider.headers().await?,
                None => Vec::new(),
            };

            let resp = self
                .send_once(
                    method.clone(),
                    url,
                    body,
                    extra_headers,
                    token.as_ref(),
                    &access_headers,
                )
                .await?;

            if is_sso_interception(&resp, &self.host, self.access.is_some()) {
                if let Some(provider) = &self.access {
                    if !attempted_access_refresh {
                        attempted_access_refresh = true;
                        provider.invalidate();
                        continue;
                    }
                    return Err(provider.expired_error());
                }
                return Err(ForgeError::AccessExpired {
                    forge: self.forge_id.clone(),
                    host: self.host.clone(),
                    remediation: format!(
                        "Refresh your SSO access session for https://{}",
                        self.host
                    ),
                });
            }

            if resp.status == StatusCode::UNAUTHORIZED {
                self.tokens.invalidate();
                return Err(ForgeError::Unauthorized {
                    forge: self.forge_id.clone(),
                });
            }

            if resp.status == StatusCode::TOO_MANY_REQUESTS {
                let retry_after_secs = resp
                    .headers
                    .get(RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse::<u64>().ok());
                return Err(ForgeError::RateLimited {
                    forge: self.forge_id.clone(),
                    reset_epoch: None,
                    retry_after_secs,
                });
            }

            if resp.status == StatusCode::NOT_FOUND {
                return Err(ForgeError::NotFound(url.to_string()));
            }

            if resp.status == StatusCode::CONFLICT {
                let text = String::from_utf8_lossy(&resp.body).into_owned();
                return Err(ForgeError::Conflict(text));
            }

            if !resp.status.is_success() && resp.status != StatusCode::NOT_MODIFIED {
                let text = String::from_utf8_lossy(&resp.body).into_owned();
                return Err(ForgeError::Status {
                    status: resp.status.as_u16(),
                    body: text,
                });
            }

            return Ok(resp);
        }
    }

    pub async fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T, ForgeError> {
        let resp = self
            .send(Method::GET, url, None, &[("Accept", "application/json")])
            .await?;
        serde_json::from_slice(&resp.body).map_err(|e| ForgeError::Decode(e.to_string()))
    }

    pub async fn post_json<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        url: &str,
        payload: &B,
    ) -> Result<T, ForgeError> {
        let bytes =
            serde_json::to_vec(payload).map_err(|e| ForgeError::InvalidRequest(e.to_string()))?;
        let resp = self
            .send(
                Method::POST,
                url,
                Some(&bytes),
                &[
                    ("Content-Type", "application/json"),
                    ("Accept", "application/json"),
                ],
            )
            .await?;
        serde_json::from_slice(&resp.body).map_err(|e| ForgeError::Decode(e.to_string()))
    }

    async fn send_once(
        &self,
        method: Method,
        url: &str,
        body: Option<&[u8]>,
        extra_headers: &[(&str, &str)],
        token: Option<&SecretString>,
        access_headers: &[(String, SecretString)],
    ) -> Result<HttpResponse, ForgeError> {
        let mut req = self
            .http
            .request(method, url)
            .header(ACCEPT, "application/json");

        if let Some(tok) = token {
            match self.token_scheme {
                TokenScheme::Bearer => {
                    req = req.header(AUTHORIZATION, format!("Bearer {}", tok.expose()));
                }
                TokenScheme::GitLabPrivateToken => {
                    if tok.expose().starts_with("glpat-") {
                        req = req.header("PRIVATE-TOKEN", tok.expose());
                    } else {
                        req = req.header(AUTHORIZATION, format!("Bearer {}", tok.expose()));
                    }
                }
            }
        }

        for (name, value) in access_headers {
            let header_name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| ForgeError::InvalidRequest(format!("header name {name:?}: {e}")))?;
            let header_val = HeaderValue::from_str(value.expose())
                .map_err(|e| ForgeError::InvalidRequest(format!("header value for {name}: {e}")))?;
            req = req.header(header_name, header_val);
        }

        for (name, value) in extra_headers {
            req = req.header(*name, *value);
        }

        if let Some(bytes) = body {
            req = req.body(bytes.to_vec());
        }

        let resp = req
            .send()
            .await
            .map_err(|e| ForgeError::Network(e.to_string()))?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = resp
            .bytes()
            .await
            .map_err(|e| ForgeError::Network(e.to_string()))?;
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

fn build_reqwest_client(tls: Option<&ForgeTlsConfig>) -> Result<reqwest::Client, ForgeError> {
    let mut builder = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .redirect(Policy::none())
        .user_agent("perch");

    if let Some(tls) = tls {
        if let Some(ca_path) = &tls.ca_cert {
            let pem = std::fs::read(ca_path).map_err(|e| {
                ForgeError::InvalidRequest(format!("read ca_cert {}: {e}", ca_path.display()))
            })?;
            let cert = reqwest::Certificate::from_pem(&pem).map_err(|e| {
                ForgeError::InvalidRequest(format!("parse ca_cert {}: {e}", ca_path.display()))
            })?;
            builder = builder.add_root_certificate(cert);
        }
        if let (Some(cert_path), Some(key_path)) = (&tls.client_cert, &tls.client_key) {
            let mut combined = std::fs::read(cert_path).map_err(|e| {
                ForgeError::InvalidRequest(format!("read client_cert {}: {e}", cert_path.display()))
            })?;
            combined.push(b'\n');
            let key = std::fs::read(key_path).map_err(|e| {
                ForgeError::InvalidRequest(format!("read client_key {}: {e}", key_path.display()))
            })?;
            combined.extend_from_slice(&key);
            let identity = reqwest::Identity::from_pem(&combined).map_err(|e| {
                ForgeError::InvalidRequest(format!("parse client mTLS identity: {e}"))
            })?;
            builder = builder.identity(identity);
        }
    }

    builder
        .build()
        .map_err(|e| ForgeError::Network(format!("build HTTP client: {e}")))
}

/// Detect when a corporate reverse proxy (e.g. Cloudflare Access, OAuth2 Proxy,
/// BeyondCorp) intercepted an API request with an SSO redirect or HTML login
/// page instead of passing it to the forge.
fn is_sso_interception(resp: &HttpResponse, forge_host: &str, has_access_config: bool) -> bool {
    if resp.status.is_redirection() {
        if let Some(loc) = resp.headers.get(LOCATION).and_then(|v| v.to_str().ok()) {
            let lower = loc.to_ascii_lowercase();
            if lower.contains("/cdn-cgi/access/login")
                || lower.contains("cloudflareaccess.com")
                || lower.contains("/oauth2/start")
            {
                return true;
            }
            if let Ok(parsed) = url::Url::parse(loc) {
                if let Some(target_host) = parsed.host_str() {
                    if !target_host.eq_ignore_ascii_case(forge_host) {
                        return true;
                    }
                }
            }
        }
    }

    if has_access_config
        && matches!(
            resp.status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        )
    {
        if let Some(ct) = resp.headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
            if ct.to_ascii_lowercase().contains("text/html") {
                return true;
            }
        }
    }

    false
}
