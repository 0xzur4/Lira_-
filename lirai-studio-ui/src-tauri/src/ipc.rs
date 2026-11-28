//! Lightweight async length-prefixed JSON IPC client for Lirai OS daemons.
//!
//! Frame format matches `lirai-proto`: 4-byte big-endian u32 payload length
//! followed by UTF-8 JSON bytes (max 8 MiB frame guard matching `lirai_proto::MAX_FRAME_SIZE`).
//!
//! Socket paths (Section 1 & 4.2 of LiraiOS-Plan.md):
//! - System privileged daemon: `/run/lirai-sys/priv.sock`
//! - User session daemons:     `$XDG_RUNTIME_DIR/lirai/{brain,core,voice}.sock`

use serde_json::Value;
use std::path::PathBuf;

#[allow(dead_code)]
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
#[allow(dead_code)]
pub const PRIV_SOCKET_PATH: &str = "/run/lirai-sys/priv.sock";

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub enum DaemonTarget {
    Privileged,
    Brain,
    Core,
    Voice,
}

impl DaemonTarget {
    #[allow(dead_code)]
    pub fn socket_path(self) -> PathBuf {
        match self {
            DaemonTarget::Privileged => PathBuf::from(PRIV_SOCKET_PATH),
            DaemonTarget::Brain | DaemonTarget::Core | DaemonTarget::Voice => {
                let runtime_dir =
                    std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
                let name = match self {
                    DaemonTarget::Brain => "brain.sock",
                    DaemonTarget::Core => "core.sock",
                    DaemonTarget::Voice => "voice.sock",
                    DaemonTarget::Privileged => unreachable!(),
                };
                PathBuf::from(runtime_dir).join("lirai").join(name)
            }
        }
    }
}

/// Attempts to send a length-prefixed JSON request to a Lirai daemon socket.
/// Returns `Ok(Some(response))` when the daemon is reachable, or `Ok(None)` when
/// running offline / in preview / before daemons start so Studio UI gracefully degrades.
#[cfg(unix)]
pub async fn send_daemon_request(
    target: DaemonTarget,
    payload: &Value,
) -> Result<Option<Value>, String> {
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;

    let path = target.socket_path();
    if !path.exists() {
        return Ok(None);
    }

    let connect_res =
        tokio::time::timeout(Duration::from_millis(600), UnixStream::connect(&path)).await;
    let mut stream = match connect_res {
        Ok(Ok(s)) => s,
        _ => return Ok(None),
    };

    let body = serde_json::to_vec(payload).map_err(|e| format!("JSON encode error: {e}"))?;
    if body.len() > MAX_FRAME_BYTES {
        return Err("IPC payload exceeds 8 MiB limit".to_string());
    }

    let len_prefix = (body.len() as u32).to_be_bytes();
    if stream.write_all(&len_prefix).await.is_err() || stream.write_all(&body).await.is_err() {
        return Ok(None);
    }
    let _ = stream.flush().await;

    let mut resp_len_buf = [0u8; 4];
    let read_res =
        tokio::time::timeout(Duration::from_millis(1200), stream.read_exact(&mut resp_len_buf))
            .await;
    if !matches!(read_res, Ok(Ok(_))) {
        return Ok(None);
    }

    let resp_len = u32::from_be_bytes(resp_len_buf) as usize;
    if resp_len == 0 || resp_len > MAX_FRAME_BYTES {
        return Err(format!("Invalid IPC response frame size: {resp_len}"));
    }

    let mut resp_buf = vec![0u8; resp_len];
    match tokio::time::timeout(Duration::from_millis(1500), stream.read_exact(&mut resp_buf)).await
    {
        Ok(Ok(_)) => {
            let parsed: Value = serde_json::from_slice(&resp_buf)
                .map_err(|e| format!("Invalid daemon JSON response: {e}"))?;
            Ok(Some(parsed))
        }
        _ => Ok(None),
    }
}

#[cfg(not(unix))]
pub async fn send_daemon_request(
    _target: DaemonTarget,
    _payload: &Value,
) -> Result<Option<Value>, String> {
    // Windows / non-Unix host preview: Lirai daemons run on Linux target.
    Ok(None)
}
