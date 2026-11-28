use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use lirai_proto::{FrameCodec, IpcError};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

use crate::auth::PairingAuth;
use crate::backend::{InferenceBackend, TokenDelta};
use crate::protocol::{InferenceRequest, LanPeerInfo, LanRequest, LanResponse};

/// Errors produced by the LAN inference offload server or client.
#[derive(Debug, Error)]
pub enum OffloadError {
    #[error("IPC framing error: {0}")]
    Frame(#[from] IpcError),

    #[error("network I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("authentication denied by LAN worker: {0}")]
    AuthDenied(String),

    #[error("unexpected worker response: {0}")]
    Protocol(String),
}

/// Handles one authenticated async offload connection over any `AsyncRead + AsyncWrite` stream.
///
/// Connections start unauthenticated (fail-closed). Any `Infer` or `Status` request before a
/// verified HMAC-SHA256 `Authenticate` handshake returns [`LanResponse::AuthDenied`] and closes.
pub async fn handle_connection<S, B>(
    stream: S,
    peer_info: Arc<LanPeerInfo>,
    auth: Arc<PairingAuth>,
    backend: Arc<B>,
) -> Result<(), OffloadError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
    B: InferenceBackend + 'static,
{
    let codec = FrameCodec::new();
    let mut buffered = BufReader::with_capacity(8 * 1024, stream);
    let mut read_buf = Vec::with_capacity(512);
    let mut write_buf = Vec::with_capacity(512);
    let mut authenticated = false;

    loop {
        let req: LanRequest = match codec.read_frame_buffered(&mut buffered, &mut read_buf).await {
            Ok(req) => req,
            Err(IpcError::ConnectionClosed) => return Ok(()),
            Err(err) => return Err(OffloadError::Frame(err)),
        };

        match req {
            LanRequest::Ping => {
                let pong = LanResponse::Pong {
                    timestamp_ms: PairingAuth::now_ms(),
                };
                codec
                    .write_frame_buffered(&mut buffered, &pong, &mut write_buf)
                    .await?;
            }
            LanRequest::Authenticate {
                client_id,
                nonce,
                timestamp_ms,
                hmac_hex,
            } => {
                match auth.verify_auth(
                    &client_id,
                    &nonce,
                    timestamp_ms,
                    &hmac_hex,
                    PairingAuth::now_ms(),
                ) {
                    Ok(()) => {
                        authenticated = true;
                        let ok = LanResponse::AuthOk {
                            worker_id: peer_info.worker_id.clone(),
                            gpu_model: peer_info.gpu_model.clone(),
                            active_model: peer_info.active_model.clone(),
                            vram_free_mb: peer_info.vram_free_mb,
                        };
                        codec
                            .write_frame_buffered(&mut buffered, &ok, &mut write_buf)
                            .await?;
                    }
                    Err(err) => {
                        let denied = LanResponse::AuthDenied {
                            reason: err.to_string(),
                        };
                        codec
                            .write_frame_buffered(&mut buffered, &denied, &mut write_buf)
                            .await?;
                        return Ok(());
                    }
                }
            }
            LanRequest::Status => {
                if !authenticated {
                    let denied = LanResponse::AuthDenied {
                        reason: "authentication required before Status".into(),
                    };
                    codec
                        .write_frame_buffered(&mut buffered, &denied, &mut write_buf)
                        .await?;
                    return Ok(());
                }
                let status = LanResponse::WorkerStatus((*peer_info).clone());
                codec
                    .write_frame_buffered(&mut buffered, &status, &mut write_buf)
                    .await?;
            }
            LanRequest::Infer(infer_req) => {
                if !authenticated {
                    let denied = LanResponse::AuthDenied {
                        reason: "authentication required before Infer".into(),
                    };
                    codec
                        .write_frame_buffered(&mut buffered, &denied, &mut write_buf)
                        .await?;
                    return Ok(());
                }

                let request_id = infer_req.request_id.clone();
                let start = Instant::now();
                let (tx, mut rx) = mpsc::channel::<TokenDelta>(64);
                let backend_clone = Arc::clone(&backend);
                let task = tokio::spawn(async move {
                    backend_clone.stream_completion(infer_req, tx).await
                });

                let mut index = 0u32;
                while let Some(delta) = rx.recv().await {
                    let chunk = LanResponse::TokenChunk {
                        request_id: request_id.clone(),
                        index,
                        token: delta.token,
                        is_thinking: delta.is_thinking,
                        is_final: false,
                    };
                    index = index.saturating_add(1);
                    codec
                        .write_frame_buffered(&mut buffered, &chunk, &mut write_buf)
                        .await?;
                }

                match task.await {
                    Ok(Ok(model_used)) => {
                        let done = LanResponse::InferenceDone {
                            request_id,
                            total_tokens: index,
                            elapsed_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(0),
                            model_used,
                        };
                        codec
                            .write_frame_buffered(&mut buffered, &done, &mut write_buf)
                            .await?;
                    }
                    Ok(Err(err)) => {
                        let err_resp = LanResponse::Error {
                            request_id: Some(request_id),
                            message: err.to_string(),
                        };
                        codec
                            .write_frame_buffered(&mut buffered, &err_resp, &mut write_buf)
                            .await?;
                    }
                    Err(join_err) => {
                        let err_resp = LanResponse::Error {
                            request_id: Some(request_id),
                            message: format!("backend task failed: {join_err}"),
                        };
                        codec
                            .write_frame_buffered(&mut buffered, &err_resp, &mut write_buf)
                            .await?;
                    }
                }
            }
        }
    }
}

/// Production TCP inference offload server accepting connections from `lirai-brain` on LAN.
pub struct LanOffloadServer<B> {
    listener: TcpListener,
    peer_info: Arc<LanPeerInfo>,
    auth: Arc<PairingAuth>,
    backend: Arc<B>,
}

impl<B> LanOffloadServer<B>
where
    B: InferenceBackend + 'static,
{
    /// Binds a TCP offload listener on `bind_addr`.
    ///
    /// Preserves a non-unspecified advertised IP in `peer_info.endpoint` while filling in
    /// the actual bound port when `peer_info.endpoint.port() == 0`.
    pub async fn bind_tcp(
        bind_addr: SocketAddr,
        mut peer_info: LanPeerInfo,
        auth: Arc<PairingAuth>,
        backend: Arc<B>,
    ) -> Result<Self, OffloadError> {
        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;
        if peer_info.endpoint.ip().is_unspecified() {
            peer_info.endpoint = local_addr;
        } else if peer_info.endpoint.port() == 0 {
            peer_info.endpoint.set_port(local_addr.port());
        }
        Ok(Self {
            listener,
            peer_info: Arc::new(peer_info),
            auth,
            backend,
        })
    }

    /// Returns the actual local TCP bind address of the underlying listener.
    pub fn local_addr(&self) -> Result<SocketAddr, OffloadError> {
        Ok(self.listener.local_addr()?)
    }

    /// Returns the advertised [`LanPeerInfo`] served to authenticated clients.
    #[must_use]
    pub fn peer_info(&self) -> &LanPeerInfo {
        &self.peer_info
    }

    /// Runs the accept loop until `shutdown` transitions to `true`.
    pub async fn serve(self, mut shutdown: watch::Receiver<bool>) -> Result<(), OffloadError> {
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        return Ok(());
                    }
                }
                accepted = self.listener.accept() => {
                    let (stream, remote) = accepted?;
                    let _ = stream.set_nodelay(true);
                    let peer_info = Arc::clone(&self.peer_info);
                    let auth = Arc::clone(&self.auth);
                    let backend = Arc::clone(&self.backend);
                    tokio::spawn(async move {
                        if let Err(err) = handle_connection(stream, peer_info, auth, backend).await {
                            tracing::debug!(peer = %remote, error = %err, "LAN client session ended");
                        }
                    });
                }
            }
        }
    }
}

/// Async framed client used by `lirai-brain` to authenticate and stream tokens from a LAN worker.
pub struct LanOffloadClient<S> {
    stream: BufReader<S>,
    codec: FrameCodec,
    read_buf: Vec<u8>,
    write_buf: Vec<u8>,
}

impl LanOffloadClient<TcpStream> {
    /// Connects over TCP to a remote `lirai-lan-worker` endpoint (`TCP_NODELAY` enabled).
    pub async fn connect_tcp(addr: SocketAddr) -> Result<Self, OffloadError> {
        let stream = TcpStream::connect(addr).await?;
        let _ = stream.set_nodelay(true);
        Ok(Self::from_stream(stream))
    }
}

impl<S> LanOffloadClient<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    /// Wraps any async byte stream (TCP, `tokio::io::duplex`, etc.) in the framed LAN client.
    #[must_use]
    pub fn from_stream(stream: S) -> Self {
        Self {
            stream: BufReader::with_capacity(8 * 1024, stream),
            codec: FrameCodec::new(),
            read_buf: Vec::with_capacity(512),
            write_buf: Vec::with_capacity(512),
        }
    }

    /// Performs the HMAC-SHA256 pairing handshake with the worker.
    pub async fn authenticate(
        &mut self,
        auth: &PairingAuth,
        client_id: impl Into<String>,
    ) -> Result<LanResponse, OffloadError> {
        let req = auth.build_auth_request(client_id);
        self.send_and_recv(&req).await
    }

    /// Sends an arbitrary [`LanRequest`] and awaits one [`LanResponse`] frame.
    pub async fn send_and_recv(&mut self, req: &LanRequest) -> Result<LanResponse, OffloadError> {
        self.codec
            .write_frame_buffered(&mut self.stream, req, &mut self.write_buf)
            .await?;
        let resp = self
            .codec
            .read_frame_buffered(&mut self.stream, &mut self.read_buf)
            .await?;
        Ok(resp)
    }

    /// Sends an authenticated inference request and collects streamed [`LanResponse::TokenChunk`]
    /// frames into `on_chunk` until [`LanResponse::InferenceDone`] arrives.
    pub async fn infer_streaming<F>(
        &mut self,
        req: InferenceRequest,
        mut on_chunk: F,
    ) -> Result<LanResponse, OffloadError>
    where
        F: FnMut(u32, &str, bool),
    {
        self.codec
            .write_frame_buffered(&mut self.stream, &LanRequest::Infer(req), &mut self.write_buf)
            .await?;

        loop {
            let resp: LanResponse = self
                .codec
                .read_frame_buffered(&mut self.stream, &mut self.read_buf)
                .await?;
            match resp {
                LanResponse::TokenChunk {
                    index,
                    token,
                    is_thinking,
                    ..
                } => on_chunk(index, &token, is_thinking),
                done @ LanResponse::InferenceDone { .. } => return Ok(done),
                LanResponse::AuthDenied { reason } => return Err(OffloadError::AuthDenied(reason)),
                LanResponse::Error { message, .. } => return Err(OffloadError::Protocol(message)),
                other => {
                    return Err(OffloadError::Protocol(format!(
                        "unexpected response during inference stream: {other:?}"
                    )));
                }
            }
        }
    }
}
