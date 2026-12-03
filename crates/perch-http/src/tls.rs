use std::path::{Path, PathBuf};

use perch_core::ForgeTlsConfig;
use reqwest::{Certificate, Client, Identity};
use zeroize::Zeroizing;

use crate::HttpError;

fn expanded(path: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => perch_core::config::home_dir().join(rest),
        Err(_) => path.to_owned(),
    }
}

async fn read(path: &Path, label: &str) -> Result<Vec<u8>, HttpError> {
    tokio::fs::read(expanded(path))
        .await
        .map_err(|e| HttpError::InvalidRequest(format!("read {label} {}: {e}", path.display())))
}

pub(crate) async fn build(
    tls: Option<&ForgeTlsConfig>,
    use_identity: bool,
    connect_timeout: std::time::Duration,
) -> Result<Client, HttpError> {
    let mut builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(connect_timeout)
        .user_agent(concat!("perch/", env!("CARGO_PKG_VERSION")));
    if let Some(tls) = tls {
        if let Some(path) = &tls.ca_cert {
            let pem = read(path, "ca_cert").await?;
            let bundle = Certificate::from_pem_bundle(&pem).map_err(|e| {
                HttpError::InvalidRequest(format!("parse ca_cert {}: {e}", path.display()))
            })?;
            if bundle.is_empty() {
                return Err(HttpError::InvalidRequest(format!(
                    "no certificates in ca_cert {}",
                    path.display()
                )));
            }
            for cert in bundle {
                builder = builder.add_root_certificate(cert);
            }
        }
        if use_identity {
            if let (Some(cert), Some(key)) = (&tls.client_cert, &tls.client_key) {
                let mut pem = Zeroizing::new(read(cert, "client_cert").await?);
                pem.push(b'\n');
                let key = Zeroizing::new(read(key, "client_key").await?);
                pem.extend_from_slice(&key);
                let identity = Identity::from_pem(&pem).map_err(|e| {
                    HttpError::InvalidRequest(format!("parse client TLS identity: {e}"))
                })?;
                builder = builder.identity(identity);
            }
        }
    }
    // The rustls native root loader also consults OS trust stores on disk.
    tokio::task::spawn_blocking(move || builder.build())
        .await
        .map_err(|e| HttpError::Network(format!("initialize HTTP client: {e}")))?
        .map_err(|e| HttpError::Network(format!("build HTTP client: {e}")))
}
