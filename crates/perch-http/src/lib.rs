//! HTTP transport shared by source forges and completion providers.

pub mod auth;
pub mod error;
mod http;
mod tls;

pub use auth::{
    recent_auth_secrets, AccessHeaderProvider, ResolvedCredentials, SecretString, TokenProvider,
};
pub use error::HttpError;
pub use http::{
    is_rate_limited, rate_headers, AuthScheme, CredentialVersion, HttpClient, HttpResponse,
    MAX_MEDIA_BYTES,
};
