//! Normalized error taxonomy shared across all forge implementations.

use perch_core::ForgeId;
use thiserror::Error;

/// Errors returned by a `Forge` implementation.
#[derive(Debug, Error)]
pub enum ForgeError {
    #[error("forge `{forge}` has no credentials configured")]
    Unconfigured { forge: ForgeId },

    #[error("forge `{forge}` rejected the credentials")]
    Unauthorized { forge: ForgeId },

    #[error("corporate access session for `{host}` expired: {remediation}")]
    AccessExpired {
        forge: ForgeId,
        host: String,
        remediation: String,
    },

    #[error("rate limited by forge `{forge}`")]
    RateLimited {
        forge: ForgeId,
        reset_epoch: Option<i64>,
        retry_after_secs: Option<u64>,
    },

    #[error("permission denied: {0}")]
    Forbidden(String),

    #[error("resource not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("operation not supported by this forge: {0}")]
    Unsupported(&'static str),

    #[error("invalid request: {0}")]
    InvalidRequest(String),

    #[error("forge returned HTTP {status}: {body}")]
    Status { status: u16, body: String },

    #[error("network error: {0}")]
    Network(String),

    #[error("could not decode forge response: {0}")]
    Decode(String),

    #[error("forge GraphQL error: {0}")]
    Graphql(String),
}

impl ForgeError {
    /// Whether this error indicates an expired corporate reverse-proxy session
    /// that requires the user to refresh interactively outside `perchd`.
    pub fn is_access_expired(&self) -> bool {
        matches!(self, Self::AccessExpired { .. })
    }

    pub fn is_rate_limited(&self) -> bool {
        matches!(self, Self::RateLimited { .. })
    }
}

impl From<perch_http::HttpError> for ForgeError {
    fn from(error: perch_http::HttpError) -> Self {
        use perch_http::HttpError;
        let invalid_id = |error: perch_core::ForgeIdError| Self::InvalidRequest(error.to_string());
        match error {
            HttpError::Unconfigured { provider } => {
                ForgeId::new(provider).map_or_else(invalid_id, |forge| Self::Unconfigured { forge })
            }
            HttpError::Unauthorized { provider } => {
                ForgeId::new(provider).map_or_else(invalid_id, |forge| Self::Unauthorized { forge })
            }
            HttpError::AccessExpired {
                provider,
                host,
                remediation,
            } => ForgeId::new(provider).map_or_else(invalid_id, |forge| Self::AccessExpired {
                forge,
                host,
                remediation,
            }),
            HttpError::RateLimited {
                provider,
                reset_epoch,
                retry_after_secs,
            } => ForgeId::new(provider).map_or_else(invalid_id, |forge| Self::RateLimited {
                forge,
                reset_epoch,
                retry_after_secs,
            }),
            HttpError::Forbidden(message) => Self::Forbidden(message),
            HttpError::NotFound(message) => Self::NotFound(message),
            HttpError::Conflict(message) => Self::Conflict(message),
            HttpError::InvalidRequest(message) => Self::InvalidRequest(message),
            HttpError::Status { status, body } => Self::Status { status, body },
            HttpError::Network(message) | HttpError::IncompleteResponse(message) => {
                Self::Network(message)
            }
            HttpError::Decode(message) => Self::Decode(message),
        }
    }
}
