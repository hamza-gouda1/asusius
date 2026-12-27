// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use asusius_core::models::AdvisoryKind;
use asusius_sys::apt_preflight::{
    connect_happy_eyeballs_addrs, discover_apt_origins, interleave_addrs, parse_deb822_sources,
    parse_legacy_list, probe_origins, ProxyConfig, DEFAULT_PREFLIGHT_TIMEOUT,
};
use asusius_sys::changelog::{build_changelog_entry, is_valid_package_name};
use asusius_sys::snapd::{
    parse_refresh_items, snapd_error, SnapdClient, SNAPD_INTERACTIVE_TIMEOUT, SNAPD_READ_TIMEOUT,
};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixListener};

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

#[test]
fn apt_parsers_handle_legacy_deb822_disabled_and_cdrom() {
    let legacy = r#"
# comment
deb http://archive.ubuntu.com/ubuntu noble main restricted
deb [arch=amd64 signed-by=/etc/apt/k.gpg] https://repo.protonvpn.com/debian stable main
deb cdrom:[Ubuntu 24.04]/ noble main
deb file:/var/local-repo ./
"#;
    let parsed = parse_legacy_list(legacy);
    assert_eq!(parsed.len(), 4);

    let deb822 = r#"
Types: deb
URIs: http://security.ubuntu.com/ubuntu/
      https://mirrors.example.org/ubuntu
Suites: noble-security
Components: main

Types: deb
Enabled: no
URIs: https://disabled.example.invalid/apt
Suites: noble
"#;
    let d822 = parse_deb822_sources(deb822);
    assert_eq!(
        d822,
        vec![
            "http://security.ubuntu.com/ubuntu/",
            "https://mirrors.example.org/ubuntu"
        ]
    );

    let dir = tempdir().unwrap();
    mk(dir.path(), "etc/apt/sources.list", legacy);
    mk(dir.path(), "etc/apt/sources.list.d/ubuntu.sources", deb822);
    let origins = discover_apt_origins(dir.path());
    let urls: Vec<&str> = origins.iter().map(|o| o.uri.as_str()).collect();
    assert!(urls.contains(&"http://archive.ubuntu.com/ubuntu"));
    assert!(urls.contains(&"https://repo.protonvpn.com/debian"));
    assert!(urls.contains(&"http://security.ubuntu.com/ubuntu"));
    assert!(!urls
        .iter()
        .any(|u| u.contains("cdrom") || u.contains("disabled") || u.starts_with("file:")));
}

#[test]
fn apt_proxy_config_reads_apt_conf_d() {
    let dir = tempdir().unwrap();
    mk(
        dir.path(),
        "etc/apt/apt.conf.d/99proxy",
        "Acquire::http::Proxy \"http://127.0.0.1:3142\";\nAcquire::https::Proxy \"DIRECT\";\n",
    );
    let cfg = ProxyConfig::from_root_and_env(dir.path());
    assert_eq!(cfg.http_proxy.as_deref(), Some("http://127.0.0.1:3142"));
    assert_eq!(cfg.for_scheme("http"), Some("http://127.0.0.1:3142"));
}

#[tokio::test]
async fn apt_preflight_isolates_hung_server_within_timeout_without_delaying_healthy_repo() {
    let healthy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let healthy_addr = healthy.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = healthy.accept().await {
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        }
    });

    // Tarpit server: accepts TCP connection, never sends bytes.
    let hung = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hung_addr = hung.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((sock, _)) = hung.accept().await {
            held.push(sock);
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });

    let dir = tempdir().unwrap();
    mk(
        dir.path(),
        "etc/apt/sources.list",
        &format!(
            "deb http://{healthy_addr}/ubuntu noble main\ndeb http://{hung_addr}/debian stable main\n"
        ),
    );
    let origins = discover_apt_origins(dir.path());
    assert_eq!(origins.len(), 2);

    let t0 = Instant::now();
    let results = probe_origins(
        &origins,
        &ProxyConfig::default(),
        Duration::from_millis(350),
    )
    .await;
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "preflight took too long: {elapsed:?}"
    );

    let ok_res = results
        .iter()
        .find(|r| r.origin_url.contains(&healthy_addr.to_string()))
        .unwrap();
    assert!(ok_res.reachable);
    assert_eq!(ok_res.status_code, Some(200));

    let dead_res = results
        .iter()
        .find(|r| r.origin_url.contains(&hung_addr.to_string()))
        .unwrap();
    assert!(!dead_res.reachable);
    assert!(dead_res
        .error
        .as_deref()
        .unwrap_or("")
        .contains("Timed out"));
}

#[test]
fn interleave_addrs_balances_ipv6_and_ipv4() {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    let v4_a = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(104, 26, 4, 35)), 443);
    let v4_b = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(104, 26, 5, 35)), 443);
    let v6_a = SocketAddr::new(
        IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x20, 0, 0, 0, 0x681a, 0x423)),
        443,
    );
    let mixed = interleave_addrs(vec![v4_a, v4_b, v6_a]);
    assert_eq!(mixed, vec![v6_a, v4_a, v4_b]);

    let v4_only = interleave_addrs(vec![v4_a, v4_b]);
    assert_eq!(v4_only, vec![v4_a, v4_b]);

    let v6_only = interleave_addrs(vec![v6_a]);
    assert_eq!(v6_only, vec![v6_a]);
    assert_eq!(DEFAULT_PREFLIGHT_TIMEOUT, Duration::from_secs(5));
}

#[tokio::test]
async fn happy_eyeballs_races_past_unreachable_address_to_healthy_listener() {
    let healthy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let healthy_addr = healthy.local_addr().unwrap();
    let accept_task = tokio::spawn(async move { healthy.accept().await.is_ok() });

    // Grab an unused local port and drop its listener so the IPv6/IPv4 address refuses/fails first.
    let dead = TcpListener::bind("[::1]:0").await.ok();
    let addrs = if let Some(dl) = dead {
        let dead_addr = dl.local_addr().unwrap();
        drop(dl);
        vec![dead_addr, healthy_addr]
    } else {
        let dead4 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead4_addr = dead4.local_addr().unwrap();
        drop(dead4);
        vec![dead4_addr, healthy_addr]
    };

    let stream = connect_happy_eyeballs_addrs(addrs)
        .await
        .expect("happy eyeballs should fall back to healthy listener");
    assert_eq!(stream.peer_addr().unwrap(), healthy_addr);
    assert!(accept_task.await.unwrap());
}

#[test]
fn snapd_default_timeouts_match_30s_read_and_180s_interactive() {
    assert_eq!(SNAPD_READ_TIMEOUT, Duration::from_secs(30));
    assert_eq!(SNAPD_INTERACTIVE_TIMEOUT, Duration::from_secs(180));
    let client = SnapdClient::default();
    assert_eq!(client.effective_timeout(false), Duration::from_secs(30));
    assert_eq!(client.effective_timeout(true), Duration::from_secs(180));
}

#[tokio::test]
async fn snapd_client_distinguishes_read_vs_interactive_timeout_and_headers() {
    let dir = tempdir().unwrap();
    let sock_path = dir.path().join("snapd.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let seen_headers = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let seen_clone = Arc::clone(&seen_headers);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let seen = Arc::clone(&seen_clone);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                seen.lock().await.push(req.clone());

                if req.starts_with("POST /v2/snaps") {
                    // Simulate polkit auth prompt delay (220ms > 100ms read timeout, < 600ms interactive timeout)
                    tokio::time::sleep(Duration::from_millis(220)).await;
                    let body = r#"{"type":"async","status-code":202,"change":"42"}"#;
                    let resp = format!(
                        "HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else if req.starts_with("GET /v2/snaps") {
                    let body = r#"{"type":"sync","result":[{"name":"firefox","version":"132.0","revision":"5100"}]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else if req.starts_with("GET /v2/find?select=refresh") {
                    let body = r#"{"type":"sync","result":[{"name":"firefox","version":"133.0","revision":"5200","type":"app","download-size":104857600}]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else {
                    let body = r#"{"type":"sync","result":{}}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    let client = SnapdClient::new(&sock_path)
        .with_timeouts(Duration::from_millis(100), Duration::from_millis(600));

    let rep = client.check().await;
    assert!(rep.available);
    assert!(rep.error.is_empty());
    assert_eq!(rep.items.len(), 1);
    assert_eq!(rep.items[0].id, "snap:firefox");
    assert_eq!(rep.items[0].current.as_deref(), Some("132.0"));
    assert_eq!(rep.items[0].available.as_deref(), Some("133.0"));

    // Interactive write succeeds across 220ms polkit delay because it uses interactive_timeout (600ms)
    let change = client.start_refresh(&["firefox".into()]).await.unwrap();
    assert_eq!(change, "42");

    // Verify X-Allow-Interaction header is sent ONLY on interactive calls
    let reqs = seen_headers.lock().await;
    let get_req = reqs
        .iter()
        .find(|r| r.starts_with("GET /v2/snaps"))
        .unwrap();
    assert!(!get_req.contains("X-Allow-Interaction"));
    let post_req = reqs
        .iter()
        .find(|r| r.starts_with("POST /v2/snaps"))
        .unwrap();
    assert!(post_req.contains("X-Allow-Interaction: true"));

    assert!(
        snapd_error(&serde_json::json!({"type":"error","result":{"message":"denied"}})).is_some()
    );
    assert!(parse_refresh_items(&[], &[]).is_empty());
}

#[test]
fn changelog_strips_ansi_validates_pkg_names_and_extracts_cves() {
    assert!(is_valid_package_name("linux-image-6.8.0-generic"));
    assert!(is_valid_package_name("libssl3t64:amd64"));
    assert!(!is_valid_package_name("-rf"));
    assert!(!is_valid_package_name("pkg;rm"));

    let raw = "\x1b[33mopenssl (3.0.13-0ubuntu3.4) noble-security; urgency=high\x1b[0m\n\n  * SECURITY UPDATE: fix heap overflow (CVE-2026-10001, USN-7001-1)\n";
    let entry = build_changelog_entry(
        "openssl",
        "apt",
        Some("3.0.13-0ubuntu3.3"),
        Some("3.0.13-0ubuntu3.4"),
        raw,
        1700000000,
    );
    assert!(!entry.summary.contains('\x1b'));
    assert_eq!(entry.advisories.len(), 2);
    assert_eq!(entry.advisories[0].kind, AdvisoryKind::Cve);
    assert_eq!(entry.advisories[1].kind, AdvisoryKind::Usn);
}

#[test]
fn deb822_edge_cases_types_deb_src_multiline_uris_crlf_and_dedup() {
    let deb822 = concat!(
        "# leading comment\r\n",
        "Types: deb-src\r\n",
        "URIs: https://src-only.example.invalid/ubuntu\r\n",
        "Suites: noble\r\n",
        "   \r\n",
        "Types: deb deb-src\r\n",
        "# inline comment\r\n",
        "URIs:\r\n",
        "  http://MIRROR.EXAMPLE:80/ubuntu/\r\n",
        "  https://second.example:8443/debian/\r\n",
        "Suites: noble\r\n",
        "\r\n",
        "Types: deb\r\n",
        "Enabled: 0\r\n",
        "URIs: https://zero-disabled.example.invalid/apt\r\n",
        "\r\n",
        "Types: deb\r\n",
        "Enabled: NO\r\n",
        "URIs: https://upper-disabled.example.invalid/apt\r\n",
        "\r\n",
        "Types:\r\n",
        "  deb-src\r\n",
        "URIs: https://folded-src-only.example.invalid/apt\r\n",
    );
    let parsed = parse_deb822_sources(deb822);
    assert_eq!(
        parsed,
        vec![
            "http://MIRROR.EXAMPLE:80/ubuntu/",
            "https://second.example:8443/debian/",
        ]
    );

    let dir = tempdir().unwrap();
    mk(
        dir.path(),
        "etc/apt/sources.list",
        "\
deb http://mirror.example/ubuntu noble main\n\
deb http://user:pass@mirror.example:80/ubuntu/ noble universe\n\
deb http:// malformed\n\
deb https://:443/bad noble main\n\
deb ftp://ftp.example.org/debian stable main\n\
deb copy:/var/local/copy ./\n\
deb file:///var/local/repo ./\n\
deb cdrom:[Ubuntu 24.04]/ noble main\n\
",
    );
    mk(dir.path(), "etc/apt/sources.list.d/test.sources", deb822);
    let origins = discover_apt_origins(dir.path());
    let urls: Vec<&str> = origins.iter().map(|o| o.uri.as_str()).collect();
    assert_eq!(
        urls,
        vec![
            "http://mirror.example/ubuntu",
            "https://second.example:8443/debian",
        ]
    );

    // Local-only repos produce zero network origins and zero preflight failures
    let local_dir = tempdir().unwrap();
    mk(
        local_dir.path(),
        "etc/apt/sources.list",
        "deb file:///var/local/repo ./\ndeb cdrom:[Ubuntu 24.04]/ noble main\n",
    );
    assert!(discover_apt_origins(local_dir.path()).is_empty());
}

#[test]
fn apt_proxy_config_env_direct_per_host_and_no_proxy_overrides() {
    let dir = tempdir().unwrap();
    mk(
        dir.path(),
        "etc/apt/apt.conf.d/50proxy",
        "Acquire::https::Proxy \"DIRECT\";\n\
         Acquire::http::Proxy::internal.local \"DIRECT\";\n\
         Acquire::http::Proxy::special.example \"http://127.0.0.1:9999\";\n",
    );

    let cfg = ProxyConfig::from_root_with_env(dir.path(), |k| match k {
        "HTTP_PROXY" => Some("http://env-proxy:3128".into()),
        "HTTPS_PROXY" => Some("http://env-https:3128".into()),
        "NO_PROXY" => Some("localhost, .corp.example, [::1]:8080".into()),
        _ => None,
    });

    // Global https DIRECT must NOT fall back to http_proxy
    assert_eq!(cfg.for_scheme("https"), None);
    assert_eq!(cfg.for_entry("https", "archive.ubuntu.com"), None);
    // Global http keeps env proxy because per-host DIRECT must not clobber it
    assert_eq!(
        cfg.for_entry("http", "archive.ubuntu.com"),
        Some("http://env-proxy:3128")
    );
    // Per-host overrides
    assert_eq!(cfg.for_entry("http", "internal.local"), None);
    assert_eq!(
        cfg.for_entry("http", "special.example"),
        Some("http://127.0.0.1:9999")
    );
    // NO_PROXY exact, suffix, and bracketed IPv6:port rules
    assert_eq!(cfg.for_entry("http", "localhost"), None);
    assert_eq!(cfg.for_entry("http", "apt.corp.example"), None);
    assert_eq!(
        cfg.for_entry("http", "notcorp.example"),
        Some("http://env-proxy:3128")
    );
    assert_eq!(cfg.for_entry("http", "[::1]"), None);

    // apt.conf overrides env proxy
    mk(
        dir.path(),
        "etc/apt/apt.conf",
        "Acquire::http::Proxy \"http://conf-proxy:8080\";\n",
    );
    let cfg2 = ProxyConfig::from_root_with_env(dir.path(), |k| match k {
        "http_proxy" => Some("http://env-proxy:3128".into()),
        _ => None,
    });
    assert_eq!(cfg2.for_scheme("http"), Some("http://conf-proxy:8080"));
}

#[tokio::test]
async fn apt_preflight_supports_non_standard_port_ipv6_and_http_proxy() {
    let seen_req = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let seen_c = Arc::clone(&seen_req);
    let srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = srv.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = srv.accept().await {
            let seen = Arc::clone(&seen_c);
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                seen.lock()
                    .await
                    .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            });
        }
    });

    let dir = tempdir().unwrap();
    mk(
        dir.path(),
        "etc/apt/sources.list",
        &format!("deb http://{addr}/ubuntu noble main\n"),
    );
    let origins = discover_apt_origins(dir.path());
    assert_eq!(origins.len(), 1);
    let res = probe_origins(&origins, &ProxyConfig::default(), Duration::from_secs(2)).await;
    assert!(res[0].reachable);
    let reqs = seen_req.lock().await;
    assert!(
        reqs[0]
            .to_ascii_lowercase()
            .contains(&format!("host: 127.0.0.1:{}", addr.port())),
        "expected Host header with non-standard port, got: {}",
        reqs[0]
    );

    // Probe through a local HTTP proxy listener
    let proxy_seen = Arc::new(tokio::sync::Mutex::new(String::new()));
    let p_seen_c = Arc::clone(&proxy_seen);
    let proxy_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_srv.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = proxy_srv.accept().await {
            let mut buf = [0u8; 1024];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            *p_seen_c.lock().await = String::from_utf8_lossy(&buf[..n]).into_owned();
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        }
    });
    let proxy_cfg = ProxyConfig::from_root_with_env(dir.path(), |k| {
        if k == "http_proxy" {
            Some(format!("http://{proxy_addr}"))
        } else {
            None
        }
    });
    let proxied = probe_origins(&origins, &proxy_cfg, Duration::from_secs(2)).await;
    assert!(proxied[0].reachable);
    assert!(proxy_seen
        .lock()
        .await
        .starts_with(&format!("HEAD http://{addr}/ubuntu")));

    // IPv6 loopback probe when IPv6 loopback is available on the host
    if let Ok(v6_srv) = TcpListener::bind("[::1]:0").await {
        let v6_addr = v6_srv.local_addr().unwrap();
        let v6_seen = Arc::new(tokio::sync::Mutex::new(String::new()));
        let v6_seen_c = Arc::clone(&v6_seen);
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = v6_srv.accept().await {
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                *v6_seen_c.lock().await = String::from_utf8_lossy(&buf[..n]).into_owned();
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });
        let v6_dir = tempdir().unwrap();
        mk(
            v6_dir.path(),
            "etc/apt/sources.list",
            &format!("deb http://[::1]:{}/debian stable main\n", v6_addr.port()),
        );
        let v6_origins = discover_apt_origins(v6_dir.path());
        assert_eq!(v6_origins.len(), 1);
        let v6_res =
            probe_origins(&v6_origins, &ProxyConfig::default(), Duration::from_secs(2)).await;
        assert!(v6_res[0].reachable, "IPv6 probe failed: {:?}", v6_res[0]);
        assert!(v6_seen
            .lock()
            .await
            .to_ascii_lowercase()
            .contains(&format!("host: [::1]:{}", v6_addr.port())));
    }
}
