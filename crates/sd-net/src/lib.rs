//! Shared HTTP client factory — the one place clients are built.
//!
//! Every network request in SubDownloader-RS (providers, scraper,
//! translation, update check) must use a client from [`build_client`]
//! so the user's proxy settings apply everywhere, with no exceptions.
//! Do not construct `reqwest::blocking::Client` anywhere else.
//!
//! Modes (see `sd_core::proxy`):
//! * `None` — direct; environment/system proxy settings are explicitly
//!   disabled (`ClientBuilder::no_proxy`).
//! * `System` — reqwest's default system behaviour: `HTTP_PROXY` /
//!   `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY` environment variables,
//!   plus the Windows registry / macOS system proxy (the
//!   `system-proxy` reqwest feature is enabled).
//! * `Manual` — HTTP, HTTPS (TLS to the proxy, native in reqwest via
//!   rustls), SOCKS4, SOCKS4a, SOCKS5 and SOCKS5h (native in reqwest
//!   0.12 via hyper-util, `socks` feature), with optional username /
//!   password, a bypass (no-proxy) list and a connect timeout.
//!   The one gap in reqwest is the SOCKS4 userid (always sent empty);
//!   when a userid is configured, [`forwarder`] bridges it locally.
//!
//! Fail-closed: invalid manual settings or a client build failure is an
//! `Err`, never a silent direct connection.

mod detect;
mod forwarder;

pub use detect::{detect_proxy, ProxyDetection};

pub use sd_core::proxy::{ProxyConfig, ProxyKind, ProxyMode};

use sd_core::proxy::ProxyMode as Mode;
use std::time::{Duration, Instant};

/// Default endpoint for [`test_proxy`]: returns `{"ip":"…"}` — the exit
/// IP as seen through the proxy.
pub const DEFAULT_TEST_ENDPOINT: &str = "https://api.ipify.org?format=json";

/// Test endpoints tried in order by [`test_proxy_with_fallback`]: a
/// proxy that tunnels fine but blocks one endpoint must not read as
/// "unreachable".
pub const TEST_ENDPOINTS: [&str; 3] = [
    DEFAULT_TEST_ENDPOINT,
    "https://api64.ipify.org?format=json",
    "https://ifconfig.me/ip",
];

/// Build a blocking HTTP client honouring `proxy`.
///
/// `timeout` is the overall request timeout; the connect timeout comes
/// from `proxy.connect_timeout_secs`.
pub fn build_client(
    proxy: &ProxyConfig,
    user_agent: &str,
    timeout: Duration,
) -> Result<reqwest::blocking::Client, String> {
    build_client_with_headers(proxy, user_agent, timeout, None)
}

/// Like [`build_client`], with default headers sent on every request.
pub fn build_client_with_headers(
    proxy: &ProxyConfig,
    user_agent: &str,
    timeout: Duration,
    default_headers: Option<reqwest::header::HeaderMap>,
) -> Result<reqwest::blocking::Client, String> {
    proxy
        .validate()
        .map_err(|e| format!("invalid proxy settings: {e}"))?;
    // `localhost` may resolve to ::1 first (notably on Windows) while
    // local proxy apps usually listen IPv4-only; the connection then
    // fails even though the proxy is up. Pin localhost to 127.0.0.1 —
    // an IPv6-only proxy can still be entered explicitly as ::1.
    let normalized;
    let proxy = if proxy.mode == Mode::Manual && proxy.host.eq_ignore_ascii_case("localhost") {
        normalized = ProxyConfig {
            host: "127.0.0.1".into(),
            ..proxy.clone()
        };
        &normalized
    } else {
        proxy
    };
    let connect_timeout = Duration::from_secs(proxy.connect_timeout_secs.max(1));
    let mut builder = reqwest::blocking::Client::builder()
        .timeout(timeout)
        .connect_timeout(connect_timeout)
        .user_agent(user_agent);
    if let Some(headers) = default_headers {
        builder = builder.default_headers(headers);
    }
    builder = match proxy.mode {
        Mode::None => builder.no_proxy(),
        // Leave reqwest's automatic system proxy in place.
        Mode::System => builder,
        Mode::Manual => {
            let url = if matches!(proxy.kind, ProxyKind::Socks4 | ProxyKind::Socks4a)
                && !proxy.username.is_empty()
            {
                // reqwest cannot send a SOCKS4 userid; bridge locally.
                forwarder::socks4_forwarder_url(proxy)?
            } else {
                proxy.url(false)
            };
            let reqwest_proxy = reqwest::Proxy::all(&url)
                .map_err(|e| format!("invalid proxy settings: {} ({e})", proxy.display_masked()))?
                .no_proxy(reqwest::NoProxy::from_string(&proxy.no_proxy));
            builder.proxy(reqwest_proxy)
        }
    };
    builder
        .build()
        .map_err(|e| format!("could not build HTTP client: {}", error_chain(&e)))
}

/// Why a proxy request failed, in user terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyErrorKind {
    /// Proxy demanded credentials and rejected/absent ones (HTTP 407,
    /// SOCKS5 user/pass rejection, SOCKS4 userid rejection).
    AuthFailed,
    /// Connecting (or the request) timed out.
    Timeout,
    /// Proxy host unreachable: connection refused, DNS failure, SOCKS
    /// rejection, network unreachable, ...
    Unreachable,
    /// Anything else (TLS failure, malformed reply, endpoint error).
    Other,
}

impl ProxyErrorKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::AuthFailed => "proxy authentication failed",
            Self::Timeout => "proxy connection timed out",
            Self::Unreachable => "proxy unreachable",
            Self::Other => "proxy request failed",
        }
    }
}

/// Classify a reqwest error (walking its source chain, where the useful
/// proxy detail lives) into a [`ProxyErrorKind`].
pub fn classify_error(error: &reqwest::Error) -> ProxyErrorKind {
    if error.is_timeout() {
        return ProxyErrorKind::Timeout;
    }
    classify_error_message(&error_chain(error))
}

/// Classify an error message. Split out for testability and for errors
/// that arrive as strings.
pub fn classify_error_message(message: &str) -> ProxyErrorKind {
    let m = message.to_ascii_lowercase();
    if m.contains("407")
        || m.contains("proxy authentication")
        || m.contains("proxy authorization")
        || m.contains("authorization required")
        || m.contains("credentials not accepted")
        || m.contains("authentication failed")
        || m.contains("auth failed")
        || m.contains("userid")
        || m.contains("user/pass authentication")
    {
        return ProxyErrorKind::AuthFailed;
    }
    if m.contains("timed out") || m.contains("timeout") || m.contains("deadline") {
        return ProxyErrorKind::Timeout;
    }
    if m.contains("connection refused")
        || m.contains("failed to lookup")
        || m.contains("dns")
        || m.contains("unreachable")
        || m.contains("error connecting")
        || m.contains("connect error")
        || m.contains("socks")
        || m.contains("tunnel error")
        || m.contains("connection reset")
        || m.contains("connection closed")
        || m.contains("broken pipe")
        || m.contains("unexpected end of file")
        || m.contains("io error during socks handshake")
        || m.contains("general server failure")
        || m.contains("host unreachable")
        || m.contains("network unreachable")
        || m.contains("connection not allowed")
    {
        return ProxyErrorKind::Unreachable;
    }
    ProxyErrorKind::Other
}

/// `Display` of an error plus every source, joined — reqwest's top-level
/// message alone ("error sending request for url …") hides the cause.
pub fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut out = error.to_string();
    let mut source = error.source();
    while let Some(err) = source {
        let text = err.to_string();
        if !text.is_empty() && !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = err.source();
    }
    out
}

/// Plain-language hint for a failed proxied request, from the raw
/// error text and the configured proxy kind. This is what turns
/// `tunnel error: unexpected end of file` into an actionable message.
pub fn diagnostic_hint(proxy: &ProxyConfig, message: &str) -> Option<String> {
    let m = message.to_ascii_lowercase();
    let kind = proxy.kind;
    let manual = proxy.mode == Mode::Manual;
    let closed = m.contains("unexpected end of file")
        || m.contains("connection closed")
        || m.contains("connection reset")
        || m.contains("broken pipe")
        || m.contains("io error during socks handshake");
    // SOCKS5 reply codes (the proxy answered; its upstream failed).
    if m.contains("general server failure") {
        return Some(
            "the SOCKS5 proxy answered but its upstream connection failed — is the proxy app actually connected to its server (not just running)? Verify outside the app: curl.exe --proxy socks5h://127.0.0.1:PORT https://api.ipify.org"
                .into(),
        );
    }
    if m.contains("host unreachable") || m.contains("network unreachable") {
        return Some(
            "the proxy could not reach the target host — its upstream or DNS is failing; try SOCKS5h (remote DNS) and check the proxy app is connected to its server"
                .into(),
        );
    }
    if m.contains("connection not allowed") {
        return Some(
            "the proxy refused the connection by its rules — check the proxy app's allowed hosts/ports and whether it needs a username/password"
                .into(),
        );
    }
    if m.contains("407")
        || m.contains("proxy authentication")
        || m.contains("authorization required")
    {
        return Some(
            "the proxy requires a username/password (HTTP 407) — check them in Settings > Network"
                .into(),
        );
    }
    if m.contains("credentials not accepted")
        || m.contains("user/pass authentication")
        || m.contains("does not support user/pass")
    {
        return Some("the proxy rejected the username/password — check them, or clear them if the proxy needs none".into());
    }
    if closed && manual && matches!(kind, ProxyKind::Http | ProxyKind::Https) {
        if proxy.host.eq_ignore_ascii_case("localhost") {
            return Some(format!(
                "the proxy closed the CONNECT tunnel — try host 127.0.0.1 instead of localhost first (localhost may resolve to ::1 while the proxy app, e.g. OnionHop, listens IPv4-only on 127.0.0.1; this app now pins localhost to 127.0.0.1 automatically). If it still closes, port {} may be SOCKS5 instead of {}; use Detect type in Settings > Network",
                proxy.port,
                kind.label()
            ));
        }
        return Some(format!(
            "the proxy closed the CONNECT tunnel — port {} may be SOCKS5 instead of {}; use Detect type in Settings > Network, or set the type to SOCKS5 and test again",
            proxy.port,
            kind.label()
        ));
    }
    if closed && manual && kind.is_socks() {
        return Some(
            "the proxy closed the connection during the SOCKS handshake — the port may be HTTP instead of SOCKS, may require a username/password, or the proxy app is not ready; use Detect type in Settings > Network to check what the port speaks"
                .into(),
        );
    }
    if m.contains("socks") && m.contains("connection refused") {
        return Some(
            "the SOCKS proxy answered but the target connection was refused upstream — the proxy app's upstream/server may be down"
                .into(),
        );
    }
    if m.contains("connection refused") {
        let mut hint = format!(
            "nothing is listening on {}:{} — is the proxy app running, and is {} its port?",
            proxy.host, proxy.port, proxy.port
        );
        if proxy.host.eq_ignore_ascii_case("localhost") {
            hint.push_str(
                " Also try host 127.0.0.1 instead of localhost (localhost may resolve to ::1 while the proxy listens IPv4-only).",
            );
        }
        return Some(hint);
    }
    if m.contains("timed out") || m.contains("timeout") || m.contains("deadline") {
        let wrong_type = if manual && kind.is_socks() {
            " A SOCKS setting pointed at an HTTP port also hangs like this; use Detect type in Settings > Network to check what the port speaks."
        } else if manual {
            " An HTTP setting pointed at a SOCKS port can also hang or close; use Detect type in Settings > Network to check what the port speaks."
        } else {
            ""
        };
        return Some(format!(
            "the proxy did not answer in time — wrong host/port, a firewall, or the proxy app is hung/not connected upstream.{wrong_type}"
        ));
    }
    if m.contains("failed to lookup") || m.contains("dns") {
        return Some(format!(
            "the proxy host {} could not be resolved — check the spelling, or use 127.0.0.1 for a local proxy app",
            proxy.host
        ));
    }
    if manual
        && matches!(kind, ProxyKind::Https)
        && (m.contains("tls") || m.contains("certificate") || m.contains("handshake"))
    {
        return Some(
            "TLS to the proxy failed — an HTTPS proxy expects TLS on its port; a plain HTTP/SOCKS port set to HTTPS fails like this. Use Detect type to check"
                .into(),
        );
    }
    None
}

/// Friendly error for a failed proxied request: kind label, masked
/// proxy, plain-language hint first, raw detail last.
pub fn friendly_error(proxy: &ProxyConfig, error: &reqwest::Error) -> String {
    let kind = classify_error(error);
    let detail = error_chain(error);
    let hint = diagnostic_hint(proxy, &detail)
        .map(|h| format!("{h}. "))
        .unwrap_or_default();
    if proxy.mode == Mode::Manual {
        format!(
            "{} ({}): {hint}Detail: {detail}",
            kind.label(),
            proxy.display_masked()
        )
    } else {
        format!("{}: {hint}Detail: {detail}", kind.label())
    }
}

/// Test the proxy settings against `endpoint_url` (use
/// [`DEFAULT_TEST_ENDPOINT`] normally): fetch it through a client built
/// from `proxy` and report `(latency, exit_ip)`. The exit IP is parsed
/// from a JSON `{"ip": "…"}` body or a plain-text IP body when present.
///
/// Works for every mode (None tests the direct connection, System the
/// environment/system proxy). Errors are classified: authentication
/// failures, timeouts and unreachable proxies read differently.
pub fn test_proxy(
    proxy: &ProxyConfig,
    endpoint_url: &str,
) -> Result<(Duration, Option<String>), String> {
    let overall = Duration::from_secs(proxy.connect_timeout_secs.max(1) + 15);
    let client = build_client(proxy, &sd_core::user_agent(), overall)?;
    let started = Instant::now();
    let response = client
        .get(endpoint_url)
        .send()
        .map_err(|e| friendly_error(proxy, &e))?;
    let status = response.status();
    if status.as_u16() == 407 {
        return Err(format!(
            "{} ({}): proxy answered HTTP 407 Proxy Authentication Required — check the username/password",
            ProxyErrorKind::AuthFailed.label(),
            proxy.display_masked()
        ));
    }
    let body = response.text().map_err(|e| friendly_error(proxy, &e))?;
    let latency = started.elapsed();
    if !status.is_success() {
        return Err(format!(
            "proxy test endpoint returned HTTP {status}: {}",
            body.trim().chars().take(200).collect::<String>()
        ));
    }
    Ok((latency, parse_exit_ip(&body)))
}

/// Result of [`test_proxy_with_fallback`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyTestReport {
    pub latency: Duration,
    pub exit_ip: Option<String>,
    /// The endpoint that answered.
    pub endpoint: String,
}

/// Test the proxy against [`TEST_ENDPOINTS`] in order. An endpoint
/// failure that proves the tunnel works (HTTP error status, TLS to the
/// endpoint) moves on to the next endpoint; a proxy-level failure
/// (refused/auth/timeout/tunnel closed) is reported immediately with
/// its diagnostic hint, without burning time on the other endpoints.
pub fn test_proxy_with_fallback(proxy: &ProxyConfig) -> Result<ProxyTestReport, String> {
    test_proxy_endpoints(proxy, &TEST_ENDPOINTS)
}

/// [`test_proxy_with_fallback`] against a caller-supplied endpoint list.
pub fn test_proxy_endpoints(
    proxy: &ProxyConfig,
    endpoints: &[&str],
) -> Result<ProxyTestReport, String> {
    let mut endpoint_errors: Vec<String> = Vec::new();
    for endpoint in endpoints {
        match test_proxy(proxy, endpoint) {
            Ok((latency, exit_ip)) => {
                return Ok(ProxyTestReport {
                    latency,
                    exit_ip,
                    endpoint: endpoint.to_string(),
                });
            }
            Err(e) => {
                let lower = e.to_ascii_lowercase();
                let tunnel_works = lower.contains("returned http")
                    || lower.contains("certificate")
                    || lower.contains("tls handshake");
                endpoint_errors.push(format!("{endpoint}: {e}"));
                if !tunnel_works {
                    return Err(e);
                }
            }
        }
    }
    Err(format!(
        "the proxy tunnel works, but every test endpoint failed — the proxy          may block them; the proxy itself is probably fine. Tried: {}",
        endpoint_errors.join(" | ")
    ))
}

fn parse_exit_ip(body: &str) -> Option<String> {
    let trimmed = body.trim();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(ip) = value.get("ip").and_then(|v| v.as_str()) {
            let ip = ip.trim();
            if !ip.is_empty() {
                return Some(ip.to_string());
            }
        }
        return None;
    }
    // Plain-text IP (e.g. https://api.ipify.org without ?format=json).
    if trimmed.parse::<std::net::IpAddr>().is_ok() {
        return Some(trimmed.to_string());
    }
    None
}

#[cfg(test)]
mod tests;
