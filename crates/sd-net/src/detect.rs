//! Proxy type auto-detection: probe a host:port and work out what is
//! actually listening there (SOCKS5 / HTTP / SOCKS4 / nothing /
//! something else), so a wrong "Type" setting — the classic case is an
//! HTTP setting pointed at a SOCKS5 port, which dies with
//! `tunnel error: unexpected end of file` — can be diagnosed and fixed
//! in one click instead of by guessing.
//!
//! Probes are credential-free: a SOCKS5 greeting offering no-auth and
//! user/pass, an HTTP `CONNECT 127.0.0.1:9` (any HTTP status line
//! proves an HTTP proxy, even a 403/502 refusal), and a SOCKS4 request
//! to 127.0.0.1:9 (a status byte proves SOCKS4). No target site is
//! contacted and no credentials are sent.

use sd_core::proxy::ProxyKind;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Outcome of [`detect_proxy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyDetection {
    /// Detected protocol, when one was identified.
    pub kind: Option<ProxyKind>,
    /// The proxy demanded authentication during the probe.
    pub auth_required: bool,
    /// A better host spelling to use, when the entered one is the
    /// problem (e.g. `localhost` answered on 127.0.0.1 — on Windows
    /// `localhost` often resolves to ::1 first while the proxy app
    /// listens IPv4-only).
    pub suggested_host: Option<String>,
    /// One-line, user-facing summary.
    pub summary: String,
    /// What each probe saw, for the log/detail line.
    pub detail: String,
}

impl ProxyDetection {
    fn new(summary: String, detail: String) -> Self {
        Self {
            kind: None,
            auth_required: false,
            suggested_host: None,
            summary,
            detail,
        }
    }
}

/// Probe `host:port` and report what proxy protocol answers there.
/// `timeout` bounds each individual connect/read.
pub fn detect_proxy(host: &str, port: u16, timeout: Duration) -> ProxyDetection {
    let host = host.trim();
    if host.eq_ignore_ascii_case("localhost") {
        // Probe both loopback families explicitly: which one answers
        // is itself the diagnosis on Windows.
        let v4 = probe_host("127.0.0.1", port, timeout);
        if v4.kind.is_some() {
            let mut out = v4;
            out.suggested_host = Some("127.0.0.1".into());
            out.summary = format!(
                "{} Use host 127.0.0.1 instead of localhost (localhost may \
                 resolve to ::1 first while the proxy listens on IPv4 only).",
                out.summary
            );
            return out;
        }
        let v6 = probe_host("::1", port, timeout);
        if v6.kind.is_some() {
            let mut out = v6;
            out.suggested_host = Some("::1".into());
            out.summary = format!(
                "{} It answers on ::1 (IPv6) only; use host ::1.",
                out.summary
            );
            return out;
        }
        // Neither identified: report the IPv4 result (the common case),
        // mentioning both families were tried.
        let mut out = v4;
        out.detail = format!(
            "localhost probed as 127.0.0.1 and ::1; 127.0.0.1: {}; ::1: {}",
            out.detail, v6.detail
        );
        if out.summary.contains("Nothing is listening") {
            out.summary = format!(
                "Nothing is listening on localhost:{port} (tried 127.0.0.1 and ::1) — \
                 is the proxy app running, and is {port} its port?"
            );
        }
        return out;
    }
    probe_host(host, port, timeout)
}

fn probe_host(host: &str, port: u16, timeout: Duration) -> ProxyDetection {
    let addrs: Vec<SocketAddr> = match (host, port).to_socket_addrs() {
        Ok(iter) => iter.collect(),
        Err(e) => {
            return ProxyDetection::new(
                format!("Could not resolve proxy host {host}: {e}"),
                format!("DNS resolution of {host} failed: {e}"),
            );
        }
    };
    if addrs.is_empty() {
        return ProxyDetection::new(
            format!("Could not resolve proxy host {host}"),
            format!("DNS resolution of {host} returned no addresses"),
        );
    }
    // First address that accepts a TCP connection is the one to probe;
    // remember refusal/timeout for the nothing-listening summary.
    let mut last_refused = false;
    let mut last_timeout = false;
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, timeout) {
            Ok(stream) => {
                drop(stream);
                return probe_addr(host, *addr, timeout);
            }
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                last_refused = true;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                last_timeout = true;
            }
            Err(_) => {}
        }
    }
    if last_timeout && !last_refused {
        ProxyDetection::new(
            format!(
                "Connecting to {host}:{port} timed out — the host/port is \
                 unreachable (firewall, wrong address, or the proxy app is hung)."
            ),
            format!("TCP connect to {host}:{port} timed out"),
        )
    } else {
        ProxyDetection::new(
            format!(
                "Nothing is listening on {host}:{port} (connection refused) — \
                 is the proxy app running, and is {port} its port?"
            ),
            format!("TCP connect to {host}:{port} refused"),
        )
    }
}

fn connect(addr: SocketAddr, timeout: Duration) -> Option<TcpStream> {
    let stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let _ = stream.set_nodelay(true);
    Some(stream)
}

fn probe_addr(host: &str, addr: SocketAddr, timeout: Duration) -> ProxyDetection {
    let port = addr.port();
    let mut notes: Vec<String> = Vec::new();

    // --- SOCKS5 greeting: VER=5, methods [no-auth, user/pass] -------
    if let Some(mut stream) = connect(addr, timeout) {
        if stream.write_all(&[0x05, 0x02, 0x00, 0x02]).is_ok() {
            let mut reply = [0u8; 2];
            match stream.read_exact(&mut reply) {
                Ok(()) if reply[0] == 0x05 && matches!(reply[1], 0x00 | 0x02 | 0xFF) => {
                    let auth_required = reply[1] != 0x00;
                    let mut out = ProxyDetection::new(
                        format!(
                            "Port {port} on {host} answers as SOCKS5{} — set the \
                             proxy type to SOCKS5 (or SOCKS5h for remote DNS) \
                             and test again.",
                            if auth_required {
                                " and requires a username/password"
                            } else {
                                ""
                            }
                        ),
                        format!("SOCKS5 greeting reply: 05 {:02x}", reply[1]),
                    );
                    out.kind = Some(ProxyKind::Socks5);
                    out.auth_required = auth_required;
                    return out;
                }
                Ok(()) => notes.push(format!(
                    "SOCKS5 greeting answered {:02x} {:02x} (not SOCKS5)",
                    reply[0], reply[1]
                )),
                Err(e) => notes.push(format!("SOCKS5 greeting: {e}")),
            }
        }
    }

    // --- HTTP proxy: CONNECT to a discard port -----------------------
    // Any HTTP status line proves an HTTP proxy. 407 = auth required;
    // 403/502/504 = CONNECT refused/blocked upstream (still HTTP);
    // 405/501 = HTTP proxy without CONNECT (https sites will fail).
    if let Some(mut stream) = connect(addr, timeout) {
        let request = "CONNECT 127.0.0.1:9 HTTP/1.1\r\nHost: 127.0.0.1:9\r\n\
                       Proxy-Connection: close\r\n\r\n";
        if stream.write_all(request.as_bytes()).is_ok() {
            let mut buf = [0u8; 512];
            match stream.read(&mut buf) {
                Ok(n) if n > 0 => {
                    let text = String::from_utf8_lossy(&buf[..n]);
                    let first = text.lines().next().unwrap_or_default().trim();
                    if let Some(status) = parse_http_status(first) {
                        let auth_required = status == 407;
                        let no_connect = matches!(status, 405 | 501);
                        let mut out = ProxyDetection::new(
                            format!(
                                "Port {port} on {host} answers as an HTTP proxy \
                                 (CONNECT probe: HTTP {status}){} — set the proxy \
                                 type to HTTP and test again.",
                                if auth_required {
                                    " and requires a username/password"
                                } else if no_connect {
                                    ", but it refused CONNECT, so https sites may \
                                     not work through it"
                                } else {
                                    ""
                                }
                            ),
                            format!("HTTP CONNECT probe reply: {first}"),
                        );
                        out.kind = Some(ProxyKind::Http);
                        out.auth_required = auth_required;
                        return out;
                    }
                    notes.push(format!("HTTP CONNECT probe answered: {first:?}"));
                }
                Ok(_) => {
                    notes.push("HTTP CONNECT probe: connection closed (EOF)".into());
                    // Some HTTP proxies close a refused CONNECT instead of
                    // answering 502; an absolute-form GET still proves HTTP
                    // (407 when auth is required, an HTTP status otherwise).
                    if let Some(mut stream) = connect(addr, timeout) {
                        let request = "GET http://api.ipify.org/ HTTP/1.1\r\n                                       Host: api.ipify.org\r\n                                       Proxy-Connection: close\r\n\r\n";
                        if stream.write_all(request.as_bytes()).is_ok() {
                            let mut buf = [0u8; 512];
                            if let Ok(n) = stream.read(&mut buf) {
                                if n > 0 {
                                    let text = String::from_utf8_lossy(&buf[..n]);
                                    let first = text.lines().next().unwrap_or_default().trim();
                                    if let Some(status) = parse_http_status(first) {
                                        let mut out = ProxyDetection::new(
                                            format!(
                                                "Port {port} on {host} answers as an \
                                                 HTTP proxy (absolute-form probe: \
                                                 HTTP {status}){} — set the proxy \
                                                 type to HTTP and test again.",
                                                if status == 407 {
                                                    " and requires a username/password"
                                                } else {
                                                    ""
                                                }
                                            ),
                                            format!("HTTP absolute-form probe reply: {first}"),
                                        );
                                        out.kind = Some(ProxyKind::Http);
                                        out.auth_required = status == 407;
                                        return out;
                                    }
                                }
                            }
                        }
                    }
                }
                Err(e) => notes.push(format!("HTTP CONNECT probe: {e}")),
            }
        }
    }

    // --- SOCKS4: CONNECT 127.0.0.1:9, empty userid ------------------
    if let Some(mut stream) = connect(addr, timeout) {
        let request = [0x04, 0x01, 0x00, 0x09, 127, 0, 0, 1, 0x00];
        if stream.write_all(&request).is_ok() {
            let mut reply = [0u8; 8];
            match stream.read_exact(&mut reply) {
                Ok(()) if reply[0] == 0x00 && (90..=93).contains(&reply[1]) => {
                    let mut out = ProxyDetection::new(
                        format!(
                            "Port {port} on {host} answers as SOCKS4 — set the \
                             proxy type to SOCKS4 (or SOCKS4a for remote DNS) \
                             and test again."
                        ),
                        format!("SOCKS4 reply status {}", reply[1]),
                    );
                    out.kind = Some(ProxyKind::Socks4);
                    out.auth_required = reply[1] == 93;
                    return out;
                }
                Ok(()) => notes.push(format!(
                    "SOCKS4 probe answered {:02x} {:02x} (not SOCKS4)",
                    reply[0], reply[1]
                )),
                Err(e) => notes.push(format!("SOCKS4 probe: {e}")),
            }
        }
    }

    ProxyDetection::new(
        format!(
            "Something is listening on {host}:{port}, but it did not answer as \
             SOCKS5, HTTP or SOCKS4 — it may be an HTTPS (TLS-to-proxy) proxy, \
             a different service entirely, or the proxy app is not ready. \
             Check the proxy app's own settings for the protocol and port."
        ),
        notes.join("; "),
    )
}

fn parse_http_status(first_line: &str) -> Option<u16> {
    let mut parts = first_line.split_whitespace();
    let version = parts.next()?;
    if !version.starts_with("HTTP/") {
        return None;
    }
    parts.next()?.parse().ok()
}
