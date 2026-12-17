use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::{Bytes, BytesMut};
use http::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, LOCATION, RETRY_AFTER,
};
use http::{Method, StatusCode};
use perch_core::{ForgeConfig, ForgeTlsConfig};
use serde::{de::DeserializeOwned, Serialize};
use tokio::sync::OnceCell;
use url::Url;

use crate::{tls, AccessHeaderProvider, HttpError, SecretString, TokenProvider};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_API_BYTES: usize = 64 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
const ERROR_BODY_LIMIT: usize = 4096;
pub const MAX_MEDIA_BYTES: usize = 25 * 1024 * 1024;

pub type AuthHeader = dyn Fn(&str) -> (HeaderName, String) + Send + Sync;

#[derive(Clone)]
pub enum AuthScheme {
    Bearer,
    Basic { username: String },
    Header { name: HeaderName },
    Custom(Arc<AuthHeader>),
}

impl AuthScheme {
    fn header(&self, token: &SecretString) -> Result<(HeaderName, HeaderValue), HttpError> {
        let token = token.expose();
        let (name, raw) = match self {
            Self::Bearer => (AUTHORIZATION, format!("Bearer {token}")),
            Self::Basic { username } => {
                let encoded = STANDARD.encode(format!("{username}:{token}"));
                (AUTHORIZATION, format!("Basic {encoded}"))
            }
            Self::Header { name } => (name.clone(), token.to_string()),
            Self::Custom(header) => header(token),
        };
        Ok((name, secret_header(&raw)?))
    }
}

fn secret_header(raw: &str) -> Result<HeaderValue, HttpError> {
    let mut value = HeaderValue::from_str(raw)
        .map_err(|_| HttpError::InvalidRequest("invalid authentication header value".into()))?;
    value.set_sensitive(true);
    Ok(value)
}

fn http_url(raw: &str) -> Result<Url, HttpError> {
    let url =
        Url::parse(raw).map_err(|e| HttpError::InvalidRequest(format!("invalid URL: {e}")))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(HttpError::InvalidRequest(
            "expected an HTTP(S) URL without embedded credentials".into(),
        ));
    }
    Ok(url)
}

/// Shared body, headers, and unmodified status (including 204 and 304).
#[derive(Debug)]
pub struct HttpResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl HttpResponse {
    fn check(self, provider: &str) -> Result<Self, HttpError> {
        if self.status.is_success() || self.status == StatusCode::NOT_MODIFIED {
            return Ok(self);
        }
        let body = String::from_utf8_lossy(&self.body).into_owned();
        let (remaining, reset_epoch, retry_after_secs) = rate_headers(&self.headers);
        if is_rate_limited(self.status, remaining, retry_after_secs, &body) {
            return Err(HttpError::RateLimited {
                provider: provider.into(),
                reset_epoch,
                retry_after_secs,
            });
        }
        Err(match self.status {
            StatusCode::UNAUTHORIZED => HttpError::Unauthorized {
                provider: provider.into(),
            },
            StatusCode::FORBIDDEN => HttpError::Forbidden(body),
            StatusCode::NOT_FOUND => HttpError::NotFound(body),
            StatusCode::CONFLICT => HttpError::Conflict(body),
            status => HttpError::Status {
                status: status.as_u16(),
                body,
            },
        })
    }
}

/// Remaining requests, reset epoch, and Retry-After delay for callers that
/// track a provider's rate windows separately for each resource.
pub fn rate_headers(headers: &HeaderMap) -> (Option<i64>, Option<i64>, Option<u64>) {
    let number = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse().ok();
    let remaining = number("x-ratelimit-remaining").or_else(|| number("ratelimit-remaining"));
    let reset = number("x-ratelimit-reset").or_else(|| number("ratelimit-reset"));
    let retry_after = headers.get(RETRY_AFTER).and_then(|header| {
        let value = header.to_str().ok()?.trim();
        value.parse().ok().or_else(|| {
            let date = jiff::fmt::rfc2822::parse(value)
                .ok()?
                .timestamp()
                .as_second();
            Some(
                date.saturating_sub(jiff::Timestamp::now().as_second())
                    .max(0) as u64,
            )
        })
    });
    (remaining, reset, retry_after)
}

pub fn is_rate_limited(
    status: StatusCode,
    remaining: Option<i64>,
    retry_after: Option<u64>,
    body: &str,
) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN
            && (remaining == Some(0)
                || retry_after.is_some()
                || body.to_ascii_lowercase().contains("rate limit")))
}

struct Request<'a> {
    expected_credentials: Option<CredentialVersion>,
    method: Method,
    body: Option<&'a [u8]>,
    headers: &'a HeaderMap,
    media: bool,
    prefix_only: bool,
    limit: usize,
    timeout: Duration,
}

/// A local revision of the token and access headers used by a single client.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CredentialVersion {
    token: u64,
    access: Option<u64>,
}

/// Credentials and TLS identities are scoped to explicitly trusted origins.
/// Media can use other origins through a separate client without mTLS.
pub struct HttpClient {
    provider: String,
    host: String,
    trusted: Vec<Url>,
    restrict_paths: bool,
    require_auth: bool,
    dc_permissions: bool,
    connect_timeout: Duration,
    request_timeout: Duration,
    scheme: AuthScheme,
    tokens: TokenProvider,
    access: Option<AccessHeaderProvider>,
    tls: Option<ForgeTlsConfig>,
    trusted_client: OnceCell<reqwest::Client>,
    public_client: OnceCell<reqwest::Client>,
}

impl HttpClient {
    pub fn new(
        config: &ForgeConfig,
        scheme: AuthScheme,
        trusted_urls: &[&str],
    ) -> Result<Self, HttpError> {
        let tokens = TokenProvider::new(config.id.clone(), config.connection.auth.clone())
            .with_ambient_discovery(
                config.connection.ambient_discovery,
                config.connection.login_shell_fallback,
            );
        let access = config.connection.access.clone().map(|access| {
            AccessHeaderProvider::new(config.id.clone(), &config.connection.host, access)
        });
        Self::with_providers(
            config.id.as_str(),
            &config.connection.host,
            tokens,
            access,
            config.connection.tls.clone(),
            scheme,
            trusted_urls,
        )?
        .with_timeouts(
            config
                .connection
                .connect_timeout_secs
                .map(Duration::from_secs)
                .unwrap_or(CONNECT_TIMEOUT),
            config
                .connection
                .request_timeout_secs
                .map(Duration::from_secs)
                .unwrap_or(REQUEST_TIMEOUT),
        )
    }

    /// Construct a transport for any HTTP service with independent credential sources.
    pub fn with_providers(
        provider: &str,
        host: &str,
        tokens: TokenProvider,
        access: Option<AccessHeaderProvider>,
        tls: Option<ForgeTlsConfig>,
        scheme: AuthScheme,
        trusted_urls: &[&str],
    ) -> Result<Self, HttpError> {
        if tls
            .as_ref()
            .is_some_and(|t| t.client_cert.is_some() != t.client_key.is_some())
        {
            return Err(HttpError::InvalidRequest(
                "client_cert and client_key must be configured together".into(),
            ));
        }
        let trusted = trusted_urls
            .iter()
            .map(|raw| http_url(raw))
            .collect::<Result<Vec<_>, _>>()?;
        if trusted.is_empty() {
            return Err(HttpError::InvalidRequest(
                "a trusted API origin is required".into(),
            ));
        }
        Ok(Self {
            provider: provider.into(),
            host: host.into(),
            trusted,
            restrict_paths: false,
            require_auth: false,
            dc_permissions: false,
            connect_timeout: CONNECT_TIMEOUT,
            request_timeout: REQUEST_TIMEOUT,
            scheme,
            tokens,
            access,
            tls,
            trusted_client: OnceCell::new(),
            public_client: OnceCell::new(),
        })
    }

    /// Data Center identifies an authenticated caller denied repository access
    /// with a 401 and its canonical username in X-AUSERNAME.
    pub fn with_bitbucket_dc_permissions(mut self) -> Self {
        self.dc_permissions = true;
        self
    }

    /// Resolve the same cached credentials used for API requests so an explicitly
    /// routed non-HTTP-client transport (such as Git) can authenticate as this account.
    pub async fn resolve_credentials(&self) -> Result<crate::ResolvedCredentials, HttpError> {
        let token = self.tokens.resolve().await?;
        let access_headers = match &self.access {
            Some(access) => access.headers().await?,
            None => Vec::new(),
        };
        Ok(crate::ResolvedCredentials {
            token,
            access_headers,
        })
    }

    /// The committed identity of the token and access headers for this client.
    pub fn credential_version(&self) -> Option<CredentialVersion> {
        Some(CredentialVersion {
            token: self.tokens.version()?,
            access: self.access.as_ref().map(|access| access.version()),
        })
    }

    /// Human-readable description of where the active token was resolved from.
    pub fn credential_source(&self) -> Option<String> {
        self.tokens.credential_source()
    }

    /// Refuse non-media API requests before sending HTTP when `TokenProvider`
    /// resolves to `Ok(None)`.
    pub fn require_auth(mut self) -> Self {
        self.require_auth = true;
        self
    }

    pub fn with_timeouts(
        mut self,
        connect: Duration,
        request: Duration,
    ) -> Result<Self, HttpError> {
        if connect.is_zero() || request.is_zero() {
            return Err(HttpError::InvalidRequest(
                "HTTP timeouts must be greater than zero".into(),
            ));
        }
        self.connect_timeout = connect;
        self.request_timeout = request;
        self.public_client = OnceCell::new();
        self.trusted_client = OnceCell::new();
        Ok(self)
    }

    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.tokens = self.tokens.with_timeout(timeout);
        self.access = self.access.map(|a| a.with_timeout(timeout));
        self
    }

    pub async fn send_raw(
        &self,
        method: Method,
        url: &str,
        body: Option<&[u8]>,
        headers: &HeaderMap,
    ) -> Result<HttpResponse, HttpError> {
        self.api_request(method, url, body, headers, false, None)
            .await
    }

    /// Send a mutation under the same account as its prerequisite read,
    /// preserving the caller's API version headers and status handling.
    pub async fn send_raw_for_credentials(
        &self,
        method: Method,
        url: &str,
        body: Option<&[u8]>,
        headers: &HeaderMap,
        expected: CredentialVersion,
    ) -> Result<HttpResponse, HttpError> {
        self.api_request(method, url, body, headers, false, Some(expected))
            .await
    }

    /// An explicitly replayable read, including a GraphQL query sent via POST.
    pub async fn send_raw_retryable(
        &self,
        method: Method,
        url: &str,
        body: Option<&[u8]>,
        headers: &HeaderMap,
    ) -> Result<HttpResponse, HttpError> {
        self.api_request(method, url, body, headers, true, None)
            .await
    }

    async fn api_request(
        &self,
        method: Method,
        url: &str,
        body: Option<&[u8]>,
        headers: &HeaderMap,
        retryable: bool,
        expected_credentials: Option<CredentialVersion>,
    ) -> Result<HttpResponse, HttpError> {
        self.exchange(
            url,
            Request {
                expected_credentials,
                method,
                body,
                headers,
                media: false,
                prefix_only: false,
                limit: MAX_API_BYTES,
                timeout: self.request_timeout,
            },
            retryable,
        )
        .await
    }

    pub async fn send(
        &self,
        method: Method,
        url: &str,
        body: Option<&[u8]>,
        headers: &[(&str, &str)],
    ) -> Result<HttpResponse, HttpError> {
        let mut map = HeaderMap::new();
        for (key, value) in headers {
            let name = HeaderName::from_bytes(key.as_bytes())
                .map_err(|e| HttpError::InvalidRequest(e.to_string()))?;
            let value = HeaderValue::from_str(value)
                .map_err(|e| HttpError::InvalidRequest(e.to_string()))?;
            map.insert(name, value);
        }
        let retryable = matches!(method, Method::GET | Method::HEAD);
        self.api_request(method, url, body, &map, retryable, None)
            .await?
            .check(&self.provider)
    }

    /// A mutation derived from a prior viewer-specific read. Pin both the
    /// application token and access headers, including across a 401 refresh.
    pub async fn send_for_credentials(
        &self,
        method: Method,
        url: &str,
        body: Option<&[u8]>,
        expected: CredentialVersion,
    ) -> Result<HttpResponse, HttpError> {
        let mut headers = HeaderMap::new();
        if body.is_some() {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        self.send_with_headers_for_credentials(method, url, body, &headers, expected)
            .await
    }

    /// Send a version-pinned mutation with an explicit content type, such as a multipart file edit.
    pub async fn send_with_headers_for_credentials(
        &self,
        method: Method,
        url: &str,
        body: Option<&[u8]>,
        headers: &HeaderMap,
        expected: CredentialVersion,
    ) -> Result<HttpResponse, HttpError> {
        self.send_raw_for_credentials(method, url, body, headers, expected)
            .await?
            .check(&self.provider)
    }

    pub async fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T, HttpError> {
        self.get_json_limited(url, MAX_API_BYTES).await
    }

    /// Authenticated API read with a tighter maximum response size.
    pub async fn get_json_limited<T: DeserializeOwned>(
        &self,
        url: &str,
        limit: usize,
    ) -> Result<T, HttpError> {
        let response = self
            .exchange(
                url,
                Request {
                    method: Method::GET,
                    body: None,
                    headers: &HeaderMap::new(),
                    expected_credentials: None,
                    media: false,
                    prefix_only: false,
                    limit: limit.min(MAX_API_BYTES),
                    timeout: self.request_timeout,
                },
                true,
            )
            .await?
            .check(&self.provider)?;
        decode(response)
    }

    /// Read a bounded prefix from an authenticated raw-file API. Stop consuming
    /// the response at the limit even if the server ignores the Range header.
    pub async fn get_file_prefix(
        &self,
        url: &str,
        limit: usize,
    ) -> Result<(Bytes, bool), HttpError> {
        let limit = limit.min(MAX_API_BYTES);
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::RANGE,
            HeaderValue::from_str(&format!("bytes=0-{limit}"))
                .map_err(|e| HttpError::InvalidRequest(e.to_string()))?,
        );
        let response = self
            .exchange(
                url,
                Request {
                    method: Method::GET,
                    body: None,
                    headers: &headers,
                    expected_credentials: None,
                    media: false,
                    prefix_only: true,
                    limit: limit + 1,
                    timeout: self.request_timeout,
                },
                true,
            )
            .await?;
        if response.status == StatusCode::RANGE_NOT_SATISFIABLE
            && response
                .headers
                .get(http::header::CONTENT_RANGE)
                .is_some_and(|v| v == "bytes */0")
        {
            return Ok((Bytes::new(), false));
        }
        let response = response.check(&self.provider)?;
        let from_range = if response.status == StatusCode::PARTIAL_CONTENT {
            let range = response
                .headers
                .get(http::header::CONTENT_RANGE)
                .and_then(|h| h.to_str().ok())
                .and_then(|r| r.strip_prefix("bytes 0-"))
                .and_then(|r| r.split_once('/'))
                .ok_or_else(|| HttpError::Decode("unexpected file range".into()))?;
            let end = range
                .0
                .parse::<u64>()
                .map_err(|e| HttpError::Decode(e.to_string()))?;
            range
                .1
                .parse::<u64>()
                .map_or(true, |size| end.saturating_add(1) < size)
        } else {
            false
        };
        let len = response.body.len();
        Ok((
            response.body.slice(..len.min(limit)),
            from_range || len > limit,
        ))
    }

    pub async fn post_json<B: Serialize, T: DeserializeOwned>(
        &self,
        url: &str,
        payload: &B,
    ) -> Result<T, HttpError> {
        self.json(Method::POST, url, payload).await
    }
    pub async fn put_json<B: Serialize, T: DeserializeOwned>(
        &self,
        url: &str,
        payload: &B,
    ) -> Result<T, HttpError> {
        self.json(Method::PUT, url, payload).await
    }
    pub async fn patch_json<B: Serialize, T: DeserializeOwned>(
        &self,
        url: &str,
        payload: &B,
    ) -> Result<T, HttpError> {
        self.json(Method::PATCH, url, payload).await
    }
    async fn json<B: Serialize, T: DeserializeOwned>(
        &self,
        method: Method,
        url: &str,
        payload: &B,
    ) -> Result<T, HttpError> {
        let body =
            serde_json::to_vec(payload).map_err(|e| HttpError::InvalidRequest(e.to_string()))?;
        decode(
            self.send(
                method,
                url,
                Some(&body),
                &[("content-type", "application/json")],
            )
            .await?,
        )
    }
    pub async fn delete(&self, url: &str) -> Result<HttpResponse, HttpError> {
        self.send(Method::DELETE, url, None, &[]).await
    }

    /// Restrict credentials and TLS identity to the configured URL mounts on
    /// their trusted origins. Each redirect is checked against the same mounts.
    pub fn restrict_to_base_paths(mut self) -> Self {
        self.restrict_paths = true;
        self
    }

    fn trusts(&self, url: &Url) -> bool {
        self.trusted.iter().any(|base| {
            if base.origin() != url.origin() {
                return false;
            }
            let mount = base.path().trim_end_matches('/');
            if !self.restrict_paths || mount.is_empty() {
                return true;
            }
            let path = url.path();
            if !(path == mount
                || path
                    .strip_prefix(mount)
                    .is_some_and(|rest| rest.starts_with('/')))
            {
                return false;
            }
            // Reverse proxies differ on how often paths are decoded. Keep
            // encoded slashes in GitLab project ids, but reject dot segments
            // or backslashes exposed at any decoding level.
            let mut path = std::borrow::Cow::Borrowed(path.as_bytes());
            for _ in 0..8 {
                if path.contains(&b'\\')
                    || path.iter().any(u8::is_ascii_control)
                    || path
                        .split(|b| *b == b'/')
                        .any(|segment| segment == b".." || segment == b".")
                {
                    return false;
                }
                match std::borrow::Cow::from(percent_encoding::percent_decode(&path)) {
                    std::borrow::Cow::Borrowed(_) => return true,
                    std::borrow::Cow::Owned(decoded) => path = std::borrow::Cow::Owned(decoded),
                }
            }
            false
        })
    }

    /// Whether the first media request may carry this connection's credentials.
    pub fn authenticates_media(&self, url: &str) -> bool {
        http_url(url).is_ok_and(|url| self.trusts(&url))
    }

    /// Fetch media without any trusted origins, API credentials or TLS identity.
    pub async fn fetch_public_media(url: &str) -> Result<Vec<u8>, HttpError> {
        static CLIENT: std::sync::OnceLock<HttpClient> = std::sync::OnceLock::new();
        let client = CLIENT.get_or_init(|| HttpClient {
            provider: "public-media".into(),
            host: String::new(),
            trusted: Vec::new(),
            restrict_paths: false,
            require_auth: false,
            dc_permissions: false,
            connect_timeout: CONNECT_TIMEOUT,
            request_timeout: REQUEST_TIMEOUT,
            scheme: AuthScheme::Bearer,
            tokens: TokenProvider::new(
                perch_core::ForgeId::new("public-media").expect("valid provider id"),
                Default::default(),
            ),
            access: None,
            tls: None,
            trusted_client: OnceCell::new(),
            public_client: OnceCell::new(),
        });
        client.fetch_media(url, MAX_MEDIA_BYTES).await
    }

    pub async fn fetch_media(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>, HttpError> {
        self.download(
            url,
            max_bytes.min(MAX_MEDIA_BYTES),
            "*/*",
            self.request_timeout,
        )
        .await
    }
    pub async fn download(
        &self,
        url: &str,
        max_bytes: usize,
        accept: &str,
        timeout: Duration,
    ) -> Result<Vec<u8>, HttpError> {
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_str(accept).map_err(|e| HttpError::InvalidRequest(e.to_string()))?,
        );
        let resp = self
            .exchange(
                url,
                Request {
                    expected_credentials: None,
                    method: Method::GET,
                    headers: &headers,
                    body: None,
                    media: true,
                    prefix_only: false,
                    limit: max_bytes,
                    timeout,
                },
                true,
            )
            .await?
            .check(&self.provider)?;
        if resp.status == StatusCode::NOT_MODIFIED {
            return Err(HttpError::Status {
                status: 304,
                body: "media request has no cached response".into(),
            });
        }
        Ok(resp.body.into())
    }

    fn expired(&self) -> HttpError {
        self.access
            .as_ref()
            .map(AccessHeaderProvider::expired_error)
            .unwrap_or_else(|| HttpError::AccessExpired {
                provider: self.provider.clone(),
                host: self.host.clone(),
                remediation: format!("Refresh your access session for https://{}", self.host),
            })
    }

    async fn exchange(
        &self,
        raw: &str,
        req: Request<'_>,
        retryable: bool,
    ) -> Result<HttpResponse, HttpError> {
        tokio::time::timeout(req.timeout, self.exchange_within(raw, req, retryable))
            .await
            .map_err(|_| HttpError::Network("HTTP request timed out".into()))?
    }

    async fn exchange_within(
        &self,
        raw: &str,
        req: Request<'_>,
        retryable: bool,
    ) -> Result<HttpResponse, HttpError> {
        let mut url = http_url(raw)?;
        let mut trusted = self.trusts(&url);
        if !trusted && !req.media {
            return Err(HttpError::InvalidRequest(
                "API origin is outside the configured endpoints".into(),
            ));
        }
        let mut hops = 0;
        let mut retries = 0;
        let mut refreshed_access = false;
        let mut refreshed_token = false;
        let validator_credentials = self.credential_version();
        loop {
            if !trusted {
                // Literal addresses bypass reqwest's DNS resolver.
                let ip = match url.host() {
                    Some(url::Host::Ipv4(ip)) => Some(ip.into()),
                    Some(url::Host::Ipv6(ip)) => Some(ip.into()),
                    _ => None,
                };
                if ip.is_some_and(|ip| !tls::public_address(ip)) {
                    return Err(HttpError::InvalidRequest(
                        "media destination is not public".into(),
                    ));
                }
            }
            let client = if trusted {
                self.trusted_client
                    .get_or_try_init(|| tls::build(self.tls.as_ref(), true, self.connect_timeout))
                    .await?
            } else if self.tls.is_none() && self.connect_timeout == CONNECT_TIMEOUT {
                static SHARED_PUBLIC_CLIENT: OnceCell<reqwest::Client> = OnceCell::const_new();
                SHARED_PUBLIC_CLIENT
                    .get_or_try_init(|| tls::build(None, false, CONNECT_TIMEOUT))
                    .await?
            } else {
                self.public_client
                    .get_or_try_init(|| tls::build(self.tls.as_ref(), false, self.connect_timeout))
                    .await?
            };
            let mut headers = req.headers.clone();
            if !req.media {
                headers
                    .entry(ACCEPT)
                    .or_insert(HeaderValue::from_static("application/json"));
            }
            let expects_json = !req.media
                && headers
                    .get(ACCEPT)
                    .and_then(|h| h.to_str().ok())
                    .is_some_and(|accept| accept.contains("json"));
            let mut sent_token = None;
            let mut sent_access = None;
            if trusted {
                let (generation, token) = self.tokens.resolve_versioned().await?;
                if let Some(token) = token {
                    let (name, value) = self.scheme.header(&token)?;
                    headers.insert(name, value);
                    sent_token = Some((generation, token));
                } else if self.require_auth && !req.media {
                    return Err(HttpError::Unconfigured {
                        provider: self.provider.clone(),
                    });
                }
                if let Some(access) = &self.access {
                    let (generation, values) = access.headers_versioned().await?;
                    for (name, value) in &values {
                        let name = HeaderName::from_bytes(name.as_bytes())
                            .map_err(|e| HttpError::InvalidRequest(e.to_string()))?;
                        headers.insert(name, secret_header(value.expose())?);
                    }
                    sent_access = Some((generation, values));
                }
            }
            if let Some(expected) = req.expected_credentials {
                if !trusted || self.credential_version() != Some(expected) {
                    return Err(HttpError::Conflict(
                        "credentials changed since the viewer-specific read".into(),
                    ));
                }
            }
            // Conditional reads validate a representation from the original
            // account. A GET replay or an expiring access command can switch
            // identities before this request is sent.
            if matches!(req.method, Method::GET | Method::HEAD)
                && (validator_credentials.is_none()
                    || self.credential_version() != validator_credentials)
            {
                headers.remove(http::header::IF_NONE_MATCH);
                headers.remove(http::header::IF_MODIFIED_SINCE);
            }
            let mut builder = client
                .request(req.method.clone(), url.clone())
                .timeout(req.timeout)
                .headers(headers);
            if let Some(body) = req.body {
                builder = builder.body(body.to_owned());
            }
            let response = match builder.send().await {
                Ok(response) => response,
                Err(error)
                    if retryable
                        && retries < 3
                        && !error.is_timeout()
                        && (error.is_connect() || error.is_request()) =>
                {
                    backoff(retries).await;
                    retries += 1;
                    continue;
                }
                Err(error) => return Err(network(error)),
            };
            let status = response.status();
            let headers = response.headers();
            let is_attachment = headers
                .get(http::header::CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(';').next())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("attachment"));
            let mut intercepted = !req.media
                && (expects_json || (self.dc_permissions && !is_attachment))
                && matches!(
                    status,
                    StatusCode::OK | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
                )
                && headers
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|s| {
                        s.split(';')
                            .next()
                            .unwrap_or_default()
                            .trim()
                            .eq_ignore_ascii_case("text/html")
                    });
            if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                if let Some(location) = headers.get(LOCATION) {
                    let raw = location
                        .to_str()
                        .map_err(|e| HttpError::InvalidRequest(e.to_string()))?;
                    let next = url
                        .join(raw)
                        .map_err(|e| HttpError::InvalidRequest(e.to_string()))?;
                    let next = http_url(next.as_str())?;
                    let next_trusted = self.trusts(&next);
                    if next.scheme() == "http" && url.scheme() == "https" {
                        return Err(HttpError::InvalidRequest("insecure HTTP redirect".into()));
                    }
                    if (trusted && login_path(&next)) || (!req.media && !next_trusted) {
                        intercepted = true;
                    } else if matches!(req.method, Method::GET | Method::HEAD)
                        || matches!(status.as_u16(), 307 | 308)
                    {
                        if hops == MAX_REDIRECTS {
                            return Err(HttpError::Network("too many HTTP redirects".into()));
                        }
                        hops += 1;
                        trusted &= next_trusted && (!req.media || url.origin() == next.origin());
                        url = next;
                        continue;
                    }
                }
            }
            if intercepted {
                if req.media {
                    return Err(self.expired());
                }
                if let (Some(access), Some((generation, _))) = (&self.access, &sent_access) {
                    access.invalidate(*generation).await;
                    if !refreshed_access {
                        refreshed_access = true;
                        continue;
                    }
                }
                return Err(self.expired());
            }
            let status = if self.dc_permissions
                && trusted
                && status == StatusCode::UNAUTHORIZED
                && headers
                    .get("X-AUSERNAME")
                    .and_then(|h| h.to_str().ok())
                    .map(str::trim)
                    .is_some_and(|user| !user.is_empty() && !user.eq_ignore_ascii_case("anonymous"))
            {
                StatusCode::FORBIDDEN
            } else {
                status
            };
            if status == StatusCode::UNAUTHORIZED && !req.media {
                let mut changed = false;
                let used_token = sent_token.is_some();
                if let Some((generation, old_token)) = sent_token {
                    if !refreshed_token {
                        refreshed_token = true;
                        changed = self
                            .tokens
                            .refresh_rejected(generation)
                            .await?
                            .is_some_and(|new| new != old_token);
                    } else {
                        self.tokens.invalidate(generation).await;
                    }
                }
                if let (Some(access), Some((generation, old_headers))) = (&self.access, sent_access)
                {
                    // A rejected token already hides the verified viewer. Access-only
                    // connections must independently revoke theirs on a 401.
                    if !used_token {
                        access.invalidate(generation).await;
                    }
                    if !refreshed_access {
                        refreshed_access = true;
                        let (_, refreshed) =
                            access.headers_after_rejection(Some(generation)).await?;
                        changed |= !crate::auth::same_access_headers(&refreshed, &old_headers);
                    }
                }
                if changed {
                    continue;
                }
            } else if !req.media && (status.is_success() || status == StatusCode::NOT_MODIFIED) {
                if let Some((generation, _)) = sent_token {
                    self.tokens.accept(generation).await;
                }
            }
            if retryable
                && retries < 3
                && status.is_server_error()
                && !headers.contains_key(RETRY_AFTER)
            {
                drop(response);
                backoff(retries).await;
                retries += 1;
                continue;
            }
            let headers = headers.clone();
            let body = read_body(response, &req).await?;
            return Ok(HttpResponse {
                status,
                headers,
                body,
            });
        }
    }
}

async fn backoff(retries: u32) {
    let floor_ms = 25 << retries;
    tokio::time::sleep(Duration::from_millis(fastrand::u64(
        floor_ms..=2 * floor_ms,
    )))
    .await;
}

fn login_path(url: &Url) -> bool {
    let path = url.path().to_ascii_lowercase();
    [
        "/users/sign_in",
        "/login",
        "/saml",
        "/oauth",
        "/cdn-cgi/access/login",
        "/oauth2/start",
    ]
    .iter()
    .any(|prefix| {
        path == *prefix
            || path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn network(error: reqwest::Error) -> HttpError {
    HttpError::Network(error.without_url().to_string())
}

async fn read_body(mut response: reqwest::Response, req: &Request<'_>) -> Result<Bytes, HttpError> {
    let failure = !response.status().is_success();
    let truncate = req.prefix_only || failure;
    let limit = if failure { ERROR_BODY_LIMIT } else { req.limit };
    let too_large = || HttpError::InvalidRequest(format!("response exceeds {limit} bytes"));
    if !truncate && response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(too_large());
    }
    let initial_cap = response
        .content_length()
        .map_or(0, |n| (n as usize).min(limit).min(4 * 1024 * 1024));
    let mut bytes = BytesMut::with_capacity(initial_cap);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| HttpError::IncompleteResponse(e.without_url().to_string()))?
    {
        let remaining = limit - bytes.len();
        if chunk.len() > remaining {
            if !truncate {
                return Err(too_large());
            }
            bytes.extend_from_slice(&chunk[..remaining]);
            break;
        }
        bytes.extend_from_slice(&chunk);
        if truncate && bytes.len() == limit {
            break;
        }
    }
    Ok(bytes.freeze())
}

fn decode<T: DeserializeOwned>(response: HttpResponse) -> Result<T, HttpError> {
    let body: &[u8] = if response.status == StatusCode::NO_CONTENT {
        b"null"
    } else {
        &response.body
    };
    serde_json::from_slice(body).map_err(|e| HttpError::Decode(e.to_string()))
}
