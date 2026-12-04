use thiserror::Error;

#[derive(Debug, Error)]
pub enum HttpError {
    #[error("provider `{provider}` has no credentials configured")]
    Unconfigured { provider: String },
    #[error("provider `{provider}` rejected the credentials")]
    Unauthorized { provider: String },
    #[error("access denied: {0}")]
    Forbidden(String),
    #[error("corporate access session for `{host}` expired: {remediation}")]
    AccessExpired {
        provider: String,
        host: String,
        remediation: String,
    },
    #[error("rate limited by provider `{provider}`")]
    RateLimited {
        provider: String,
        reset_epoch: Option<i64>,
        retry_after_secs: Option<u64>,
    },
    #[error("resource not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("network error: {0}")]
    Network(String),
    #[error("could not read complete response: {0}")]
    IncompleteResponse(String),
    #[error("could not decode response: {0}")]
    Decode(String),
}

impl HttpError {
    pub fn is_access_expired(&self) -> bool {
        matches!(self, Self::AccessExpired { .. })
    }
}
