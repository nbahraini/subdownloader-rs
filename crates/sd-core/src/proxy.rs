//! Proxy configuration types: modes, kinds, URL parse/format, validation.
//!
//! This module is pure data (no network) so it can live in `sd-core` and
//! be persisted in [`crate::AppConfig`]. The actual HTTP client factory
//! that honours these settings is `sd-net::build_client`; **all** network
//! traffic in the app must go through it.
//!
//! Fail-closed rule: when the mode is [`ProxyMode::Manual`] and the
//! settings are invalid, building a client is an error — the app never
//! silently falls back to a direct connection.

use serde::{Deserialize, Serialize};
use std::net::Ipv6Addr;

/// Default bypass list: never proxy loopback traffic (local LibreTranslate
/// instances, LAN test servers, ...).
pub const DEFAULT_NO_PROXY: &str = "localhost,127.0.0.1";
/// Default TCP connect timeout for manual proxies, in seconds.
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 15;

fn default_no_proxy() -> String {
    DEFAULT_NO_PROXY.to_string()
}
fn default_connect_timeout_secs() -> u64 {
    DEFAULT_CONNECT_TIMEOUT_SECS
}
fn default_port() -> u16 {
    ProxyKind::Http.default_port()
}

/// Where proxy settings come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    /// Direct connections; environment/system proxy settings are ignored.
    #[default]
    None,
    /// Operating-system / environment proxy (`HTTP_PROXY`, `HTTPS_PROXY`,
    /// `ALL_PROXY`, `NO_PROXY`, plus the Windows/macOS system settings
    /// when reqwest's `system-proxy` feature is enabled — it is).
    System,
    /// The manual settings in [`ProxyConfig`].
    Manual,
}

impl ProxyMode {
    pub fn name(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::System => "system",
            Self::Manual => "manual",
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" | "direct" | "off" => Some(Self::None),
            "system" | "env" | "environment" => Some(Self::System),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            Self::None => "No proxy (direct)",
            Self::System => "System / environment proxy",
            Self::Manual => "Manual proxy",
        }
    }
}

/// Manual proxy protocol. `Socks4a`/`Socks5h` are the remote-DNS variants
/// (the proxy resolves target hostnames; no local DNS leak).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxyKind {
    #[default]
    Http,
    /// HTTP proxy reached over TLS (the connection *to the proxy* is
    /// encrypted; reqwest/rustls handles this natively).
    Https,
    /// SOCKS4, target hostnames resolved locally. The username is sent
    /// as the SOCKS4 userid; SOCKS4 has no password.
    Socks4,
    /// SOCKS4a, target hostnames sent to the proxy for resolution.
    Socks4a,
    /// SOCKS5, target hostnames resolved locally.
    Socks5,
    /// SOCKS5 with remote DNS (hostnames resolved by the proxy).
    Socks5h,
}

impl ProxyKind {
    pub const ALL: [ProxyKind; 6] = [
        Self::Http,
        Self::Https,
        Self::Socks4,
        Self::Socks4a,
        Self::Socks5,
        Self::Socks5h,
    ];

    pub fn scheme(&self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Socks4 => "socks4",
            Self::Socks4a => "socks4a",
            Self::Socks5 => "socks5",
            Self::Socks5h => "socks5h",
        }
    }

    pub fn from_scheme(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "http" => Some(Self::Http),
            "https" => Some(Self::Https),
            "socks4" => Some(Self::Socks4),
            "socks4a" => Some(Self::Socks4a),
            "socks5" => Some(Self::Socks5),
            "socks5h" => Some(Self::Socks5h),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Http => "HTTP",
            Self::Https => "HTTPS (TLS to proxy)",
            Self::Socks4 => "SOCKS4",
            Self::Socks4a => "SOCKS4a (remote DNS)",
            Self::Socks5 => "SOCKS5",
            Self::Socks5h => "SOCKS5h (remote DNS)",
        }
    }

    /// Conventional port when a proxy URL omits one.
    pub fn default_port(&self) -> u16 {
        match self {
            Self::Http => 8080,
            Self::Https => 443,
            Self::Socks4 | Self::Socks4a | Self::Socks5 | Self::Socks5h => 1080,
        }
    }

    pub fn is_socks(&self) -> bool {
        matches!(
            self,
            Self::Socks4 | Self::Socks4a | Self::Socks5 | Self::Socks5h
        )
    }

    /// True when target hostnames are resolved by the proxy.
    pub fn remote_dns(&self) -> bool {
        matches!(self, Self::Socks4a | Self::Socks5h)
    }

    /// The same protocol with remote DNS on/off. HTTP/HTTPS proxies
    /// always receive the target hostname (CONNECT / absolute URI), so
    /// they are returned unchanged.
    pub fn with_remote_dns(&self, remote: bool) -> Self {
        match (self, remote) {
            (Self::Socks4, true) => Self::Socks4a,
            (Self::Socks4a, false) => Self::Socks4,
            (Self::Socks5, true) => Self::Socks5h,
            (Self::Socks5h, false) => Self::Socks5,
            (kind, _) => *kind,
        }
    }

    /// SOCKS4/4a carry only a userid — there is no password field in
    /// the protocol.
    pub fn supports_password(&self) -> bool {
        !matches!(self, Self::Socks4 | Self::Socks4a)
    }
}

/// Persisted proxy settings (config schema 5+).
///
/// The password is stored in the config file like the API keys (the file
/// is written owner-only on Unix); it is masked in every display string
/// this type produces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    pub mode: ProxyMode,
    pub kind: ProxyKind,
    /// Proxy host: hostname, IPv4, or IPv6 (without brackets).
    pub host: String,
    pub port: u16,
    /// Empty = no authentication. For SOCKS4/4a this is the userid.
    pub username: String,
    /// Empty = no password. Not used by SOCKS4/4a.
    pub password: String,
    /// Comma-separated bypass list (`NO_PROXY` syntax): hosts matching
    /// an entry are contacted directly even in manual mode.
    #[serde(default = "default_no_proxy")]
    pub no_proxy: String,
    /// TCP connect timeout in seconds (manual mode; also applied as the
    /// client connect timeout in the other modes).
    #[serde(default = "default_connect_timeout_secs")]
    pub connect_timeout_secs: u64,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            mode: ProxyMode::None,
            kind: ProxyKind::Http,
            host: String::new(),
            port: default_port(),
            username: String::new(),
            password: String::new(),
            no_proxy: default_no_proxy(),
            connect_timeout_secs: DEFAULT_CONNECT_TIMEOUT_SECS,
        }
    }
}

impl ProxyConfig {
    /// A manual config for `kind://host:port` with no auth and defaults
    /// for the rest.
    pub fn manual(kind: ProxyKind, host: impl Into<String>, port: u16) -> Self {
        Self {
            mode: ProxyMode::Manual,
            kind,
            host: host.into(),
            port,
            ..Default::default()
        }
    }

    /// Parse a proxy URL:
    /// `http://[user[:password]@]host[:port]`, and likewise for
    /// `https`, `socks4`, `socks4a`, `socks5`, `socks5h`.
    /// A missing port takes the kind's conventional default. Paths,
    /// queries and fragments are rejected (a proxy URL has none).
    pub fn parse_url(url: &str) -> Result<Self, String> {
        let url = url.trim();
        let (scheme, rest) = url.split_once("://").ok_or_else(|| {
            format!("proxy URL '{url}' has no scheme (expected e.g. socks5://host:1080)")
        })?;
        let kind = ProxyKind::from_scheme(scheme).ok_or_else(|| {
            format!(
                "unsupported proxy scheme '{scheme}' (supported: http, https, socks4, socks4a, socks5, socks5h)"
            )
        })?;
        if rest.contains(['?', '#']) {
            return Err("proxy URL must not contain a query or fragment".to_string());
        }
        let authority = match rest.split_once('/') {
            Some((authority, path)) => {
                if !path.is_empty() {
                    return Err(format!("proxy URL must not contain a path ('/{path}')"));
                }
                authority
            }
            None => rest,
        };
        if authority.is_empty() {
            return Err("proxy URL has no host".to_string());
        }
        // Userinfo ends at the LAST '@' so an unencoded '@' in a
        // password still parses the way browsers treat it.
        let (userinfo, host_port) = match authority.rsplit_once('@') {
            Some((userinfo, host_port)) => (Some(userinfo), host_port),
            None => (None, authority),
        };
        let (username, password) = match userinfo {
            Some(userinfo) => {
                let (user, pass) = match userinfo.split_once(':') {
                    Some((user, pass)) => (user, pass),
                    None => (userinfo, ""),
                };
                (percent_decode(user)?, percent_decode(pass)?)
            }
            None => (String::new(), String::new()),
        };
        let (host, port) = parse_host_port(host_port, kind)?;
        let cfg = Self {
            mode: ProxyMode::Manual,
            kind,
            host,
            port,
            username,
            password,
            ..Default::default()
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Check the settings are usable. Only manual mode has anything to
    /// validate; `None`/`System` always pass.
    pub fn validate(&self) -> Result<(), String> {
        if self.mode != ProxyMode::Manual {
            return Ok(());
        }
        let host = self.host.trim();
        if host.is_empty() {
            return Err("proxy host is empty".to_string());
        }
        if host.contains("://") {
            return Err(format!(
                "proxy host '{host}' looks like a URL — put only the host name here and choose the type separately"
            ));
        }
        if host
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '@' | '#' | '?'))
        {
            return Err(format!(
                "proxy host '{host}' contains invalid characters (no spaces, '/', '@', '#' or '?')"
            ));
        }
        if !host.is_ascii() {
            return Err(format!(
                "proxy host '{host}' is not ASCII — use the punycode (xn--…) form"
            ));
        }
        let bare = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);
        if bare.contains(':') {
            // Only an IPv6 literal may contain colons.
            if bare.parse::<Ipv6Addr>().is_err() {
                return Err(format!(
                    "proxy host '{host}' contains ':' — the port belongs in the port field (IPv6 literals are allowed)"
                ));
            }
        } else if bare.starts_with('.') || bare.ends_with('.') || bare.contains("..") {
            return Err(format!("proxy host '{host}' is not a valid host name"));
        }
        if self.port == 0 {
            return Err("proxy port must be between 1 and 65535".to_string());
        }
        for (what, value) in [("username", &self.username), ("password", &self.password)] {
            if value.chars().any(|c| c.is_control()) {
                return Err(format!("proxy {what} contains control characters"));
            }
        }
        if !self.kind.supports_password() && !self.password.is_empty() {
            return Err(format!(
                "{} has no password (only a userid/username) — clear the password field",
                self.kind.label()
            ));
        }
        if self.connect_timeout_secs == 0 || self.connect_timeout_secs > 600 {
            return Err("proxy connect timeout must be between 1 and 600 seconds".to_string());
        }
        for entry in self.no_proxy.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            if entry.contains("://") || entry.chars().any(|c| c.is_whitespace()) {
                return Err(format!(
                    "bypass (no-proxy) entry '{entry}' is invalid — use plain host names or domains, comma-separated"
                ));
            }
        }
        Ok(())
    }

    /// Host as it appears in a URL authority (IPv6 bracketed).
    fn url_host(&self) -> String {
        let host = self.host.trim();
        let bare = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);
        if bare.contains(':') {
            format!("[{bare}]")
        } else {
            bare.to_string()
        }
    }

    /// `scheme://[user[:password]@]host:port` for the manual settings.
    /// With `mask_password`, the password is replaced by `***` — use
    /// that form anywhere a human might see or log it.
    pub fn url(&self, mask_password: bool) -> String {
        let mut out = format!("{}://", self.kind.scheme());
        if !self.username.is_empty() {
            out.push_str(&percent_encode(&self.username));
            if !self.password.is_empty() {
                out.push(':');
                if mask_password {
                    out.push_str("***");
                } else {
                    out.push_str(&percent_encode(&self.password));
                }
            }
            out.push('@');
        }
        out.push_str(&format!("{}:{}", self.url_host(), self.port));
        out
    }

    /// Human-readable summary for logs/UI. Never contains the password.
    pub fn display_masked(&self) -> String {
        match self.mode {
            ProxyMode::None => "No proxy (direct)".to_string(),
            ProxyMode::System => "System / environment proxy".to_string(),
            ProxyMode::Manual => self.url(true),
        }
    }
}

fn parse_host_port(host_port: &str, kind: ProxyKind) -> Result<(String, u16), String> {
    if let Some(rest) = host_port.strip_prefix('[') {
        // [IPv6] or [IPv6]:port
        let (host, after) = rest
            .split_once(']')
            .ok_or_else(|| "proxy URL has an unterminated '[' IPv6 host".to_string())?;
        if host.parse::<Ipv6Addr>().is_err() {
            return Err(format!("proxy host '[{host}]' is not a valid IPv6 address"));
        }
        let port = match after {
            "" => kind.default_port(),
            _ => {
                let digits = after
                    .strip_prefix(':')
                    .ok_or_else(|| format!("unexpected '{after}' after IPv6 proxy host"))?;
                parse_port(digits)?
            }
        };
        return Ok((host.to_string(), port));
    }
    match host_port.rsplit_once(':') {
        Some((host, digits))
            if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) =>
        {
            if host.contains(':') {
                return Err(
                    "IPv6 proxy hosts in a URL need brackets, e.g. socks5://[::1]:1080".to_string(),
                );
            }
            Ok((host.to_string(), parse_port(digits)?))
        }
        Some((_, "")) => Err("proxy URL ends with ':' but no port".to_string()),
        Some(_) => Err(format!(
            "proxy URL '{host_port}' has an invalid port (expected host:port)"
        )),
        None => Ok((host_port.to_string(), kind.default_port())),
    }
}

fn parse_port(digits: &str) -> Result<u16, String> {
    let port: u32 = digits
        .parse()
        .map_err(|_| format!("proxy port '{digits}' is not a number"))?;
    if port == 0 || port > 65535 {
        return Err(format!("proxy port {port} is out of range (1-65535)"));
    }
    Ok(port as u16)
}

/// Percent-encode everything except RFC 3986 unreserved characters.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn percent_decode(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s
                .get(i + 1..i + 3)
                .ok_or_else(|| "invalid percent-encoding in proxy URL credentials".to_string())?;
            let byte = u8::from_str_radix(hex, 16)
                .map_err(|_| "invalid percent-encoding in proxy URL credentials".to_string())?;
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "proxy URL credentials are not valid UTF-8".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_all_schemes_with_auth_and_ports() {
        let c = ProxyConfig::parse_url("http://user:pass@proxy.example.com:3128").unwrap();
        assert_eq!(c.mode, ProxyMode::Manual);
        assert_eq!(c.kind, ProxyKind::Http);
        assert_eq!(c.host, "proxy.example.com");
        assert_eq!(c.port, 3128);
        assert_eq!(c.username, "user");
        assert_eq!(c.password, "pass");
        assert_eq!(c.no_proxy, DEFAULT_NO_PROXY);
        assert_eq!(c.connect_timeout_secs, DEFAULT_CONNECT_TIMEOUT_SECS);

        let c = ProxyConfig::parse_url("https://proxy.example.com").unwrap();
        assert_eq!((c.kind, c.port), (ProxyKind::Https, 443));
        let c = ProxyConfig::parse_url("socks5://127.0.0.1:1080").unwrap();
        assert_eq!((c.kind, c.port), (ProxyKind::Socks5, 1080));
        let c = ProxyConfig::parse_url("socks5h://u:p@10.0.0.1").unwrap();
        assert_eq!(
            (c.kind, c.port, c.username.as_str()),
            (ProxyKind::Socks5h, 1080, "u")
        );
        assert!(c.kind.remote_dns());
        let c = ProxyConfig::parse_url("socks4://alice@10.0.0.1:1080").unwrap();
        assert_eq!(
            (c.kind, c.username.as_str(), c.password.as_str()),
            (ProxyKind::Socks4, "alice", "")
        );
        let c = ProxyConfig::parse_url("socks4a://10.0.0.1:9050/").unwrap();
        assert_eq!((c.kind, c.port), (ProxyKind::Socks4a, 9050));
        // Default HTTP proxy port, trailing slash tolerated.
        let c = ProxyConfig::parse_url("http://proxy.local/").unwrap();
        assert_eq!(c.port, 8080);
        // IPv6 host.
        let c = ProxyConfig::parse_url("socks5://[::1]:1080").unwrap();
        assert_eq!(c.host, "::1");
        assert_eq!(c.url(false), "socks5://[::1]:1080");
    }

    #[test]
    fn parse_percent_encoded_credentials_round_trip() {
        let c = ProxyConfig::parse_url("http://user%40corp:p%3Ass%2Fword@proxy:8080").unwrap();
        assert_eq!(c.username, "user@corp");
        assert_eq!(c.password, "p:ss/word");
        // Re-encoding yields an equivalent URL that parses back identically.
        let again = ProxyConfig::parse_url(&c.url(false)).unwrap();
        assert_eq!(again.username, c.username);
        assert_eq!(again.password, c.password);
        assert_eq!(again.host, c.host);
    }

    #[test]
    fn masked_display_never_shows_password() {
        let c = ProxyConfig::parse_url("socks5://alice:s3cret@proxy.example.com:1080").unwrap();
        assert_eq!(c.url(true), "socks5://alice:***@proxy.example.com:1080");
        assert_eq!(
            c.display_masked(),
            "socks5://alice:***@proxy.example.com:1080"
        );
        assert!(!c.display_masked().contains("s3cret"));
        assert_eq!(ProxyConfig::default().display_masked(), "No proxy (direct)");
        let sys = ProxyConfig {
            mode: ProxyMode::System,
            ..Default::default()
        };
        assert_eq!(sys.display_masked(), "System / environment proxy");
    }

    #[test]
    fn parse_rejects_bad_urls_with_clear_errors() {
        for (url, needle) in [
            ("proxy.example.com:8080", "no scheme"),
            ("ftp://proxy:21", "unsupported proxy scheme"),
            ("http://", "no host"),
            ("http://proxy:0", "out of range"),
            ("http://proxy:99999", "out of range"),
            ("http://proxy:abc", "invalid port"),
            ("http://proxy:", "no port"),
            ("http://proxy:8080/path", "must not contain a path"),
            ("http://proxy:8080?x=1", "query or fragment"),
            ("socks5://::1:1080", "brackets"),
            ("socks4://alice:secret@proxy:1080", "no password"),
            ("http://user%zz@proxy:8080", "percent-encoding"),
        ] {
            let err = ProxyConfig::parse_url(url).unwrap_err();
            assert!(
                err.contains(needle),
                "{url}: error '{err}' should mention '{needle}'"
            );
        }
    }

    #[test]
    fn validate_manual_fields() {
        // Non-manual modes never fail validation.
        assert!(ProxyConfig::default().validate().is_ok());
        let sys = ProxyConfig {
            mode: ProxyMode::System,
            host: "not a host!!".into(),
            port: 0,
            ..Default::default()
        };
        assert!(sys.validate().is_ok());

        let mut c = ProxyConfig::manual(ProxyKind::Socks5, "", 1080);
        assert!(c.validate().unwrap_err().contains("host is empty"));
        c.host = "socks5://proxy".into();
        assert!(c.validate().unwrap_err().contains("looks like a URL"));
        c.host = "proxy:1080".into();
        assert!(c.validate().unwrap_err().contains("port field"));
        c.host = "proxy example".into();
        assert!(c.validate().unwrap_err().contains("invalid characters"));
        c.host = "proxy.example.com".into();
        c.port = 0;
        assert!(c.validate().unwrap_err().contains("port"));
        c.port = 1080;
        c.connect_timeout_secs = 0;
        assert!(c.validate().unwrap_err().contains("connect timeout"));
        c.connect_timeout_secs = 15;
        c.no_proxy = "localhost, http://bad".into();
        assert!(c.validate().unwrap_err().contains("bypass"));
        c.no_proxy = "localhost,127.0.0.1,.example.com".into();
        assert!(c.validate().is_ok());
        // IPv6 literal host is fine, with or without brackets.
        c.host = "::1".into();
        assert!(c.validate().is_ok());
        assert_eq!(c.url(false), "socks5://[::1]:1080");
        c.host = "[::1]".into();
        assert!(c.validate().is_ok());
        // SOCKS4 password is a clear error, username (userid) is fine.
        let mut c4 = ProxyConfig::manual(ProxyKind::Socks4a, "proxy", 1080);
        c4.username = "alice".into();
        assert!(c4.validate().is_ok());
        c4.password = "secret".into();
        assert!(c4.validate().unwrap_err().contains("no password"));
    }

    #[test]
    fn kind_remote_dns_toggle_and_defaults() {
        assert_eq!(ProxyKind::Socks5.with_remote_dns(true), ProxyKind::Socks5h);
        assert_eq!(ProxyKind::Socks5h.with_remote_dns(false), ProxyKind::Socks5);
        assert_eq!(ProxyKind::Socks4.with_remote_dns(true), ProxyKind::Socks4a);
        assert_eq!(ProxyKind::Socks4a.with_remote_dns(false), ProxyKind::Socks4);
        assert_eq!(ProxyKind::Http.with_remote_dns(true), ProxyKind::Http);
        assert_eq!(ProxyKind::Https.with_remote_dns(false), ProxyKind::Https);
        for kind in ProxyKind::ALL {
            assert_eq!(ProxyKind::from_scheme(kind.scheme()), Some(kind));
        }
        assert_eq!(ProxyMode::from_name("SYSTEM"), Some(ProxyMode::System));
        assert_eq!(ProxyMode::from_name("bogus"), None);
    }

    #[test]
    fn serde_defaults_fill_missing_fields() {
        // A hand-edited / partial proxy object in the config file.
        let c: ProxyConfig = serde_json::from_str(
            r#"{"mode":"manual","kind":"socks5h","host":"127.0.0.1","port":9050}"#,
        )
        .unwrap();
        assert_eq!(c.mode, ProxyMode::Manual);
        assert_eq!(c.kind, ProxyKind::Socks5h);
        assert_eq!(c.username, "");
        assert_eq!(c.no_proxy, DEFAULT_NO_PROXY);
        assert_eq!(c.connect_timeout_secs, DEFAULT_CONNECT_TIMEOUT_SECS);
        // Round-trip.
        let text = serde_json::to_string(&c).unwrap();
        let back: ProxyConfig = serde_json::from_str(&text).unwrap();
        assert_eq!(back, c);
    }
}
