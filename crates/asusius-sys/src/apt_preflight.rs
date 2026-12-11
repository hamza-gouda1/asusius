// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use asusius_core::models::RepoProbeResult;
use futures_util::future::join_all;
use futures_util::stream::FuturesUnordered;
use futures_util::StreamExt;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{lookup_host, TcpStream};
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use url::Url;

pub const DEFAULT_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(5);
const HAPPY_EYEBALLS_STAGGER: Duration = Duration::from_millis(150);
const HAPPY_EYEBALLS_MAX_CANDIDATES: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AptSourceEntry {
    pub uri: String,
    pub host: String,
    pub scheme: String,
    pub source_file: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProxyConfig {
    pub http_proxy: Option<String>,
    pub https_proxy: Option<String>,
}

impl ProxyConfig {
    pub fn from_root_and_env(root: &Path) -> Self {
        let mut cfg = Self {
            http_proxy: env::var("http_proxy")
                .or_else(|_| env::var("HTTP_PROXY"))
                .ok()
                .filter(|s| !s.is_empty()),
            https_proxy: env::var("https_proxy")
                .or_else(|_| env::var("HTTPS_PROXY"))
                .ok()
                .filter(|s| !s.is_empty()),
        };
        let conf_dir = root.join("etc/apt/apt.conf.d");
        if let Ok(rd) = fs::read_dir(conf_dir) {
            let mut paths: Vec<_> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
            paths.sort();
            for p in paths {
                if let Ok(text) = fs::read_to_string(p) {
                    parse_apt_proxy_text(&text, &mut cfg);
                }
            }
        }
        if let Ok(text) = fs::read_to_string(root.join("etc/apt/apt.conf")) {
            parse_apt_proxy_text(&text, &mut cfg);
        }
        cfg
    }

    pub fn for_scheme(&self, scheme: &str) -> Option<&str> {
        match scheme {
            "https" => self.https_proxy.as_deref().or(self.http_proxy.as_deref()),
            "http" => self.http_proxy.as_deref(),
            _ => None,
        }
    }
}

fn parse_apt_proxy_text(text: &str, cfg: &mut ProxyConfig) {
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("//") || t.starts_with('#') {
            continue;
        }
        if let Some(val) = extract_quoted_directive(t, "Acquire::http::Proxy") {
            if !val.eq_ignore_ascii_case("DIRECT") && !val.eq_ignore_ascii_case("false") {
                cfg.http_proxy = Some(val);
            }
        }
        if let Some(val) = extract_quoted_directive(t, "Acquire::https::Proxy") {
            if !val.eq_ignore_ascii_case("DIRECT") && !val.eq_ignore_ascii_case("false") {
                cfg.https_proxy = Some(val);
            }
        }
    }
}

fn extract_quoted_directive(line: &str, key: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let key_low = key.to_ascii_lowercase();
    let idx = lower.find(&key_low)?;
    let rest = &line[idx + key.len()..];
    let first_q = rest.find('"')?;
    let after = &rest[first_q + 1..];
    let second_q = after.find('"')?;
    Some(after[..second_q].trim().to_string())
}

/// Collect distinct HTTP/HTTPS APT repository origin URLs under `<root>/etc/apt/`.
pub fn discover_apt_origins(root: &Path) -> Vec<AptSourceEntry> {
    let mut files = Vec::new();
    let main_list = root.join("etc/apt/sources.list");
    if main_list.is_file() {
        files.push(main_list);
    }
    let dir = root.join("etc/apt/sources.list.d");
    if let Ok(rd) = fs::read_dir(dir) {
        let mut extra: Vec<_> = rd
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| {
                p.is_file()
                    && matches!(
                        p.extension().and_then(|s| s.to_str()),
                        Some("list" | "sources")
                    )
            })
            .collect();
        extra.sort();
        files.extend(extra);
    }

    let mut seen_uris = BTreeSet::new();
    let mut out = Vec::new();
    for file in files {
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        let label = file.display().to_string();
        let uris = if file.extension().and_then(|s| s.to_str()) == Some("sources") {
            parse_deb822_sources(&text)
        } else {
            parse_legacy_list(&text)
        };
        for raw_uri in uris {
            let Ok(url) = Url::parse(&raw_uri) else {
                continue;
            };
            let scheme = url.scheme().to_ascii_lowercase();
            if !matches!(scheme.as_str(), "http" | "https") {
                continue;
            }
            let Some(host) = url.host_str().map(|h| h.to_string()) else {
                continue;
            };
            let norm = normalize_origin(&url);
            if seen_uris.insert(norm.clone()) {
                out.push(AptSourceEntry {
                    uri: norm,
                    host,
                    scheme,
                    source_file: label.clone(),
                });
            }
        }
    }
    out
}

fn normalize_origin(url: &Url) -> String {
    let port_part = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = url.path().trim_end_matches('/');
    format!(
        "{}://{}{}{}",
        url.scheme(),
        url.host_str().unwrap_or(""),
        port_part,
        path
    )
}

pub fn parse_legacy_list(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 3 || !matches!(tokens[0], "deb" | "deb-src") {
            continue;
        }
        let mut idx = 1;
        if tokens[idx].starts_with('[') {
            while idx < tokens.len() && !tokens[idx].ends_with(']') {
                idx += 1;
            }
            idx += 1;
        }
        if idx < tokens.len() {
            out.push(tokens[idx].to_string());
        }
    }
    out
}

pub fn parse_deb822_sources(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for stanza in text.split("\n\n") {
        let mut enabled = true;
        let mut uris = Vec::new();
        let mut in_uris = false;
        for line in stanza.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if line.starts_with(' ') || line.starts_with('\t') {
                if in_uris {
                    uris.extend(trimmed.split_whitespace().map(ToString::to_string));
                }
                continue;
            }
            in_uris = false;
            if let Some((k, v)) = trimmed.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                let val = v.trim();
                if kl == "enabled"
                    && matches!(val.to_ascii_lowercase().as_str(), "no" | "false" | "0")
                {
                    enabled = false;
                } else if kl == "uris" {
                    in_uris = true;
                    uris.extend(val.split_whitespace().map(ToString::to_string));
                }
            }
        }
        if enabled {
            out.extend(uris);
        }
    }
    out
}

/// Probe all distinct APT origins concurrently within `probe_timeout`.
pub async fn probe_origins(
    origins: &[AptSourceEntry],
    proxy: &ProxyConfig,
    probe_timeout: Duration,
) -> Vec<RepoProbeResult> {
    let tls_cfg = Arc::new(build_tls_config());
    let futs = origins.iter().map(|entry| {
        let tls = Arc::clone(&tls_cfg);
        let pxy = proxy.for_scheme(&entry.scheme).map(ToString::to_string);
        async move { probe_single_origin(entry, pxy.as_deref(), tls, probe_timeout).await }
    });
    join_all(futs).await
}

fn build_tls_config() -> rustls::ClientConfig {
    let root_store = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    rustls::ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth()
}

/// Interleave IPv6 and IPv4 socket addresses `[v6_0, v4_0, v6_1, v4_1, ...]`
/// per RFC 8305 so a blackholed address family never stalls connection setup.
pub fn interleave_addrs(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut v6 = Vec::new();
    let mut v4 = Vec::new();
    for addr in addrs {
        if addr.is_ipv6() {
            v6.push(addr);
        } else {
            v4.push(addr);
        }
    }
    let max_len = v6.len().max(v4.len());
    let mut out = Vec::with_capacity(v6.len() + v4.len());
    for i in 0..max_len {
        if let Some(a) = v6.get(i) {
            out.push(*a);
        }
        if let Some(a) = v4.get(i) {
            out.push(*a);
        }
    }
    out
}

/// Race interleaved candidate socket addresses with staggered 150ms delays.
pub async fn connect_happy_eyeballs_addrs(addrs: Vec<SocketAddr>) -> Result<TcpStream, String> {
    let candidates: Vec<SocketAddr> = interleave_addrs(addrs)
        .into_iter()
        .take(HAPPY_EYEBALLS_MAX_CANDIDATES)
        .collect();
    if candidates.is_empty() {
        return Err("no resolved addresses".into());
    }
    let mut futs = FuturesUnordered::new();
    for (idx, addr) in candidates.into_iter().enumerate() {
        futs.push(async move {
            if idx > 0 {
                tokio::time::sleep(HAPPY_EYEBALLS_STAGGER * idx as u32).await;
            }
            TcpStream::connect(addr)
                .await
                .map_err(|e| format!("{addr}: {e}"))
        });
    }
    let mut last_err = String::from("connect failed");
    while let Some(res) = futs.next().await {
        match res {
            Ok(stream) => return Ok(stream),
            Err(err) => last_err = err,
        }
    }
    Err(format!("connect failed: {last_err}"))
}

async fn connect_happy_eyeballs(host: &str, port: u16) -> Result<TcpStream, String> {
    let resolved: Vec<SocketAddr> = lookup_host((host, port))
        .await
        .map_err(|e| format!("DNS lookup failed: {e}"))?
        .collect();
    connect_happy_eyeballs_addrs(resolved).await
}

async fn send_https_head(
    stream: TcpStream,
    host: &str,
    path: &str,
    tls_config: Arc<rustls::ClientConfig>,
) -> Result<u16, String> {
    let server_name =
        ServerName::try_from(host.to_string()).map_err(|_| format!("invalid TLS host {host:?}"))?;
    let connector = TlsConnector::from(tls_config);
    let mut tls_stream = connector
        .connect(server_name, stream)
        .await
        .map_err(|e| format!("TLS handshake failed: {e}"))?;
    let req = format!(
        "HEAD {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: asusius-preflight\r\nConnection: close\r\n\r\n"
    );
    tls_stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    read_http_status(&mut tls_stream).await
}

pub async fn probe_single_origin(
    entry: &AptSourceEntry,
    proxy_url: Option<&str>,
    tls_config: Arc<rustls::ClientConfig>,
    probe_timeout: Duration,
) -> RepoProbeResult {
    let t0 = Instant::now();
    let res = timeout(probe_timeout, async {
        let url = Url::parse(&entry.uri)
            .map_err(|e| format!("invalid URL: {e}"))?;
        let host = url.host_str().ok_or_else(|| "missing host".to_string())?.to_string();
        let port = url.port_or_known_default().unwrap_or(80);
        let path = if url.path().is_empty() {
            "/"
        } else {
            url.path()
        };

        if let Some(px) = proxy_url {
            let p_url = Url::parse(px).map_err(|e| format!("invalid proxy URL: {e}"))?;
            let p_host = p_url.host_str().ok_or_else(|| "proxy missing host".to_string())?;
            let p_port = p_url.port_or_known_default().unwrap_or(3128);
            let mut stream = connect_happy_eyeballs(p_host, p_port)
                .await
                .map_err(|e| format!("proxy {e}"))?;
            if entry.scheme == "https" {
                let req = format!(
                    "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\nUser-Agent: asusius-preflight\r\n\r\n"
                );
                stream.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
                let status = read_http_connect_status(&mut stream).await?;
                if !(200..300).contains(&status) {
                    return Ok(status);
                }
                return send_https_head(stream, &host, path, tls_config).await;
            }
            let req = format!(
                "HEAD {} HTTP/1.1\r\nHost: {host}:{port}\r\nUser-Agent: asusius-preflight\r\nConnection: close\r\n\r\n",
                entry.uri
            );
            stream.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
            return read_http_status(&mut stream).await;
        }

        let stream = connect_happy_eyeballs(&host, port).await?;

        if entry.scheme == "https" {
            send_https_head(stream, &host, path, tls_config).await
        } else {
            let mut plain = stream;
            let req = format!(
                "HEAD {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: asusius-preflight\r\nConnection: close\r\n\r\n"
            );
            plain
                .write_all(req.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
            read_http_status(&mut plain).await
        }
    })
    .await;

    let latency_ms = t0.elapsed().as_millis() as u64;
    match res {
        Ok(Ok(status)) => RepoProbeResult {
            origin_url: entry.uri.clone(),
            host: entry.host.clone(),
            reachable: status < 500,
            status_code: Some(status),
            latency_ms,
            error: if status >= 500 {
                Some(format!("HTTP {status}"))
            } else {
                None
            },
            skipped: false,
        },
        Ok(Err(err)) => RepoProbeResult {
            origin_url: entry.uri.clone(),
            host: entry.host.clone(),
            reachable: false,
            status_code: None,
            latency_ms,
            error: Some(err),
            skipped: false,
        },
        Err(_) => RepoProbeResult {
            origin_url: entry.uri.clone(),
            host: entry.host.clone(),
            reachable: false,
            status_code: None,
            latency_ms,
            error: Some(format!("Timed out after {}s", probe_timeout.as_secs())),
            skipped: false,
        },
    }
}

async fn read_http_connect_status(stream: &mut TcpStream) -> Result<u16, String> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while buf.len() < 4096 {
        let n = stream.read(&mut byte).await.map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") || buf.ends_with(b"\n\n") {
            break;
        }
    }
    parse_http_status_bytes(&buf)
}

async fn read_http_status<S: AsyncReadExt + Unpin>(stream: &mut S) -> Result<u16, String> {
    let mut buf = [0u8; 512];
    let n = stream.read(&mut buf).await.map_err(|e| e.to_string())?;
    parse_http_status_bytes(&buf[..n])
}

fn parse_http_status_bytes(buf: &[u8]) -> Result<u16, String> {
    if buf.is_empty() {
        return Err("empty HTTP response".into());
    }
    let head = std::str::from_utf8(buf).map_err(|_| "non-UTF8 status line".to_string())?;
    let first_line = head
        .lines()
        .next()
        .ok_or_else(|| "missing status line".to_string())?;
    let mut parts = first_line.split_whitespace();
    let _proto = parts.next();
    let code_str = parts
        .next()
        .ok_or_else(|| format!("bad HTTP status line: {first_line}"))?;
    code_str
        .parse::<u16>()
        .map_err(|_| format!("invalid status code: {code_str}"))
}
