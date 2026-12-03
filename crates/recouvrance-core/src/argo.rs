//! What the app keeps of Argo CD in its settings: the servers set (`Server`), and how the
//! Argo CD page was left (`Filter`, `GroupBy`).

// MARK: Server

/// An Argo CD API server, as set in Settings: `https://argocd.example.com`, a path when Argo
/// CD is served under one (`--rootpath`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    /// `https://host[:port][/path]`, without a trailing slash.
    pub base: String,
    host: String,
    port: u16,
}

impl Server {
    /// The address typed, `https://` added when it has no scheme. Plain http only to this
    /// machine (a port-forward): a token is never sent in clear over the network.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("No Argo CD server set".into());
        }
        let full = if text.contains("://") { text.to_string() } else { format!("https://{text}") };
        let uri = http::Uri::try_from(full.as_str()).map_err(|_| format!("Not an address: {text}"))?;
        let https = match uri.scheme_str() {
            Some("https") => true,
            Some("http") => false,
            _ => return Err(format!("Not an http(s) address: {text}")),
        };
        let authority = uri.authority().ok_or_else(|| format!("No host in {text}"))?;
        if authority.as_str().contains('@') || uri.query().is_some() {
            return Err(format!("Give the server's address alone, without a user or a query: {text}"));
        }
        let (host, port) = host_port(authority.as_str(), https).ok_or_else(|| format!("No host in {text}"))?;
        if !https && !loopback(&host) {
            return Err("Use https: a token is only sent over plain http to this machine (a port-forward)".into());
        }
        let default = if https { 443 } else { 80 };
        let scheme = if https { "https" } else { "http" };
        let port_text = if port == default { String::new() } else { format!(":{port}") };
        let path = uri.path().trim_end_matches('/');
        Ok(Self { base: format!("{scheme}://{host}{port_text}{path}"), host, port })
    }

    /// `argocd.example.com`, with its port when it isn't the default: as `argocd login` takes it.
    pub fn name(&self) -> String {
        let rest = self.base.split_once("://").map_or(self.base.as_str(), |(_, r)| r);
        rest.split('/').next().unwrap_or(rest).to_string()
    }
}

/// The host (lowercase) and port of `host[:port]`, the port of the scheme when none is said.
pub fn host_port(authority: &str, https: bool) -> Option<(String, u16)> {
    let authority: http::uri::Authority = authority.parse().ok()?;
    let host = authority.host().to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some((host, authority.port_u16().unwrap_or(if https { 443 } else { 80 })))
}

pub fn loopback(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost" || bare.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

// MARK: Page

/// What the list keeps: an environment in any of the states picked (none picked: all), of
/// the project and type picked, a favorite when only those are asked, matching the search.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Filter {
    pub needs_look: bool,
    pub out_of_sync: bool,
    /// Degraded, or a sync that failed.
    pub degraded: bool,
    pub running: bool,
    pub favorites: bool,
    pub project: Option<String>,
    /// A type's name.
    pub kind: Option<String>,
    /// Only those whose product runs on version tags.
    pub on_tag: bool,
    /// In lowercase.
    pub query: String,
}

/// How the list groups its environments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GroupBy {
    /// By project, then type.
    #[default]
    Type,
    /// By project.
    Project,
    /// Not grouped: by name.
    None,
}

impl GroupBy {
    pub fn label(self) -> &'static str {
        match self {
            Self::Type => "Group: project, type",
            Self::Project => "Group: project",
            Self::None => "Not grouped",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Server;

    #[test]
    fn a_server_reads_as_its_https_base() {
        let s = Server::parse("argocd.example.com").unwrap();
        assert_eq!(s.base, "https://argocd.example.com");
        assert_eq!(s.name(), "argocd.example.com");
        let s = Server::parse(" https://ArgoCD.example.com:443/argo-cd/ ").unwrap();
        assert_eq!(s.base, "https://argocd.example.com/argo-cd");
        assert_eq!(s.name(), "argocd.example.com");
        assert_eq!(Server::parse("https://argocd.example.com:8443").unwrap().name(), "argocd.example.com:8443");
        // A token never goes over plain http, but to this machine (a port-forward).
        assert!(Server::parse("http://argocd.example.com").is_err());
        assert_eq!(Server::parse("http://localhost:8080").unwrap().base, "http://localhost:8080");
        assert!(Server::parse("http://127.0.0.1:8080").is_ok());
        assert!(Server::parse("https://user@argocd.example.com").is_err());
        assert!(Server::parse("https://argocd.example.com/?x=1").is_err());
        assert!(Server::parse("ftp://argocd.example.com").is_err());
        assert!(Server::parse("").is_err());
        assert_eq!(Server::parse("argocd.example.com/argo").unwrap().base, "https://argocd.example.com/argo");
    }
}
