//! Local forwarding proxy for SOCKS4/4a **with a userid**.
//!
//! reqwest (via hyper-util) speaks SOCKS4/4a natively, but it always
//! sends an empty userid — there is no API to set one. SOCKS4's only
//! authentication is that userid, so when the user configures one we
//! cannot just drop it. Instead this module runs a tiny in-process
//! HTTP proxy on `127.0.0.1:<ephemeral>` that tunnels through the real
//! SOCKS4/4a proxy with the configured userid, and reqwest is pointed
//! at the forwarder as a plain HTTP proxy:
//!
//! * HTTPS targets: reqwest sends `CONNECT host:port`; we SOCKS4-connect
//!   and pipe bytes both ways.
//! * HTTP targets: reqwest sends an absolute-URI request; we parse the
//!   target, SOCKS4-connect, rewrite the request line to origin-form,
//!   force `Connection: close` (one request per connection, so no
//!   later absolute-form request can slip through unrewritten), and pipe.
//!
//! Fail-closed: any SOCKS4 or forwarder failure answers `502` and closes
//! — traffic is never sent directly. Forwarders are cached per proxy
//! configuration for the life of the process (one listener thread each),
//! so repeated client builds do not leak threads or ports. The listener
//! binds loopback only and accepts nothing but proxy requests for the
//! one configured upstream.

use sd_core::proxy::{ProxyConfig, ProxyKind};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ForwarderKey {
    kind: ProxyKind,
    host: String,
    port: u16,
    userid: String,
    connect_timeout_secs: u64,
}

#[derive(Debug, Clone)]
struct Upstream {
    kind: ProxyKind,
    host: String,
    port: u16,
    userid: String,
    connect_timeout: Duration,
}

static FORWARDERS: Mutex<Option<HashMap<ForwarderKey, String>>> = Mutex::new(None);

/// URL of the local forwarder for this SOCKS4/4a config, starting it on
/// first use. Caller must have validated the config.
pub(crate) fn socks4_forwarder_url(proxy: &ProxyConfig) -> Result<String, String> {
    debug_assert!(matches!(proxy.kind, ProxyKind::Socks4 | ProxyKind::Socks4a));
    let key = ForwarderKey {
        kind: proxy.kind,
        host: proxy.host.trim().to_string(),
        port: proxy.port,
        userid: proxy.username.clone(),
        connect_timeout_secs: proxy.connect_timeout_secs,
    };
    let mut guard = FORWARDERS
        .lock()
        .map_err(|_| "proxy forwarder registry is poisoned".to_string())?;
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(url) = map.get(&key) {
        return Ok(url.clone());
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| format!("could not start local SOCKS4 forwarder: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("could not start local SOCKS4 forwarder: {e}"))?;
    let upstream = Upstream {
        kind: key.kind,
        host: key.host.clone(),
        port: key.port,
        userid: key.userid.clone(),
        connect_timeout: Duration::from_secs(key.connect_timeout_secs.max(1)),
    };
    std::thread::Builder::new()
        .name("sd-net-socks4-forwarder".to_string())
        .spawn(move || accept_loop(listener, upstream))
        .map_err(|e| format!("could not start local SOCKS4 forwarder: {e}"))?;
    let url = format!("http://127.0.0.1:{}", addr.port());
    map.insert(key, url.clone());
    Ok(url)
}

fn accept_loop(listener: TcpListener, upstream: Upstream) {
    for stream in listener.incoming() {
        match stream {
            Ok(client) => {
                let upstream = upstream.clone();
                let _ = std::thread::Builder::new()
                    .name("sd-net-socks4-conn".to_string())
                    .spawn(move || handle_client(client, &upstream));
            }
            Err(_) => {
                // Transient accept errors (e.g. EMFILE): back off
                // briefly instead of spinning or dying — dying would
                // silently break every later request through this proxy.
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn handle_client(mut client: TcpStream, upstream: &Upstream) {
    let _ = client.set_nodelay(true);
    let _ = client.set_read_timeout(Some(Duration::from_secs(30)));
    let (head, leftover) = match read_head(&mut client) {
        Ok(parts) => parts,
        Err(_) => return,
    };
    let head_text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = head_text.lines();
    let request_line = lines.next().unwrap_or_default().to_string();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_ascii_uppercase();
    let target = parts.next().unwrap_or_default().to_string();
    if method.is_empty() || target.is_empty() {
        reply_error(&mut client, "malformed proxy request");
        return;
    }

    if method == "CONNECT" {
        let Some((host, port)) = parse_authority(&target, 443) else {
            reply_error(&mut client, "malformed CONNECT target");
            return;
        };
        match socks4_connect(upstream, &host, port) {
            Ok(mut tunnel) => {
                if client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .is_err()
                {
                    return;
                }
                if !leftover.is_empty() && tunnel.write_all(&leftover).is_err() {
                    return;
                }
                let _ = client.set_read_timeout(None);
                pipe_both(client, tunnel);
            }
            Err(e) => reply_forward_error(&mut client, &e),
        }
        return;
    }

    // Plain HTTP: absolute-form target, e.g. http://host:port/path?q=1
    let Some((host, port, path)) = parse_absolute_uri(&target) else {
        reply_error(&mut client, "expected an absolute http:// URI or CONNECT");
        return;
    };
    match socks4_connect(upstream, &host, port) {
        Ok(mut tunnel) => {
            let mut out = format!("{method} {path} HTTP/1.1\r\n");
            for line in lines {
                let lower = line.to_ascii_lowercase();
                if lower.starts_with("proxy-authorization:")
                    || lower.starts_with("proxy-connection:")
                    || lower.starts_with("connection:")
                {
                    continue;
                }
                out.push_str(line);
                out.push_str("\r\n");
            }
            out.push_str("Connection: close\r\n\r\n");
            if tunnel.write_all(out.as_bytes()).is_err() {
                return;
            }
            if !leftover.is_empty() && tunnel.write_all(&leftover).is_err() {
                return;
            }
            let _ = client.set_read_timeout(None);
            pipe_both(client, tunnel);
        }
        Err(e) => reply_forward_error(&mut client, &e),
    }
}

/// A SOCKS4 userid rejection (status 93) is an authentication failure:
/// answer 407 so reqwest/callers classify it as such, not as a generic
/// gateway error.
fn reply_forward_error(client: &mut TcpStream, error: &ForwardError) {
    if error.auth {
        let body = format!("proxy error: {}\n", error.message);
        let _ = client.write_all(
            format!(
                "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"socks4\"\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
        let _ = client.shutdown(Shutdown::Both);
    } else {
        reply_error(client, &error.message);
    }
}

struct ForwardError {
    auth: bool,
    message: String,
}

impl ForwardError {
    fn other(message: String) -> Self {
        Self {
            auth: false,
            message,
        }
    }
}

fn reply_error(client: &mut TcpStream, detail: &str) {
    let detail: String = detail.chars().filter(|c| !c.is_control()).collect();
    let body = format!("proxy error: {detail}\n");
    let _ = client.write_all(
        format!(
            "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
    let _ = client.shutdown(Shutdown::Both);
}

/// Read until the end of the HTTP head (`\r\n\r\n`), returning the head
/// and any bytes already read past it (request body / tunnel payload).
fn read_head(stream: &mut TcpStream) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    const MAX_HEAD: usize = 64 * 1024;
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            let leftover = buf.split_off(pos + 4);
            buf.truncate(pos);
            return Ok((buf, leftover));
        }
        if buf.len() > MAX_HEAD {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "proxy request head too large",
            ));
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "proxy client closed before sending a request",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// `host:port`, `[ipv6]:port`, or bare host (default port).
fn parse_authority(authority: &str, default_port: u16) -> Option<(String, u16)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = match after {
            "" => default_port,
            _ => after.strip_prefix(':')?.parse().ok()?,
        };
        return Some((host.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => Some((host.to_string(), port.parse().ok()?)),
        _ if !authority.is_empty() => Some((authority.to_string(), default_port)),
        _ => None,
    }
}

/// `http://host[:port][/path][?query]` -> (host, port, path-and-query).
fn parse_absolute_uri(uri: &str) -> Option<(String, u16, String)> {
    let rest = uri
        .strip_prefix("http://")
        .or_else(|| uri.strip_prefix("HTTP://"))?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    // Strip any userinfo (reqwest does not send it to proxies, but be safe).
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = parse_authority(authority, 80)?;
    let path = if path.is_empty() { "/" } else { path };
    Some((host, port, path.to_string()))
}

/// Open a TCP connection to `target_host:target_port` through the
/// SOCKS4/4a upstream, sending the configured userid.
fn socks4_connect(
    upstream: &Upstream,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, ForwardError> {
    let proxy_addr = resolve_first(&upstream.host, upstream.port).map_err(|e| {
        ForwardError::other(format!(
            "cannot resolve SOCKS proxy {}:{}: {e}",
            upstream.host, upstream.port
        ))
    })?;
    let mut stream =
        TcpStream::connect_timeout(&proxy_addr, upstream.connect_timeout).map_err(|e| {
            ForwardError::other(format!(
                "cannot connect to SOCKS proxy {}:{}: {e}",
                upstream.host, upstream.port
            ))
        })?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(upstream.connect_timeout));
    let _ = stream.set_write_timeout(Some(upstream.connect_timeout));

    // Destination: IPv4 literal, domain (4a), or locally resolved IPv4 (4).
    let (dst_ip, domain): (Ipv4Addr, Option<&str>) = if let Ok(ip) = target_host.parse::<Ipv4Addr>()
    {
        (ip, None)
    } else if upstream.kind == ProxyKind::Socks4a {
        // 0.0.0.x (x != 0) signals "domain name follows".
        (Ipv4Addr::new(0, 0, 0, 1), Some(target_host))
    } else {
        let addr = resolve_first(target_host, target_port).map_err(|e| {
            ForwardError::other(format!(
                "cannot resolve {target_host} locally for SOCKS4: {e}"
            ))
        })?;
        match addr {
            SocketAddr::V4(v4) => (*v4.ip(), None),
            SocketAddr::V6(_) => {
                return Err(ForwardError::other(format!(
                    "{target_host} resolved to IPv6 only; SOCKS4 cannot carry IPv6 (use SOCKS5)"
                )))
            }
        }
    };

    let mut request = Vec::with_capacity(9 + upstream.userid.len() + target_host.len() + 1);
    request.push(0x04); // VN
    request.push(0x01); // CD = CONNECT
    request.extend_from_slice(&target_port.to_be_bytes());
    request.extend_from_slice(&dst_ip.octets());
    request.extend_from_slice(upstream.userid.as_bytes());
    request.push(0x00);
    if let Some(domain) = domain {
        request.extend_from_slice(domain.as_bytes());
        request.push(0x00);
    }
    stream
        .write_all(&request)
        .map_err(|e| ForwardError::other(format!("SOCKS4 handshake write failed: {e}")))?;

    let mut reply = [0u8; 8];
    stream
        .read_exact(&mut reply)
        .map_err(|e| ForwardError::other(format!("SOCKS4 handshake read failed: {e}")))?;
    if reply[0] != 0x00 {
        return Err(ForwardError::other(format!(
            "SOCKS4 proxy sent an invalid reply (version {})",
            reply[0]
        )));
    }
    match reply[1] {
        90 => {
            let _ = stream.set_read_timeout(None);
            let _ = stream.set_write_timeout(None);
            Ok(stream)
        }
        91 => Err(ForwardError::other(
            "SOCKS4 proxy rejected the connection (91)".to_string(),
        )),
        92 => Err(ForwardError::other(
            "SOCKS4 proxy could not connect to the identd service on this machine (92)".to_string(),
        )),
        93 => Err(ForwardError {
            auth: true,
            message: "SOCKS4 proxy rejected the userid (93: identd userid mismatch)".to_string(),
        }),
        other => Err(ForwardError::other(format!(
            "SOCKS4 proxy failed the connection (status {other})"
        ))),
    }
}

fn resolve_first(host: &str, port: u16) -> std::io::Result<SocketAddr> {
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    (bare, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no addresses resolved"))
}

/// Copy bytes in both directions until either side closes.
fn pipe_both(a: TcpStream, b: TcpStream) {
    let a_clone = match a.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let b_clone = match b.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let upstream_thread = std::thread::spawn(move || copy_and_shutdown(a_clone, b_clone));
    copy_and_shutdown(b, a);
    let _ = upstream_thread.join();
}

fn copy_and_shutdown(mut from: TcpStream, mut to: TcpStream) {
    let mut buf = [0u8; 16 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let _ = to.shutdown(Shutdown::Write);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_targets() {
        assert_eq!(
            parse_authority("example.com:443", 443),
            Some(("example.com".to_string(), 443))
        );
        assert_eq!(
            parse_authority("[::1]:8443", 443),
            Some(("::1".to_string(), 8443))
        );
        assert_eq!(
            parse_absolute_uri("http://example.com/path?q=1"),
            Some(("example.com".to_string(), 80, "/path?q=1".to_string()))
        );
        assert_eq!(
            parse_absolute_uri("http://127.0.0.1:8080"),
            Some(("127.0.0.1".to_string(), 8080, "/".to_string()))
        );
        assert_eq!(parse_absolute_uri("https://example.com/"), None);
        assert_eq!(parse_absolute_uri("/just/a/path"), None);
    }
}
