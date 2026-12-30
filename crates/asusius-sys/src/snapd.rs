// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use asusius_core::models::{SourceResult, UpdateItem};
use asusius_core::{AsusiusError, Result};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::timeout;

pub const DEFAULT_SNAPD_SOCKET: &str = "/run/snapd.socket";
pub const SNAPD_READ_TIMEOUT: Duration = Duration::from_secs(30);
pub const SNAPD_INTERACTIVE_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone)]
pub struct SnapdClient {
    socket_path: std::path::PathBuf,
    read_timeout: Duration,
    interactive_timeout: Duration,
}

impl Default for SnapdClient {
    fn default() -> Self {
        Self::new(DEFAULT_SNAPD_SOCKET)
    }
}

impl SnapdClient {
    pub fn new(socket_path: impl AsRef<Path>) -> Self {
        Self {
            socket_path: socket_path.as_ref().to_path_buf(),
            read_timeout: SNAPD_READ_TIMEOUT,
            interactive_timeout: SNAPD_INTERACTIVE_TIMEOUT,
        }
    }

    pub fn with_timeouts(mut self, read_timeout: Duration, interactive_timeout: Duration) -> Self {
        self.read_timeout = read_timeout;
        self.interactive_timeout = interactive_timeout;
        self
    }

    pub fn effective_timeout(&self, interactive: bool) -> Duration {
        if interactive {
            self.interactive_timeout
        } else {
            self.read_timeout
        }
    }

    pub async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        interactive: bool,
    ) -> Result<Value> {
        let dur = self.effective_timeout(interactive);
        let body_bytes = body
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|e| AsusiusError::Validation(format!("snapd JSON encode: {e}")))?;

        timeout(dur, async {
            let mut stream = UnixStream::connect(&self.socket_path).await.map_err(|e| {
                AsusiusError::BackendUnavailable(format!("snapd connect failed: {e}"))
            })?;
            let mut req =
                format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
            if interactive {
                req.push_str("X-Allow-Interaction: true\r\n");
            }
            if let Some(ref payload) = body_bytes {
                req.push_str("Content-Type: application/json\r\n");
                req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
            }
            req.push_str("\r\n");
            stream.write_all(req.as_bytes()).await?;
            if let Some(ref payload) = body_bytes {
                stream.write_all(payload).await?;
            }
            stream.flush().await?;

            let mut raw = Vec::new();
            const MAX_SNAPD_BYTES: u64 = 16 * 1024 * 1024;
            stream.take(MAX_SNAPD_BYTES).read_to_end(&mut raw).await?;
            parse_http_json_response(&raw)
        })
        .await
        .map_err(|_| {
            AsusiusError::Backend(format!(
                "snapd {method} {path} timed out after {}s",
                dur.as_secs()
            ))
        })?
    }

    pub async fn check(&self) -> SourceResult {
        if !self.socket_path.exists() {
            return SourceResult {
                source: "snap".into(),
                available: false,
                reason: "snapd is not installed or not running".into(),
                error: String::new(),
                items: Vec::new(),
                info: BTreeMap::new(),
                duration_s: 0.0,
            };
        }
        let installed = match self.request("GET", "/v2/snaps", None, false).await {
            Ok(v) => v,
            Err(e) => {
                return SourceResult {
                    source: "snap".into(),
                    available: true,
                    reason: String::new(),
                    error: format!("snapd: {e}"),
                    items: Vec::new(),
                    info: BTreeMap::new(),
                    duration_s: 0.0,
                }
            }
        };
        let refresh = match self
            .request("GET", "/v2/find?select=refresh", None, false)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                return SourceResult {
                    source: "snap".into(),
                    available: true,
                    reason: String::new(),
                    error: format!("snapd: {e}"),
                    items: Vec::new(),
                    info: BTreeMap::new(),
                    duration_s: 0.0,
                }
            }
        };
        let inst_list = installed
            .get("result")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let ref_list = refresh
            .get("result")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut info = BTreeMap::new();
        info.insert("method".into(), Value::String("snapd REST".into()));
        SourceResult {
            source: "snap".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items: parse_refresh_items(&inst_list, &ref_list),
            info,
            duration_s: 0.0,
        }
    }

    pub async fn start_refresh(&self, names: &[String]) -> Result<String> {
        let mut body = serde_json::json!({"action": "refresh"});
        if !names.is_empty() {
            body["snaps"] = Value::Array(names.iter().cloned().map(Value::String).collect());
        }
        let doc = self.request("POST", "/v2/snaps", Some(&body), true).await?;
        if let Some(err) = snapd_error(&doc) {
            return Err(AsusiusError::Backend(err));
        }
        Ok(doc
            .get("change")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string())
    }

    pub async fn abort_change(&self, change_id: &str) -> Result<Value> {
        validate_snapd_change_id(change_id)?;
        let body = serde_json::json!({"action": "abort"});
        let path = format!("/v2/changes/{change_id}");
        self.request("POST", &path, Some(&body), true).await
    }

    pub async fn get_change(&self, change_id: &str) -> Result<Value> {
        validate_snapd_change_id(change_id)?;
        let path = format!("/v2/changes/{change_id}");
        self.request("GET", &path, None, false).await
    }

    pub async fn wait_change<F>(
        &self,
        change_id: &str,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        mut on_progress: F,
    ) -> Result<()>
    where
        F: FnMut(f64, &str),
    {
        use std::sync::atomic::Ordering;
        if change_id.is_empty() {
            return Ok(());
        }
        for _ in 0..720 {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                let _ = self.abort_change(change_id).await;
                return Err(AsusiusError::Backend("snap refresh cancelled".into()));
            }
            let doc = self.get_change(change_id).await?;
            if let Some(err) = snapd_error(&doc) {
                return Err(AsusiusError::Backend(err));
            }
            let res = doc.get("result");
            let ready = res
                .and_then(|r| r.get("ready"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let status = res
                .and_then(|r| r.get("status"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let tasks = res
                .and_then(|r| r.get("tasks"))
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let mut done_sum = 0.0_f64;
            let mut total_sum = 0.0_f64;
            let mut summary = String::new();
            for t in &tasks {
                let p = t.get("progress");
                let d = p
                    .and_then(|x| x.get("done"))
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0);
                let tot = p
                    .and_then(|x| x.get("total"))
                    .and_then(|x| x.as_f64())
                    .unwrap_or(1.0);
                done_sum += d;
                total_sum += tot.max(1.0);
                if summary.is_empty() && t.get("status").and_then(|x| x.as_str()) == Some("Doing") {
                    summary = t
                        .get("summary")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                }
            }
            let frac = if total_sum > 0.0 {
                (done_sum / total_sum).clamp(0.0, 1.0)
            } else if ready {
                1.0
            } else {
                0.0
            };
            on_progress(frac, &summary);
            if ready {
                if let Some(err_msg) = res.and_then(|r| r.get("err")).and_then(|v| v.as_str()) {
                    return Err(AsusiusError::Backend(err_msg.to_string()));
                }
                if matches!(status, "Error" | "Abort" | "Hold") {
                    return Err(AsusiusError::Backend(format!("snapd change {status}")));
                }
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err(AsusiusError::Backend("snapd refresh timed out".into()))
    }
}

pub fn snapd_error(doc: &Value) -> Option<String> {
    if doc.get("type").and_then(|v| v.as_str()) == Some("error") {
        let res = doc.get("result");
        return res
            .and_then(|r| r.get("message").or_else(|| r.get("kind")))
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .or_else(|| Some("snapd error".into()));
    }
    None
}

pub fn parse_refresh_items(installed: &[Value], refresh: &[Value]) -> Vec<UpdateItem> {
    let mut cur_map = std::collections::HashMap::new();
    for s in installed {
        if let Some(name) = s.get("name").and_then(|v| v.as_str()) {
            cur_map.insert(name.to_string(), s.clone());
        }
    }
    let mut items = Vec::new();
    for s in refresh {
        let name = s
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            continue;
        }
        let old = cur_map.get(&name);
        let stype = s.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let kind = match stype {
            "base" | "core" | "snapd" | "os" => "runtime",
            "kernel" => "kernel",
            _ => "app",
        };
        let mut extra = BTreeMap::new();
        if let Some(rev) = s.get("revision") {
            extra.insert(
                "revision".into(),
                Value::String(
                    rev.as_str()
                        .map(ToString::to_string)
                        .unwrap_or_else(|| rev.to_string()),
                ),
            );
        }
        items.push(UpdateItem {
            id: format!("snap:{name}"),
            source: "snap".into(),
            name,
            current: old
                .and_then(|o| o.get("version"))
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            available: s
                .get("version")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            size: s
                .get("download-size")
                .and_then(|v| v.as_u64())
                .filter(|&n| n > 0),
            security: false,
            description: s
                .get("summary")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            needs_reboot: matches!(stype, "kernel" | "gadget"),
            apply_method: "snapd".into(),
            kind: kind.into(),
            extra,
        });
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    items
}

fn parse_http_json_response(raw: &[u8]) -> Result<Value> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| AsusiusError::Backend("malformed HTTP response from snapd".into()))?;
    let head = std::str::from_utf8(&raw[..sep])
        .map_err(|_| AsusiusError::Backend("non-UTF8 snapd HTTP headers".into()))?;
    let body = &raw[sep + 4..];
    let is_chunked = head.lines().any(|l| {
        l.to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
    });
    let decoded = if is_chunked {
        decode_chunked(body)?
    } else {
        body.to_vec()
    };
    if decoded.is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_slice(&decoded)
        .map_err(|e| AsusiusError::Backend(format!("invalid snapd JSON: {e}")))
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let len_hex = std::str::from_utf8(&data[..pos])
            .ok()
            .and_then(|s| s.split(';').next())
            .map(str::trim)
            .ok_or_else(|| AsusiusError::Backend("invalid chunk header".into()))?;
        let chunk_len = usize::from_str_radix(len_hex, 16)
            .map_err(|_| AsusiusError::Backend("invalid chunk length".into()))?;
        data = &data[pos + 2..];
        if chunk_len == 0 {
            break;
        }
        if data.len() < chunk_len {
            return Err(AsusiusError::Backend("truncated chunked body".into()));
        }
        out.extend_from_slice(&data[..chunk_len]);
        data = if data.len() >= chunk_len + 2 {
            &data[chunk_len + 2..]
        } else {
            &[]
        };
    }
    Ok(out)
}

fn validate_snapd_change_id(change_id: &str) -> Result<()> {
    if change_id.is_empty()
        || !change_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(AsusiusError::Validation(format!(
            "invalid snapd change id: {change_id:?}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod change_id_tests {
    use super::validate_snapd_change_id;

    #[test]
    fn snapd_change_id_rejects_path_traversal_and_newlines() {
        assert!(validate_snapd_change_id("42").is_ok());
        assert!(validate_snapd_change_id("chg_abc-123").is_ok());
        assert!(validate_snapd_change_id("").is_err());
        assert!(validate_snapd_change_id("../snaps").is_err());
        assert!(validate_snapd_change_id("42\r\nHost: evil").is_err());
    }
}
