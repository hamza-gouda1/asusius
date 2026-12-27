// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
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
    https_direct: bool,
    no_proxy: Vec<String>,
    host_overrides: BTreeMap<(String, String), Option<String>>,
}

fn strip_ipv6_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

fn format_host_header(host: &str, scheme: &str, port: u16) -> String {
    let is_default = (scheme == "http" && port == 80) || (scheme == "https" && port == 443);
    if is_default {
        host.to_string()
    } else {
        format!("{host}:{port}")
    }
}

fn split_no_proxy_entry(raw: &str) -> Option<String> {
    let t = raw.trim().to_ascii_lowercase();
    if t.is_empty() {
        return None;
    }
    if t == "*" {
        return Some("*".into());
    }
    // Strip optional :port (handling bracketed IPv6 like [::1]:8080)
    let without_port = if let Some(rest) = t.strip_prefix('[') {
        if let Some((ip, _after)) = rest.split_once(']') {
            ip.to_string()
        } else {
            strip_ipv6_brackets(&t).to_string()
        }
    } else if t.matches(':').count() == 1 {
        t.split_once(':').map(|(h, _)| h).unwrap_or(&t).to_string()
    } else {
        t
    };
    (!without_port.is_empty()).then_some(without_port)
}

fn host_matches_no_proxy(host: &str, no_proxy: &[String]) -> bool {
    let h = strip_ipv6_brackets(host).to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    for rule in no_proxy {
        if rule == "*" {
            return true;
        }
        let r = rule.as_str();
        if let Some(suffix) = r.strip_prefix('.') {
            if !suffix.is_empty() && (h == suffix || h.ends_with(&format!(".{suffix}"))) {
                return true;
            }
        } else if h == r || h.ends_with(&format!(".{r}")) {
            return true;
        }
    }
    false
}

impl ProxyConfig {
    pub fn from_root_and_env(root: &Path) -> Self {
        Self::from_root_with_env(root, |k| env::var(k).ok())
    }

    pub fn from_root_with_env<F>(root: &Path, get_env: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let read_env = |lower: &str, upper: &str| {
            get_env(lower)
                .or_else(|| get_env(upper))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let no_proxy = read_env("no_proxy", "NO_PROXY")
            .map(|raw| raw.split(',').filter_map(split_no_proxy_entry).collect())
            .unwrap_or_default();
        let mut cfg = Self {
            http_proxy: read_env("http_proxy", "HTTP_PROXY"),
            https_proxy: read_env("https_proxy", "HTTPS_PROXY"),
            https_direct: false,
            no_proxy,
            host_overrides: BTreeMap::new(),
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
            "https" => {
                if self.https_direct {
                    None
                } else {
                    self.https_proxy.as_deref().or(self.http_proxy.as_deref())
                }
            }
            "http" => self.http_proxy.as_deref(),
            _ => None,
        }
    }

    pub fn for_entry(&self, scheme: &str, host: &str) -> Option<&str> {
        let scheme_low = scheme.to_ascii_lowercase();
        let host_low = host.trim().to_ascii_lowercase();
        let host_unbr = strip_ipv6_brackets(&host_low).to_string();
        if let Some(override_val) = self
            .host_overrides
            .get(&(scheme_low.clone(), host_low.clone()))
            .or_else(|| self.host_overrides.get(&(scheme_low.clone(), host_unbr)))
        {
            return override_val.as_deref();
        }
        if host_matches_no_proxy(&host_low, &self.no_proxy) {
            return None;
        }
        self.for_scheme(&scheme_low)
    }
}

fn parse_apt_proxy_directive(line: &str, scheme: &str) -> Option<(Option<String>, String)> {
    let key = format!("Acquire::{scheme}::Proxy");
    let lower = line.to_ascii_lowercase();
    let key_low = key.to_ascii_lowercase();
    let idx = lower.find(&key_low)?;
    let rest = &line[idx + key.len()..];
    let (host_opt, after_key) = if let Some(after_colons) = rest.strip_prefix("::") {
        let end = after_colons.find(|c: char| c.is_whitespace() || c == '"')?;
        let host = after_colons[..end].trim().to_ascii_lowercase();
        if host.is_empty() {
            return None;
        }
        (Some(host), &after_colons[end..])
    } else if rest.starts_with(|c: char| c.is_whitespace() || c == '"') {
        (None, rest)
    } else {
        return None;
    };
    let first_q = after_key.find('"')?;
    let after = &after_key[first_q + 1..];
    let second_q = after.find('"')?;
    Some((host_opt, after[..second_q].trim().to_string()))
}

fn parse_apt_proxy_text(text: &str, cfg: &mut ProxyConfig) {
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("//") || t.starts_with('#') {
            continue;
        }
        for scheme in ["http", "https"] {
            if let Some((host_opt, val)) = parse_apt_proxy_directive(t, scheme) {
                let is_direct = val.is_empty()
                    || val.eq_ignore_ascii_case("DIRECT")
                    || val.eq_ignore_ascii_case("false");
                if let Some(host) = host_opt {
                    let norm_host = strip_ipv6_brackets(&host).to_string();
                    let entry = (!is_direct).then_some(val);
                    cfg.host_overrides
                        .insert((scheme.to_string(), host), entry.clone());
                    cfg.host_overrides
                        .insert((scheme.to_string(), norm_host), entry);
                } else if scheme == "https" {
                    if is_direct {
                        cfg.https_proxy = None;
                        cfg.https_direct = true;
                    } else {
                        cfg.https_proxy = Some(val);
                        cfg.https_direct = false;
                    }
                } else if is_direct {
                    cfg.http_proxy = None;
                } else {
                    cfg.http_proxy = Some(val);
                }
            }
        }
    }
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
            let Some(host) = url.host_str().map(|h| h.to_ascii_lowercase()) else {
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
    let scheme = url.scheme().to_ascii_lowercase();
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let port_part = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = url.path().trim_end_matches('/');
    format!("{scheme}://{host}{port_part}{path}")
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
    let mut enabled = true;
    let mut has_types = false;
    let mut has_deb_type = false;
    let mut uris: Vec<String> = Vec::new();
    let mut cur_field: Option<&str> = None;

    let flush = |out: &mut Vec<String>,
                 enabled: &mut bool,
                 has_types: &mut bool,
                 has_deb_type: &mut bool,
                 uris: &mut Vec<String>,
                 cur_field: &mut Option<&str>| {
        if *enabled && (!*has_types || *has_deb_type) {
            out.append(uris);
        } else {
            uris.clear();
        }
        *enabled = true;
        *has_types = false;
        *has_deb_type = false;
        *cur_field = None;
    };

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush(
                &mut out,
                &mut enabled,
                &mut has_types,
                &mut has_deb_type,
                &mut uris,
                &mut cur_field,
            );
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            match cur_field {
                Some("uris") => uris.extend(trimmed.split_whitespace().map(ToString::to_string)),
                Some("types") => {
                    has_types = true;
                    if trimmed
                        .split_whitespace()
                        .any(|t| t.eq_ignore_ascii_case("deb"))
                    {
                        has_deb_type = true;
                    }
                }
                _ => {}
            }
            continue;
        }
        cur_field = None;
        if let Some((k, v)) = trimmed.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if kl == "enabled" {
                if matches!(val.to_ascii_lowercase().as_str(), "no" | "false" | "0") {
                    enabled = false;
                } else if matches!(val.to_ascii_lowercase().as_str(), "yes" | "true" | "1") {
                    enabled = true;
                }
            } else if kl == "uris" {
                cur_field = Some("uris");
                uris.extend(val.split_whitespace().map(ToString::to_string));
            } else if kl == "types" {
                cur_field = Some("types");
                has_types = true;
                if val
                    .split_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("deb"))
                {
                    has_deb_type = true;
                }
            }
        }
    }
    flush(
        &mut out,
        &mut enabled,
        &mut has_types,
        &mut has_deb_type,
        &mut uris,
        &mut cur_field,
    );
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
        let pxy = proxy
            .for_entry(&entry.scheme, &entry.host)
            .map(ToString::to_string);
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
    let clean_host = strip_ipv6_brackets(host);
    let resolved: Vec<SocketAddr> = lookup_host((clean_host, port))
        .await
        .map_err(|e| format!("DNS lookup failed: {e}"))?
        .collect();
    connect_happy_eyeballs_addrs(resolved).await
}

async fn send_https_head(
    stream: TcpStream,
    host: &str,
    port: u16,
    path: &str,
    tls_config: Arc<rustls::ClientConfig>,
) -> Result<u16, String> {
    let clean_host = strip_ipv6_brackets(host);
    let server_name = ServerName::try_from(clean_host.to_string())
        .map_err(|_| format!("invalid TLS host {host:?}"))?;
    let connector = TlsConnector::from(tls_config);
    let mut tls_stream = connector
        .connect(server_name, stream)
        .await
        .map_err(|e| format!("TLS handshake failed: {e}"))?;
    let host_hdr = format_host_header(host, "https", port);
    let req = format!(
        "HEAD {path} HTTP/1.1\r\nHost: {host_hdr}\r\nUser-Agent: asusius-preflight\r\nConnection: close\r\n\r\n"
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
                return send_https_head(stream, &host, port, path, tls_config).await;
            }
            let host_hdr = format_host_header(&host, "http", port);
            let req = format!(
                "HEAD {} HTTP/1.1\r\nHost: {host_hdr}\r\nUser-Agent: asusius-preflight\r\nConnection: close\r\n\r\n",
                entry.uri
            );
            stream.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
            return read_http_status(&mut stream).await;
        }

        let stream = connect_happy_eyeballs(&host, port).await?;

        if entry.scheme == "https" {
            send_https_head(stream, &host, port, path, tls_config).await
        } else {
            let mut plain = stream;
            let host_hdr = format_host_header(&host, "http", port);
            let req = format!(
                "HEAD {path} HTTP/1.1\r\nHost: {host_hdr}\r\nUser-Agent: asusius-preflight\r\nConnection: close\r\n\r\n"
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
