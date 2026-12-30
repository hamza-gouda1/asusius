// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener as StdUnixListener;
use std::path::Path;
use std::sync::Arc;

use asusius_core::config::{acquire_private_lock, prepare_private_dir};
use asusius_core::ipc::{
    IpcEvent, IpcEventKind, IpcOp, IpcRequest, IpcResponse, CLIENT_CHANNEL_CAP, MAX_CLIENT_LINE,
};
use asusius_core::{AsusiusError, Result};
use rustix::net::sockopt::socket_peercred;
use rustix::process::getuid;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, Mutex};

/// Acquire exclusive lock FIRST before unlinking stale socket, then create socket atomically 0600.
pub fn bind_locked_ipc_socket(
    runtime_dir: &Path,
    lock_path: &Path,
    sock_path: &Path,
) -> Result<(File, UnixListener)> {
    prepare_private_dir(runtime_dir)?;
    let Some(lock_file) = acquire_private_lock(lock_path)? else {
        return Err(AsusiusError::Io(format!(
            "another asusiusd instance holds {}",
            lock_path.display()
        )));
    };

    if sock_path.exists() {
        fs::remove_file(sock_path)?;
    }

    // Bind in an atomic 0700 staging directory, set 0600 BEFORE moving to sock_path,
    // avoiding both world-readable race windows and process-global umask mutations.
    let parent = sock_path
        .parent()
        .ok_or_else(|| AsusiusError::Io("ipc.sock path has no parent".into()))?;
    let staging_dir = parent.join(format!(".ipc-stage.{}", std::process::id()));
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    prepare_private_dir(&staging_dir)?;
    let stage_sock = staging_dir.join("s");
    let std_listener = StdUnixListener::bind(&stage_sock).map_err(|e| {
        let _ = fs::remove_dir_all(&staging_dir);
        AsusiusError::Io(format!("bind {} failed: {e}", sock_path.display()))
    })?;
    if let Err(e) = fs::set_permissions(&stage_sock, fs::Permissions::from_mode(0o600)) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(e.into());
    }
    if let Err(e) = fs::rename(&stage_sock, sock_path) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(e.into());
    }
    let _ = fs::remove_dir(&staging_dir);

    let meta = fs::symlink_metadata(sock_path)?;
    if (meta.permissions().mode() & 0o777) != 0o600 {
        return Err(AsusiusError::Io(
            "failed to enforce 0600 permissions on ipc.sock".into(),
        ));
    }

    std_listener.set_nonblocking(true)?;
    let listener = UnixListener::from_std(std_listener)?;
    Ok((lock_file, listener))
}

/// Verify caller UID via kernel SO_PEERCRED equals this process's real UID.
pub fn verify_peer_uid(stream: &UnixStream) -> bool {
    let Ok(cred) = socket_peercred(stream) else {
        return false;
    };
    cred.uid == getuid()
}

/// Read a single NDJSON line bounded strictly by `max_bytes` into a persistent buffer
/// so partial frames survive `tokio::select!` cancellation across interleaved events.
pub async fn read_bounded_line_into<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<Option<String>> {
    loop {
        let avail = reader.fill_buf().await?;
        if avail.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            let taken = std::mem::take(buf);
            let s = String::from_utf8(taken)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-utf8 frame"))?;
            return Ok(Some(s));
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            if buf.len() + pos > max_bytes {
                buf.clear();
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "IPC line exceeds limit",
                ));
            }
            buf.extend_from_slice(&avail[..pos]);
            reader.consume(pos + 1);
            let taken = std::mem::take(buf);
            let s = String::from_utf8(taken)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-utf8 frame"))?;
            return Ok(Some(s));
        }
        if buf.len() + avail.len() > max_bytes {
            buf.clear();
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "IPC line exceeds limit",
            ));
        }
        buf.extend_from_slice(avail);
        let n = avail.len();
        reader.consume(n);
    }
}

/// Read a single NDJSON line bounded strictly by `max_bytes` so clients cannot force OOM.
pub async fn read_bounded_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    max_bytes: usize,
) -> io::Result<Option<String>> {
    let mut buf = Vec::with_capacity(256);
    read_bounded_line_into(reader, &mut buf, max_bytes).await
}

#[derive(Clone, Default)]
pub struct SubscriberHub {
    subscribers: Arc<Mutex<Vec<mpsc::Sender<String>>>>,
}

impl SubscriberHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn subscribe(&self) -> mpsc::Receiver<String> {
        let (tx, rx) = mpsc::channel(CLIENT_CHANNEL_CAP);
        let mut guard = self.subscribers.lock().await;
        guard.retain(|existing| !existing.is_closed());
        if guard.len() >= 64 {
            let drop_n = guard.len() + 1 - 64;
            guard.drain(..drop_n);
        }
        guard.push(tx);
        if guard.capacity() > 16 && guard.len() * 4 < guard.capacity() {
            guard.shrink_to_fit();
        }
        rx
    }

    pub async fn active_count(&self) -> usize {
        let mut guard = self.subscribers.lock().await;
        guard.retain(|tx| !tx.is_closed());
        guard.len()
    }

    /// Fan out an event; slow readers whose 64-event queue overflows are evicted cleanly.
    pub async fn broadcast(&self, ev: &IpcEvent) {
        let Ok(line) = ev.to_ndjson() else { return };
        let mut guard = self.subscribers.lock().await;
        guard.retain(|tx| match tx.try_send(line.clone()) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => false,
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        });
    }
}

pub trait IpcCommandHandler: Send + Sync {
    fn handle_request<'a>(
        &'a self,
        req: IpcRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = IpcResponse> + Send + 'a>>;
}

pub async fn serve_client(
    stream: UnixStream,
    hub: SubscriberHub,
    handler: Arc<dyn IpcCommandHandler>,
) {
    if !verify_peer_uid(&stream) {
        return;
    }
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line_buf = Vec::with_capacity(256);
    let mut sub_rx: Option<mpsc::Receiver<String>> = None;

    loop {
        tokio::select! {
            line_res = read_bounded_line_into(&mut reader, &mut line_buf, MAX_CLIENT_LINE) => {
                let Ok(Some(line)) = line_res else { break };
                if line.trim().is_empty() {
                    continue;
                }
                let resp = match IpcRequest::parse_line(&line) {
                    Ok(req) => {
                        if req.op == IpcOp::Subscribe && sub_rx.is_none() {
                            sub_rx = Some(hub.subscribe().await);
                            IpcResponse::ok(req.id, serde_json::json!({"subscribed": true}))
                        } else {
                            handler.handle_request(req).await
                        }
                    }
                    Err(e) => IpcResponse::err("0", "invalid_request", e.to_string()),
                };
                let nd = match resp.to_ndjson() {
                    Ok(s) => s,
                    Err(e) => IpcResponse::err("0", "frame_too_large", e.to_string())
                        .to_ndjson()
                        .unwrap_or_default(),
                };
                if !nd.is_empty()
                    && !matches!(
                        tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            write_half.write_all(nd.as_bytes()),
                        )
                        .await,
                        Ok(Ok(()))
                    )
                {
                    break;
                }
            }
            ev_opt = async {
                match &mut sub_rx {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending::<Option<String>>().await,
                }
            } => {
                match ev_opt {
                    Some(ev_line) => {
                        if !matches!(
                            tokio::time::timeout(
                                std::time::Duration::from_secs(5),
                                write_half.write_all(ev_line.as_bytes()),
                            )
                            .await,
                            Ok(Ok(()))
                        ) {
                            break;
                        }
                    }
                    None => {
                        let ts = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs_f64())
                            .unwrap_or(0.0);
                        let lag_ev = IpcEvent::new(
                            IpcEventKind::SubscriptionLagged,
                            ts,
                            serde_json::json!({"resync_required": true}),
                        );
                        if let Ok(nd) = lag_ev.to_ndjson() {
                            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                                let _ = write_half.write_all(nd.as_bytes()).await;
                                let _ = write_half.flush().await;
                            })
                            .await;
                        }
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn subscriber_hub_prunes_closed_and_caps_at_64() {
        let hub = SubscriberHub::new();
        for _ in 0..10 {
            let rx = hub.subscribe().await;
            drop(rx);
        }
        let mut keep = Vec::new();
        for _ in 0..70 {
            keep.push(hub.subscribe().await);
        }
        assert_eq!(hub.active_count().await, 64);
        drop(keep);
        assert_eq!(hub.active_count().await, 0);
    }
}
