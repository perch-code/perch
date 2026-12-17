//! A forge web authority, optional mount path and its independent SSH endpoint.
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use perch_core::{GitProtocol, RepoKey};

const SEGMENT: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub fn encode_url_path(path: &str) -> String {
    path.split('/')
        .map(|part| utf8_percent_encode(part, SEGMENT).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

pub fn decode_url_path(path: &str) -> Option<String> {
    path.split('/')
        .map(|part| {
            let decoded = percent_encoding::percent_decode_str(part)
                .decode_utf8()
                .ok()?;
            (!decoded.contains('/')).then(|| decoded.into_owned())
        })
        .collect::<Option<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRemoteUrls {
    host: String,
    hostname: String,
    web_port: Option<u16>,
    web_path: String,
    ssh_user: String,
    ssh_port: Option<u16>,
}

impl GitRemoteUrls {
    pub fn new(
        host: &str,
        web_path: Option<&str>,
        ssh_user: Option<&str>,
        ssh_port: Option<u16>,
    ) -> Option<Self> {
        perch_core::config::validate_forge_paths(web_path, ssh_user, ssh_port).ok()?;
        let host = RepoKey::normalize_host(host).ok()?;
        let authority = url::Url::parse(&format!("ssh://{host}")).ok()?;
        Some(Self {
            hostname: authority.host_str()?.to_owned(),
            web_port: authority.port(),
            host,
            web_path: web_path
                .unwrap_or_default()
                .trim_end_matches('/')
                .to_owned(),
            ssh_user: ssh_user.unwrap_or("git").to_owned(),
            ssh_port,
        })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn web_base(&self) -> String {
        format!("https://{}{}", self.host, self.web_path)
    }

    pub fn web_path<'a>(&self, url: &'a url::Url) -> Option<&'a str> {
        let default = match url.scheme() {
            "https" => 443,
            "http" => 80,
            _ => return None,
        };
        if !self.hostname.eq_ignore_ascii_case(url.host_str()?)
            || url.port_or_known_default()? != self.web_port.unwrap_or(default)
        {
            return None;
        }
        url.path().strip_prefix(&self.web_path)?.strip_prefix('/')
    }

    pub fn parse_remote_url(&self, raw: &str, https_prefix: &str) -> Option<RepoKey> {
        let raw = raw.trim();
        if raw.contains("://") {
            let url = url::Url::parse(raw).ok()?;
            if url.query().is_some() || url.fragment().is_some() {
                return None;
            }
            let path = if url.scheme() == "ssh" {
                if !self.hostname.eq_ignore_ascii_case(url.host_str()?)
                    || url.port().unwrap_or(22) != self.ssh_port.unwrap_or(22)
                {
                    return None;
                }
                url.path().strip_prefix('/')?
            } else {
                self.web_path(&url)?.strip_prefix(https_prefix)?
            };
            return RepoKey::new(&self.host, &decode_url_path(path)?).ok();
        }
        // In scp syntax the separator follows the closing bracket of an IPv6 host.
        let address = match raw.split_once('@') {
            Some((user, host_path)) if !user.contains([':', '/']) => host_path,
            _ => raw,
        };
        let (host, path) = if address.starts_with('[') {
            let (host, path) = address.split_once("]:")?;
            (format!("{host}]"), path)
        } else {
            let (host, path) = address.split_once(':')?;
            (host.to_owned(), path)
        };
        if RepoKey::normalize_host(&host).ok()?.as_str() != self.hostname {
            return None;
        }
        if let Some((port, repo)) = path
            .split_once(':')
            .filter(|(p, _)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        {
            // Older Perch clones put the web authority's port in their SCP URL.
            return (self.web_port == Some(port.parse().ok()?))
                .then(|| RepoKey::new(&self.host, repo).ok())
                .flatten();
        }
        if self.ssh_port.is_some_and(|p| p != 22) {
            return None;
        }
        RepoKey::new(&self.host, path).ok()
    }

    pub fn clone_url(
        &self,
        repo: &RepoKey,
        protocol: GitProtocol,
        https_prefix: &str,
        plain_http: bool,
    ) -> String {
        match protocol {
            GitProtocol::Ssh => match self.ssh_port {
                Some(port) => format!(
                    "ssh://{}@{}:{port}/{}.git",
                    self.ssh_user,
                    self.hostname,
                    encode_url_path(repo.path())
                ),
                None => format!("{}@{}:{}.git", self.ssh_user, self.hostname, repo.path()),
            },
            GitProtocol::Https => format!(
                "{}/{}{}.git",
                if plain_http && perch_core::config::permits_http_web_links(&self.host) {
                    format!("http://{}{}", self.host, self.web_path)
                } else {
                    self.web_base()
                },
                https_prefix,
                encode_url_path(repo.path())
            ),
        }
    }
}
