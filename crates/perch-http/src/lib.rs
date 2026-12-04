//! HTTP transport shared by source forge providers.

pub mod auth;
pub mod error;
mod http;
pub mod releases;
mod tls;

pub use auth::{
    recent_auth_secrets, AccessHeaderProvider, ResolvedCredentials, ResolvedTokenSource,
    SecretString, TokenProvider,
};
pub use error::HttpError;
pub use http::{
    is_rate_limited, rate_headers, AuthScheme, CredentialVersion, HttpClient, HttpResponse,
    MAX_MEDIA_BYTES,
};
