use std::net::IpAddr;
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

/// Accept ordinary public unicast destinations. Exclude transition and
/// special-purpose ranges that can route to local services.
pub(crate) fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || a == 0
                || a >= 224
                || (a == 100 && (64..128).contains(&b))
                || (a == 198 && matches!(b, 18 | 19))
                || (a == 192 && ((b == 0 && c == 0) || (b == 88 && c == 99))))
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            (a & 0xe000) == 0x2000
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
                && a != 0x2002
                && !(a == 0x3fff && b < 0x1000)
        }
    }
}

struct PublicDns;

impl reqwest::dns::Resolve for PublicDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            if addresses.is_empty() || addresses.iter().any(|a| !public_address(a.ip())) {
                return Err(std::io::Error::other("media destination is not public").into());
            }
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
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
        .pool_max_idle_per_host(8)
        .pool_idle_timeout(Some(std::time::Duration::from_secs(60)))
        .user_agent(concat!("perch/", env!("CARGO_PKG_VERSION")));
    if !use_identity {
        // The resolver supplies the exact socket addresses used to connect.
        // A system proxy would independently resolve the untrusted hostname.
        builder = builder
            .no_proxy()
            .dns_resolver(std::sync::Arc::new(PublicDns));
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn public_dns_refuses_a_name_resolving_to_loopback() {
        use reqwest::dns::Resolve;
        assert!(PublicDns
            .resolve("localhost".parse().unwrap())
            .await
            .is_err());
    }

    #[test]
    fn untrusted_media_uses_public_unicast_only() {
        for address in [
            "127.0.0.1",
            "10.20.30.40",
            "169.254.169.254",
            "100.64.0.1",
            "192.168.0.1",
            "172.31.255.255",
            "224.0.0.1",
            "::",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "64:ff9b::a00:1",
            "2002:a00:1::",
            "2001:db8::1",
        ] {
            assert!(!public_address(address.parse().unwrap()), "{address}");
        }
        for address in ["8.8.8.8", "2606:4700:4700::1111"] {
            assert!(public_address(address.parse().unwrap()));
        }
    }
}
