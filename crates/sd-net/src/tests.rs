//! Local integration tests: real proxy protocol servers (std threads,
//! 127.0.0.1 ephemeral ports) in front of a tiny HTTP target, fetched
//! through `build_client`. No external network.

use super::*;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ------------------------------------------------------------ test doubles

fn bind() -> (TcpListener, u16) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

fn read_head(stream: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let leftover = buf.split_off(pos + 4);
            buf.truncate(pos);
            return Some((String::from_utf8_lossy(&buf).into_owned(), leftover));
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
    }
}

fn pipe_both(a: TcpStream, b: TcpStream) {
    fn copy(mut from: TcpStream, mut to: TcpStream) {
        let mut buf = [0u8; 8192];
        loop {
            match from.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = to.shutdown(Shutdown::Write);
    }
    let a2 = a.try_clone().unwrap();
    let b2 = b.try_clone().unwrap();
    let t = std::thread::spawn(move || copy(a2, b2));
    copy(b, a);
    let _ = t.join();
}

struct Target {
    port: u16,
    hits: Arc<AtomicUsize>,
    request_lines: Arc<Mutex<Vec<String>>>,
}

/// Tiny HTTP target: records request lines, answers `body` for any path
/// (or a JSON ip body for `/ip`), then closes.
fn spawn_target(body: &'static str) -> Target {
    let (listener, port) = bind();
    let hits = Arc::new(AtomicUsize::new(0));
    let request_lines = Arc::new(Mutex::new(Vec::new()));
    let hits2 = hits.clone();
    let lines2 = request_lines.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let hits = hits2.clone();
            let lines = lines2.clone();
            std::thread::spawn(move || {
                let Some((head, _)) = read_head(&mut stream) else {
                    return;
                };
                hits.fetch_add(1, Ordering::SeqCst);
                let line = head.lines().next().unwrap_or_default().to_string();
                let is_ip = line.contains("/ip");
                lines.lock().unwrap().push(line);
                let payload = if is_ip {
                    r#"{"ip":"203.0.113.7"}"#
                } else {
                    body
                };
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    )
                    .as_bytes(),
                );
            });
        }
    });
    Target {
        port,
        hits,
        request_lines,
    }
}

/// Minimal HTTP proxy: absolute-form forwarding + CONNECT tunnel, with
/// optional Basic auth (407 when missing/wrong).
fn spawn_http_proxy(auth: Option<(&'static str, &'static str)>) -> (u16, Arc<AtomicUsize>) {
    let (listener, port) = bind();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits2 = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut client) = stream else { continue };
            let hits = hits2.clone();
            std::thread::spawn(move || {
                let Some((head, leftover)) = read_head(&mut client) else {
                    return;
                };
                hits.fetch_add(1, Ordering::SeqCst);
                if let Some((user, pass)) = auth {
                    // base64("alice:secret") etc. — compute expected header
                    // by checking the decoded value via a tiny decoder.
                    let ok = head.lines().any(|line| {
                        let lower = line.to_ascii_lowercase();
                        if !lower.starts_with("proxy-authorization: basic ") {
                            return false;
                        }
                        let token = line.rsplit(' ').next().unwrap_or_default();
                        base64_decode(token)
                            .map(|v| v == format!("{user}:{pass}").into_bytes())
                            .unwrap_or(false)
                    });
                    if !ok {
                        let _ = client.write_all(
                            b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        return;
                    }
                }
                let request_line = head.lines().next().unwrap_or_default().to_string();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let target = parts.next().unwrap_or_default().to_string();
                if method == "CONNECT" {
                    let Ok(mut upstream) = TcpStream::connect(&target) else {
                        let _ = client.write_all(
                            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        return;
                    };
                    if client
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .is_err()
                    {
                        return;
                    }
                    if !leftover.is_empty() {
                        let _ = upstream.write_all(&leftover);
                    }
                    pipe_both(client, upstream);
                    return;
                }
                // Absolute form http://host:port/path
                let Some(rest) = target.strip_prefix("http://") else {
                    return;
                };
                let (authority, path) = match rest.find('/') {
                    Some(i) => (&rest[..i], &rest[i..]),
                    None => (rest, "/"),
                };
                let authority = authority.rsplit('@').next().unwrap_or(authority);
                let connect_to = if authority.contains(':') {
                    authority.to_string()
                } else {
                    format!("{authority}:80")
                };
                let Ok(mut upstream) = TcpStream::connect(&connect_to) else {
                    let _ = client.write_all(
                        b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    return;
                };
                let mut out = format!("{method} {path} HTTP/1.1\r\n");
                for line in head.lines().skip(1) {
                    let lower = line.to_ascii_lowercase();
                    if lower.starts_with("proxy-") || lower.starts_with("connection:") {
                        continue;
                    }
                    out.push_str(line);
                    out.push_str("\r\n");
                }
                out.push_str("Connection: close\r\n\r\n");
                if upstream.write_all(out.as_bytes()).is_err() {
                    return;
                }
                if !leftover.is_empty() {
                    let _ = upstream.write_all(&leftover);
                }
                pipe_both(client, upstream);
            });
        }
    });
    (port, hits)
}

fn base64_decode(token: &str) -> Option<Vec<u8>> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut vals = Vec::new();
    for c in token.bytes() {
        if c == b'=' {
            break;
        }
        vals.push(TABLE.iter().position(|&t| t == c)? as u32);
    }
    let mut out = Vec::new();
    for chunk in vals.chunks(4) {
        let mut acc: u32 = 0;
        for (i, v) in chunk.iter().enumerate() {
            acc |= v << (18 - 6 * i);
        }
        out.push((acc >> 16) as u8);
        if chunk.len() > 2 {
            out.push((acc >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(acc as u8);
        }
    }
    Some(out)
}

#[derive(Debug, Clone, PartialEq)]
struct Socks5Request {
    atyp: u8,
    host: String,
    port: u16,
}

/// SOCKS5 server: optional user/pass auth; records requests.
/// `target.test` is mapped to 127.0.0.1 (remote-DNS proof).
fn spawn_socks5(
    auth: Option<(&'static str, &'static str)>,
) -> (u16, Arc<Mutex<Vec<Socks5Request>>>) {
    let (listener, port) = bind();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests2 = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut client) = stream else { continue };
            let requests = requests2.clone();
            std::thread::spawn(move || {
                let mut head = [0u8; 2];
                if client.read_exact(&mut head).is_err() || head[0] != 5 {
                    return;
                }
                let mut methods = vec![0u8; head[1] as usize];
                if client.read_exact(&mut methods).is_err() {
                    return;
                }
                if let Some((user, pass)) = auth {
                    if !methods.contains(&0x02) {
                        let _ = client.write_all(&[5, 0xFF]);
                        return;
                    }
                    if client.write_all(&[5, 0x02]).is_err() {
                        return;
                    }
                    let mut v = [0u8; 2];
                    if client.read_exact(&mut v).is_err() {
                        return;
                    }
                    let mut uname = vec![0u8; v[1] as usize];
                    if client.read_exact(&mut uname).is_err() {
                        return;
                    }
                    let mut plen = [0u8; 1];
                    if client.read_exact(&mut plen).is_err() {
                        return;
                    }
                    let mut passwd = vec![0u8; plen[0] as usize];
                    if client.read_exact(&mut passwd).is_err() {
                        return;
                    }
                    if uname != user.as_bytes() || passwd != pass.as_bytes() {
                        let _ = client.write_all(&[1, 1]); // auth failure
                        return;
                    }
                    if client.write_all(&[1, 0]).is_err() {
                        return;
                    }
                } else if client.write_all(&[5, 0x00]).is_err() {
                    return;
                }
                let mut req = [0u8; 4];
                if client.read_exact(&mut req).is_err() || req[0] != 5 || req[1] != 1 {
                    return;
                }
                let atyp = req[3];
                let host = match atyp {
                    1 => {
                        let mut ip = [0u8; 4];
                        if client.read_exact(&mut ip).is_err() {
                            return;
                        }
                        format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
                    }
                    3 => {
                        let mut len = [0u8; 1];
                        if client.read_exact(&mut len).is_err() {
                            return;
                        }
                        let mut name = vec![0u8; len[0] as usize];
                        if client.read_exact(&mut name).is_err() {
                            return;
                        }
                        String::from_utf8_lossy(&name).into_owned()
                    }
                    _ => return,
                };
                let mut port_bytes = [0u8; 2];
                if client.read_exact(&mut port_bytes).is_err() {
                    return;
                }
                let dst_port = u16::from_be_bytes(port_bytes);
                requests.lock().unwrap().push(Socks5Request {
                    atyp,
                    host: host.clone(),
                    port: dst_port,
                });
                let connect_host = if host == "target.test" {
                    "127.0.0.1"
                } else {
                    &host
                };
                let Ok(upstream) = TcpStream::connect((connect_host, dst_port)) else {
                    let _ = client.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]);
                    return;
                };
                if client.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).is_err() {
                    return;
                }
                pipe_both(client, upstream);
            });
        }
    });
    (port, requests)
}

#[derive(Debug, Clone, PartialEq)]
struct Socks4Request {
    userid: String,
    ip: [u8; 4],
    domain: Option<String>,
    port: u16,
}

/// SOCKS4/4a server: records requests; `target.test` -> 127.0.0.1.
/// When `expected_userid` is set, a different userid gets status 93.
fn spawn_socks4(expected_userid: Option<&'static str>) -> (u16, Arc<Mutex<Vec<Socks4Request>>>) {
    let (listener, port) = bind();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests2 = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut client) = stream else { continue };
            let requests = requests2.clone();
            std::thread::spawn(move || {
                let mut head = [0u8; 8];
                if client.read_exact(&mut head).is_err() || head[0] != 4 || head[1] != 1 {
                    return;
                }
                let dst_port = u16::from_be_bytes([head[2], head[3]]);
                let ip = [head[4], head[5], head[6], head[7]];
                let read_cstring = |client: &mut TcpStream| -> Option<String> {
                    let mut out = Vec::new();
                    loop {
                        let mut b = [0u8; 1];
                        client.read_exact(&mut b).ok()?;
                        if b[0] == 0 {
                            break;
                        }
                        out.push(b[0]);
                        if out.len() > 1024 {
                            return None;
                        }
                    }
                    Some(String::from_utf8_lossy(&out).into_owned())
                };
                let Some(userid) = read_cstring(&mut client) else {
                    return;
                };
                let domain = if ip[0] == 0 && ip[1] == 0 && ip[2] == 0 && ip[3] != 0 {
                    match read_cstring(&mut client) {
                        Some(d) => Some(d),
                        None => return,
                    }
                } else {
                    None
                };
                requests.lock().unwrap().push(Socks4Request {
                    userid: userid.clone(),
                    ip,
                    domain: domain.clone(),
                    port: dst_port,
                });
                if let Some(expected) = expected_userid {
                    if userid != expected {
                        let _ = client
                            .write_all(&[0, 93, head[2], head[3], ip[0], ip[1], ip[2], ip[3]]);
                        return;
                    }
                }
                let connect_host = match &domain {
                    Some(d) if d == "target.test" => "127.0.0.1".to_string(),
                    Some(d) => d.clone(),
                    None => format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]),
                };
                let Ok(upstream) = TcpStream::connect((connect_host.as_str(), dst_port)) else {
                    let _ =
                        client.write_all(&[0, 91, head[2], head[3], ip[0], ip[1], ip[2], ip[3]]);
                    return;
                };
                if client
                    .write_all(&[0, 90, head[2], head[3], ip[0], ip[1], ip[2], ip[3]])
                    .is_err()
                {
                    return;
                }
                pipe_both(client, upstream);
            });
        }
    });
    (port, requests)
}

// --------------------------------------------------------------- helpers

/// Manual config pointing at a local test proxy. Bypass list is emptied
/// so loopback targets really go through the proxy under test.
fn manual(kind: ProxyKind, port: u16) -> ProxyConfig {
    let mut cfg = ProxyConfig::manual(kind, "127.0.0.1", port);
    cfg.no_proxy = String::new();
    cfg.connect_timeout_secs = 5;
    cfg
}

fn fetch(cfg: &ProxyConfig, url: &str) -> Result<(u16, String), String> {
    let client = build_client(cfg, "sd-net-test", Duration::from_secs(10))?;
    let response = client
        .get(url)
        .send()
        .map_err(|e| friendly_error(cfg, &e))?;
    let status = response.status().as_u16();
    let body = response.text().map_err(|e| friendly_error(cfg, &e))?;
    Ok((status, body))
}

fn dead_port() -> u16 {
    // Port 1 is never handed out as an ephemeral port and nothing
    // listens on it in a test environment: connecting is refused.
    // (Bind-then-drop would race other tests reusing the port.)
    1
}

// ----------------------------------------------------------------- tests

#[test]
fn http_proxy_absolute_form() {
    let target = spawn_target("hello-via-http-proxy");
    let (proxy_port, proxy_hits) = spawn_http_proxy(None);
    let cfg = manual(ProxyKind::Http, proxy_port);
    let (status, body) = fetch(&cfg, &format!("http://127.0.0.1:{}/hello", target.port)).unwrap();
    assert_eq!(status, 200);
    assert_eq!(body, "hello-via-http-proxy");
    assert!(proxy_hits.load(Ordering::SeqCst) >= 1);
    // Target saw origin-form, proving the request went through the proxy.
    assert!(target.request_lines.lock().unwrap()[0].starts_with("GET /hello "));
}

#[test]
fn http_proxy_auth_success_and_407_distinguished() {
    let target = spawn_target("authed");
    let (proxy_port, _) = spawn_http_proxy(Some(("alice", "secret")));

    let mut cfg = manual(ProxyKind::Http, proxy_port);
    cfg.username = "alice".into();
    cfg.password = "secret".into();
    let (status, body) = fetch(&cfg, &format!("http://127.0.0.1:{}/", target.port)).unwrap();
    assert_eq!((status, body.as_str()), (200, "authed"));

    // Wrong password, plain HTTP target: the 407 is the response.
    cfg.password = "wrong".into();
    let (status, _) = fetch(&cfg, &format!("http://127.0.0.1:{}/", target.port)).unwrap();
    assert_eq!(status, 407);

    // Wrong password, HTTPS target: CONNECT is refused with 407 and the
    // error classifies as an authentication failure.
    let err = fetch(&cfg, &format!("https://127.0.0.1:{}/", target.port)).unwrap_err();
    assert!(
        err.contains("proxy authentication failed"),
        "expected auth classification, got: {err}"
    );
    assert_eq!(classify_error_message(&err), ProxyErrorKind::AuthFailed);

    // test_proxy surfaces the same distinction.
    let err = test_proxy(&cfg, &format!("https://127.0.0.1:{}/ip", target.port)).unwrap_err();
    assert!(err.contains("authentication"), "got: {err}");
}

#[test]
fn socks5_no_auth_and_remote_dns() {
    let target = spawn_target("via-socks5");
    let (proxy_port, requests) = spawn_socks5(None);

    let cfg = manual(ProxyKind::Socks5, proxy_port);
    let (status, body) = fetch(&cfg, &format!("http://127.0.0.1:{}/", target.port)).unwrap();
    assert_eq!((status, body.as_str()), (200, "via-socks5"));
    {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].atyp, 1, "IP form for an IP target");
        assert_eq!(reqs[0].host, "127.0.0.1");
    }

    // SOCKS5h: hostname is sent to the proxy (domain form), never
    // resolved locally — target.test does not exist in local DNS.
    let cfg = manual(ProxyKind::Socks5h, proxy_port);
    let (status, body) = fetch(&cfg, &format!("http://target.test:{}/", target.port)).unwrap();
    assert_eq!((status, body.as_str()), (200, "via-socks5"));
    let reqs = requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[1].atyp, 3, "domain form for remote DNS");
    assert_eq!(reqs[1].host, "target.test");
}

#[test]
fn socks5_auth_success_and_failure() {
    let target = spawn_target("via-socks5-auth");
    let (proxy_port, _) = spawn_socks5(Some(("alice", "secret")));

    let mut cfg = manual(ProxyKind::Socks5h, proxy_port);
    cfg.username = "alice".into();
    cfg.password = "secret".into();
    let (status, body) = fetch(&cfg, &format!("http://target.test:{}/", target.port)).unwrap();
    assert_eq!((status, body.as_str()), (200, "via-socks5-auth"));
    let hits_after_success = target.hits.load(Ordering::SeqCst);

    cfg.password = "wrong".into();
    let err = fetch(&cfg, &format!("http://target.test:{}/", target.port)).unwrap_err();
    assert!(
        err.contains("proxy authentication failed"),
        "expected auth classification, got: {err}"
    );
    // Fail-closed: the target was not contacted directly.
    assert_eq!(target.hits.load(Ordering::SeqCst), hits_after_success);
}

#[test]
fn socks4_native_and_socks4a_domain() {
    let target = spawn_target("via-socks4");
    let (proxy_port, requests) = spawn_socks4(None);

    // No userid configured: native reqwest SOCKS4.
    let cfg = manual(ProxyKind::Socks4, proxy_port);
    let (status, body) = fetch(&cfg, &format!("http://127.0.0.1:{}/", target.port)).unwrap();
    assert_eq!((status, body.as_str()), (200, "via-socks4"));
    {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].ip, [127, 0, 0, 1]);
        assert_eq!(reqs[0].domain, None);
        assert_eq!(reqs[0].userid, "");
    }

    // SOCKS4a: domain form (0.0.0.x + hostname), resolved by the proxy.
    let cfg = manual(ProxyKind::Socks4a, proxy_port);
    let (status, body) = fetch(&cfg, &format!("http://target.test:{}/", target.port)).unwrap();
    assert_eq!((status, body.as_str()), (200, "via-socks4"));
    let reqs = requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[1].domain.as_deref(), Some("target.test"));
    assert_eq!(reqs[1].ip[..3], [0, 0, 0]);
    assert_ne!(reqs[1].ip[3], 0);
}

#[test]
fn socks4_userid_via_forwarder() {
    let target = spawn_target("via-socks4-userid");
    let (proxy_port, requests) = spawn_socks4(Some("alice"));

    // Username set => local forwarder sends it as the SOCKS4 userid.
    // Plain-HTTP target exercises absolute-form rewriting.
    let mut cfg = manual(ProxyKind::Socks4a, proxy_port);
    cfg.username = "alice".into();
    let (status, body) = fetch(&cfg, &format!("http://target.test:{}/x", target.port)).unwrap();
    assert_eq!((status, body.as_str()), (200, "via-socks4-userid"));
    {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].userid, "alice");
        assert_eq!(reqs[0].domain.as_deref(), Some("target.test"));
    }
    assert!(target.request_lines.lock().unwrap()[0].starts_with("GET /x "));

    // Wrong userid: SOCKS4 status 93 -> 407 -> auth classification,
    // and the target is never contacted directly.
    let hits_before = target.hits.load(Ordering::SeqCst);
    cfg.username = "mallory".into();
    // Plain-HTTP target: the forwarder's 407 is the response.
    let (status, _) = fetch(&cfg, &format!("http://target.test:{}/", target.port)).unwrap();
    assert_eq!(status, 407);
    // HTTPS target: CONNECT is refused and classifies as auth failure.
    let err = fetch(&cfg, &format!("https://target.test:{}/", target.port)).unwrap_err();
    assert!(
        err.contains("proxy authentication failed"),
        "expected auth failure, got: {err}"
    );
    assert_eq!(target.hits.load(Ordering::SeqCst), hits_before);
}

#[test]
fn socks4_forwarder_connect_tunnel() {
    // Raw CONNECT through the forwarder (the HTTPS-target path), then a
    // plain HTTP request inside the tunnel.
    let target = spawn_target("inside-tunnel");
    let (proxy_port, requests) = spawn_socks4(Some("alice"));
    let mut cfg = manual(ProxyKind::Socks4, proxy_port);
    cfg.username = "alice".into();
    let url = crate::forwarder::socks4_forwarder_url(&cfg).unwrap();
    let authority = url.strip_prefix("http://").unwrap().to_string();
    let mut stream = TcpStream::connect(&authority).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .write_all(
            format!(
                "CONNECT 127.0.0.1:{} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                target.port, target.port
            )
            .as_bytes(),
        )
        .unwrap();
    let (head, _) = read_head(&mut stream).unwrap();
    assert!(head.contains("200"), "CONNECT reply: {head}");
    stream
        .write_all(b"GET /tunneled HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.contains("inside-tunnel"), "response: {response}");
    let reqs = requests.lock().unwrap();
    assert_eq!(reqs[0].userid, "alice");
    assert_eq!(reqs[0].ip, [127, 0, 0, 1]);
}

#[test]
fn manual_proxy_fail_closed_and_bypass() {
    let target = spawn_target("direct-or-nothing");
    // Dead proxy + no bypass: error, target untouched (no direct fallback).
    let cfg = manual(ProxyKind::Http, dead_port());
    let err = fetch(&cfg, &format!("http://127.0.0.1:{}/", target.port)).unwrap_err();
    assert!(err.contains("proxy unreachable"), "got: {err}");
    assert_eq!(target.hits.load(Ordering::SeqCst), 0);

    // Same dead proxy, but the target is on the bypass list: direct.
    let mut cfg = manual(ProxyKind::Http, dead_port());
    cfg.no_proxy = "127.0.0.1".into();
    let (status, body) = fetch(&cfg, &format!("http://127.0.0.1:{}/", target.port)).unwrap();
    assert_eq!((status, body.as_str()), (200, "direct-or-nothing"));
    assert_eq!(target.hits.load(Ordering::SeqCst), 1);
}

#[test]
fn https_proxy_attempts_tls_to_proxy_and_fails_closed() {
    // HTTPS proxy kind against a PLAIN http proxy: reqwest must try TLS
    // to the proxy, fail, and never contact the target directly.
    let target = spawn_target("must-not-see");
    let (proxy_port, _) = spawn_http_proxy(None);
    let mut cfg = manual(ProxyKind::Https, proxy_port);
    cfg.connect_timeout_secs = 2; // TLS handshake to a plain server stalls
    let err = fetch(&cfg, &format!("http://127.0.0.1:{}/", target.port)).unwrap_err();
    assert!(!err.is_empty());
    assert_eq!(target.hits.load(Ordering::SeqCst), 0);
}

#[test]
fn invalid_manual_config_is_an_error_not_direct() {
    let mut cfg = manual(ProxyKind::Socks5, 1080);
    cfg.host = String::new();
    let err = build_client(&cfg, "t", Duration::from_secs(5)).unwrap_err();
    assert!(err.contains("invalid proxy settings"), "got: {err}");
    assert!(err.contains("host is empty"), "got: {err}");

    cfg.host = "proxy".into();
    cfg.port = 0;
    assert!(build_client(&cfg, "t", Duration::from_secs(5)).is_err());
}

#[test]
fn none_and_system_modes_build() {
    build_client(&ProxyConfig::default(), "t", Duration::from_secs(5)).unwrap();
    let sys = ProxyConfig {
        mode: ProxyMode::System,
        ..Default::default()
    };
    build_client(&sys, "t", Duration::from_secs(5)).unwrap();
    // Direct fetch in None mode reaches a local target.
    let target = spawn_target("direct");
    let (status, body) = fetch(
        &ProxyConfig::default(),
        &format!("http://127.0.0.1:{}/", target.port),
    )
    .unwrap();
    assert_eq!((status, body.as_str()), (200, "direct"));
}

#[test]
fn test_proxy_reports_latency_and_exit_ip() {
    let target = spawn_target("unused");
    let (proxy_port, _) = spawn_http_proxy(None);
    let cfg = manual(ProxyKind::Http, proxy_port);
    let (latency, exit_ip) =
        test_proxy(&cfg, &format!("http://127.0.0.1:{}/ip", target.port)).unwrap();
    assert!(latency < Duration::from_secs(5));
    assert_eq!(exit_ip.as_deref(), Some("203.0.113.7"));
}

#[test]
fn test_proxy_unreachable_is_distinguished() {
    let cfg = manual(ProxyKind::Socks5, dead_port());
    let err = test_proxy(&cfg, "https://api.ipify.org?format=json").unwrap_err();
    assert!(err.contains("proxy unreachable"), "got: {err}");
    assert!(
        err.contains("socks5://127.0.0.1"),
        "masked proxy named: {err}"
    );
}

#[test]
fn classify_messages() {
    assert_eq!(
        classify_error_message("tunnel error: proxy authentication required"),
        ProxyErrorKind::AuthFailed
    );
    assert_eq!(
        classify_error_message("error connecting to socks proxy: credentials not accepted"),
        ProxyErrorKind::AuthFailed
    );
    assert_eq!(
        classify_error_message("operation timed out"),
        ProxyErrorKind::Timeout
    );
    assert_eq!(
        classify_error_message("tcp connect error: Connection refused (os error 111)"),
        ProxyErrorKind::Unreachable
    );
    assert_eq!(
        classify_error_message("failed to lookup address information"),
        ProxyErrorKind::Unreachable
    );
    assert_eq!(
        classify_error_message("invalid peer certificate: UnknownIssuer"),
        ProxyErrorKind::Other
    );
    assert_eq!(
        parse_exit_ip(r#"{"ip":"198.51.100.3"}"#).as_deref(),
        Some("198.51.100.3")
    );
    assert_eq!(
        parse_exit_ip("198.51.100.3\n").as_deref(),
        Some("198.51.100.3")
    );
    assert_eq!(parse_exit_ip("not an ip"), None);
}

// ---------------------------------------------------------- v0.4.1 detect

fn spawn_close_server() -> u16 {
    let (listener, port) = bind();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if let Ok(stream) = stream {
                drop(stream); // accept, then close without a word
            }
        }
    });
    port
}

#[test]
fn detect_socks5_http_and_auth() {
    let (socks_port, _) = spawn_socks5(None);
    let d = detect_proxy("127.0.0.1", socks_port, Duration::from_secs(2));
    assert_eq!(d.kind, Some(ProxyKind::Socks5), "{d:?}");
    assert!(!d.auth_required);
    assert!(d.summary.contains("SOCKS5"), "{}", d.summary);

    let (socks_auth_port, _) = spawn_socks5(Some(("alice", "secret")));
    let d = detect_proxy("127.0.0.1", socks_auth_port, Duration::from_secs(2));
    assert_eq!(d.kind, Some(ProxyKind::Socks5), "{d:?}");
    assert!(d.auth_required, "{d:?}");

    let (http_port, _) = spawn_http_proxy(None);
    let d = detect_proxy("127.0.0.1", http_port, Duration::from_secs(2));
    assert_eq!(d.kind, Some(ProxyKind::Http), "{d:?}");
    assert!(!d.auth_required);

    let (http_auth_port, _) = spawn_http_proxy(Some(("alice", "secret")));
    let d = detect_proxy("127.0.0.1", http_auth_port, Duration::from_secs(2));
    assert_eq!(d.kind, Some(ProxyKind::Http), "{d:?}");
    assert!(d.auth_required, "{d:?}");
}

#[test]
fn detect_dead_port_and_close_server() {
    let d = detect_proxy("127.0.0.1", dead_port(), Duration::from_secs(2));
    assert_eq!(d.kind, None, "{d:?}");
    assert!(d.summary.contains("Nothing is listening"), "{}", d.summary);

    let port = spawn_close_server();
    let d = detect_proxy("127.0.0.1", port, Duration::from_secs(2));
    assert_eq!(d.kind, None, "{d:?}");
    assert!(d.summary.contains("did not answer as"), "{}", d.summary);
}

#[test]
fn detect_localhost_suggests_127_0_0_1() {
    let (socks_port, _) = spawn_socks5(None);
    let d = detect_proxy("localhost", socks_port, Duration::from_secs(2));
    assert_eq!(d.kind, Some(ProxyKind::Socks5), "{d:?}");
    assert_eq!(d.suggested_host.as_deref(), Some("127.0.0.1"), "{d:?}");
    assert!(d.summary.contains("127.0.0.1"), "{}", d.summary);
}

#[test]
fn hassan_tunnel_eof_error_gets_socks5_hint() {
    // Hassan's exact v0.4.1 failure: type HTTP, port actually SOCKS5.
    // "proxy unreachable (http://localhost:9080): error sending request
    //  for url (https://api.ipify.org/?format=json): client error
    //  (Connect): tunnel error: unexpected end of file"
    let (socks_port, _) = spawn_socks5(None);
    let cfg = manual(ProxyKind::Http, socks_port);
    let err = test_proxy(&cfg, "https://api.ipify.org?format=json").unwrap_err();
    assert!(err.contains("may be SOCKS5"), "hint missing: {err}");
    assert!(err.contains("Detect type"), "hint missing: {err}");
    // And the raw detail is still present for the log.
    assert!(err.contains("Detail:"), "{err}");

    // The exact raw string classifies + hints correctly on its own.
    let mut cfg = manual(ProxyKind::Http, 9080);
    cfg.host = "localhost".into();
    let raw = "error sending request for url (https://api.ipify.org/?format=json): \
               client error (Connect): tunnel error: unexpected end of file";
    let hint = diagnostic_hint(&cfg, raw).unwrap();
    assert!(hint.contains("may be SOCKS5"), "{hint}");
    assert_eq!(classify_error_message(raw), ProxyErrorKind::Unreachable);
}

#[test]
fn socks5_pointed_at_http_proxy_gets_handshake_hint() {
    let (http_port, _) = spawn_http_proxy(None);
    let cfg = manual(ProxyKind::Socks5, http_port);
    let err = test_proxy(&cfg, "https://api.ipify.org?format=json").unwrap_err();
    assert!(
        err.contains("SOCKS handshake") || err.contains("Detect type"),
        "hint missing: {err}"
    );
}

#[test]
fn diagnostic_hints_for_socks_reply_codes_and_refused() {
    let cfg = manual(ProxyKind::Socks5h, 9080);
    for (raw, needle) in [
        ("SOCKS error: general server failure", "upstream"),
        ("SOCKS error: host unreachable", "SOCKS5h"),
        ("SOCKS error: network unreachable", "upstream"),
        ("SOCKS error: connection not allowed", "rules"),
        ("SOCKS error: connection refused", "upstream"),
        (
            "io error during SOCKS handshake",
            "closed the connection during the SOCKS handshake",
        ),
        ("credentials not accepted", "rejected the username/password"),
    ] {
        let hint = diagnostic_hint(&cfg, raw).unwrap_or_default();
        assert!(hint.contains(needle), "{raw} -> {hint}");
    }
    let mut cfg = manual(ProxyKind::Socks5, 9080);
    cfg.host = "localhost".into();
    let hint =
        diagnostic_hint(&cfg, "tcp connect error: Connection refused (os error 111)").unwrap();
    assert!(hint.contains("nothing is listening"), "{hint}");
    assert!(hint.contains("127.0.0.1"), "{hint}");
}

#[test]
fn localhost_manual_proxy_is_pinned_to_ipv4() {
    // Proxy listens on 127.0.0.1 only; host entered as localhost.
    let target = spawn_target("via-localhost");
    let (proxy_port, _) = spawn_http_proxy(None);
    let mut cfg = manual(ProxyKind::Http, proxy_port);
    cfg.host = "localhost".into();
    cfg.no_proxy = String::new();
    let (status, body) = fetch(&cfg, &format!("http://127.0.0.1:{}/", target.port)).unwrap();
    assert_eq!((status, body.as_str()), (200, "via-localhost"));
}

#[test]
fn test_fallback_moves_past_endpoint_http_error() {
    // First endpoint 503s (tunnel/direct works), second answers.
    let (listener, port) = bind();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let Some((head, _)) = read_head(&mut stream) else {
                    return;
                };
                let (status, body) = if head.contains("/fail") {
                    ("503 Service Unavailable", "blocked")
                } else {
                    ("200 OK", r#"{"ip":"203.0.113.9"}"#)
                };
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            });
        }
    });
    let report = test_proxy_endpoints(
        &ProxyConfig::default(),
        &[
            &format!("http://127.0.0.1:{port}/fail"),
            &format!("http://127.0.0.1:{port}/ip"),
        ],
    )
    .unwrap();
    assert!(report.endpoint.ends_with("/ip"), "{report:?}");
    assert_eq!(report.exit_ip.as_deref(), Some("203.0.113.9"));
}

#[test]
fn onionhop_like_connect_response_is_accepted() {
    // Hassan's OnionHop: curl --proxy http://127.0.0.1:9080 works,
    // replying "HTTP/1.1 200 Connection Established" + Proxy-Agent.
    // Mimic that strictly: CONNECT-only proxy, that exact response,
    // then pipe. Our client must get past CONNECT (the subsequent TLS
    // handshake to the plain-HTTP target then fails, which is fine —
    // what must NOT happen is a tunnel error).
    let target = spawn_target("onionhop-target");
    let (listener, proxy_port) = bind();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen2 = seen.clone();
    let target_port = target.port;
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut client) = stream else { continue };
            let seen = seen2.clone();
            std::thread::spawn(move || {
                let Some((head, leftover)) = read_head(&mut client) else {
                    return;
                };
                seen.lock()
                    .unwrap()
                    .push(head.lines().next().unwrap_or_default().to_string());
                let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", target_port)) else {
                    return;
                };
                if client
                    .write_all(
                        b"HTTP/1.1 200 Connection Established\r\nProxy-Agent: OnionHop\r\n\r\n",
                    )
                    .is_err()
                {
                    return;
                }
                if !leftover.is_empty() {
                    let _ = upstream.write_all(&leftover);
                }
                pipe_both(client, upstream);
            });
        }
    });
    // host=localhost on purpose: pinned to 127.0.0.1 (IPv4-only proxy).
    let mut cfg = manual(ProxyKind::Http, proxy_port);
    cfg.host = "localhost".into();
    cfg.no_proxy = String::new();
    let err = fetch(&cfg, "https://target.test/").unwrap_err();
    assert!(
        !err.contains("tunnel error") && !err.contains("unexpected end of file"),
        "CONNECT must succeed against OnionHop-style reply, got: {err}"
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].starts_with("CONNECT target.test:443"), "{seen:?}");
}
