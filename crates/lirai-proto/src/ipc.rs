use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

/// Default maximum framed JSON payload size (`8 MiB`).
pub const MAX_FRAME_SIZE: usize = 8 * 1024 * 1024;

/// Default buffered read capacity per IPC stream (`8 KiB`) so header + payload are read in 1 syscall.
const STREAM_READ_BUF_CAPACITY: usize = 8 * 1024;

/// Maximum buffer capacity retained across calls in reusable stream scratch buffers (`64 KiB`).
const MAX_RETAINED_BUF_CAPACITY: usize = 64 * 1024;

/// Errors returned by the async length-prefixed JSON IPC codec and transport layer.
#[derive(Debug, Error)]
pub enum IpcError {
    #[error("IPC connection closed cleanly by peer")]
    ConnectionClosed,

    #[error("IPC frame truncated before full header/payload could be read")]
    TruncatedFrame,

    #[error("IPC frame payload length is zero")]
    EmptyFrame,

    #[error("IPC frame size {size} bytes exceeds maximum allowed {max} bytes")]
    FrameTooLarge { size: usize, max: usize },

    #[error("JSON serialization/deserialization failed: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Invalid local IPC endpoint file at {path}: {reason}")]
    InvalidEndpoint { path: PathBuf, reason: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Async length-prefixed JSON codec: 4-byte big-endian `u32` payload length + UTF-8 JSON bytes.
///
/// Matches the wire protocol implemented by `lirai-hud` (`QLocalSocket`) and all Lirai Rust daemons.
#[derive(Debug, Clone, Copy)]
pub struct FrameCodec {
    max_frame_size: usize,
}

impl Default for FrameCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameCodec {
    /// Creates a codec with the default [`MAX_FRAME_SIZE`] (`8 MiB`) guard.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_frame_size: MAX_FRAME_SIZE,
        }
    }

    /// Creates a codec with a custom maximum frame size in bytes.
    #[must_use]
    pub const fn with_max_frame_size(max_frame_size: usize) -> Self {
        Self { max_frame_size }
    }

    /// Returns the configured maximum payload size in bytes.
    #[must_use]
    pub const fn max_frame_size(&self) -> usize {
        self.max_frame_size
    }

    /// Encodes `msg` into a length-prefixed frame buffer (`[be_u32_len][json_bytes]`).
    pub fn encode_into<T: Serialize>(&self, msg: &T, out: &mut Vec<u8>) -> Result<(), IpcError> {
        out.clear();
        out.extend_from_slice(&[0u8; 4]);
        serde_json::to_writer(&mut *out, msg)?;
        let payload_len = out.len().saturating_sub(4);
        if payload_len == 0 {
            return Err(IpcError::EmptyFrame);
        }
        if payload_len > self.max_frame_size {
            return Err(IpcError::FrameTooLarge {
                size: payload_len,
                max: self.max_frame_size,
            });
        }
        let len_u32 = u32::try_from(payload_len).map_err(|_| IpcError::FrameTooLarge {
            size: payload_len,
            max: self.max_frame_size,
        })?;
        out[..4].copy_from_slice(&len_u32.to_be_bytes());
        Ok(())
    }

    /// Encodes `msg` into a newly allocated length-prefixed frame buffer.
    pub fn encode<T: Serialize>(&self, msg: &T) -> Result<Vec<u8>, IpcError> {
        let mut buf = Vec::with_capacity(256);
        self.encode_into(msg, &mut buf)?;
        Ok(buf)
    }

    /// Decodes a JSON payload slice into `T`.
    pub fn decode<T: DeserializeOwned>(&self, payload: &[u8]) -> Result<T, IpcError> {
        if payload.is_empty() {
            return Err(IpcError::EmptyFrame);
        }
        if payload.len() > self.max_frame_size {
            return Err(IpcError::FrameTooLarge {
                size: payload.len(),
                max: self.max_frame_size,
            });
        }
        Ok(serde_json::from_slice(payload)?)
    }

    /// Writes a length-prefixed JSON frame onto any async writer in a single `write_all` call.
    pub async fn write_frame<W, T>(&self, writer: &mut W, msg: &T) -> Result<(), IpcError>
    where
        W: AsyncWrite + Unpin,
        T: Serialize,
    {
        let mut buf = Vec::with_capacity(256);
        self.write_frame_buffered(writer, msg, &mut buf).await
    }

    /// Writes a length-prefixed JSON frame reusing `scratch` to avoid per-frame allocations.
    pub async fn write_frame_buffered<W, T>(
        &self,
        writer: &mut W,
        msg: &T,
        scratch: &mut Vec<u8>,
    ) -> Result<(), IpcError>
    where
        W: AsyncWrite + Unpin,
        T: Serialize,
    {
        self.encode_into(msg, scratch)?;
        writer.write_all(scratch).await?;
        if scratch.capacity() > MAX_RETAINED_BUF_CAPACITY {
            scratch.clear();
            scratch.shrink_to(MAX_RETAINED_BUF_CAPACITY);
        }
        Ok(())
    }

    /// Reads one length-prefixed JSON frame from any async reader.
    ///
    /// Returns [`IpcError::ConnectionClosed`] on clean EOF at a frame boundary and
    /// [`IpcError::TruncatedFrame`] if EOF occurs mid-header or mid-payload.
    pub async fn read_frame<R, T>(&self, reader: &mut R) -> Result<T, IpcError>
    where
        R: AsyncRead + Unpin,
        T: DeserializeOwned,
    {
        let mut buf = Vec::new();
        self.read_frame_buffered(reader, &mut buf).await
    }

    /// Reads one frame into a reusable scratch buffer to eliminate per-frame allocations.
    pub async fn read_frame_buffered<R, T>(
        &self,
        reader: &mut R,
        scratch: &mut Vec<u8>,
    ) -> Result<T, IpcError>
    where
        R: AsyncRead + Unpin,
        T: DeserializeOwned,
    {
        let mut header = [0u8; 4];
        let mut header_read = 0usize;
        while header_read < 4 {
            match reader.read(&mut header[header_read..]).await {
                Ok(0) => {
                    return if header_read == 0 {
                        Err(IpcError::ConnectionClosed)
                    } else {
                        Err(IpcError::TruncatedFrame)
                    };
                }
                Ok(n) => header_read += n,
                Err(err) if is_clean_disconnect(&err) => {
                    return if header_read == 0 {
                        Err(IpcError::ConnectionClosed)
                    } else {
                        Err(IpcError::TruncatedFrame)
                    };
                }
                Err(err) => return Err(IpcError::Io(err)),
            }
        }

        let frame_len = u32::from_be_bytes(header) as usize;
        if frame_len == 0 {
            return Err(IpcError::EmptyFrame);
        }
        if frame_len > self.max_frame_size {
            return Err(IpcError::FrameTooLarge {
                size: frame_len,
                max: self.max_frame_size,
            });
        }

        scratch.resize(frame_len, 0);
        reader.read_exact(scratch).await.map_err(|err| {
            if err.kind() == std::io::ErrorKind::UnexpectedEof || is_clean_disconnect(&err) {
                IpcError::TruncatedFrame
            } else {
                IpcError::Io(err)
            }
        })?;

        let decoded = serde_json::from_slice(scratch)?;
        if scratch.capacity() > MAX_RETAINED_BUF_CAPACITY {
            scratch.clear();
            scratch.shrink_to(MAX_RETAINED_BUF_CAPACITY);
        }
        Ok(decoded)
    }

    /// Convenience wrapper returning `Ok(None)` on clean EOF instead of [`IpcError::ConnectionClosed`].
    pub async fn read_frame_opt<R, T>(&self, reader: &mut R) -> Result<Option<T>, IpcError>
    where
        R: AsyncRead + Unpin,
        T: DeserializeOwned,
    {
        match self.read_frame(reader).await {
            Ok(val) => Ok(Some(val)),
            Err(IpcError::ConnectionClosed) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

fn is_clean_disconnect(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
    )
}

// ---------------------------------------------------------------------------
// Cross-platform local async IPC transport
// - Unix (Arch Linux target): native tokio::net::UnixListener / UnixStream
// - Windows (dev/CI host): native tokio::net::windows::named_pipe anchored to a path marker file
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod platform {
    use std::path::{Path, PathBuf};

    use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
    use tokio::net::{UnixListener, UnixStream};

    use super::IpcError;

    pub type InnerReadHalf = OwnedReadHalf;
    pub type InnerWriteHalf = OwnedWriteHalf;
    pub type InnerStream = UnixStream;

    pub struct PlatformListener {
        listener: UnixListener,
        path: PathBuf,
    }

    impl PlatformListener {
        pub async fn bind(path: &Path) -> Result<Self, IpcError> {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    tokio::fs::create_dir_all(parent).await?;
                }
            }
            if path.exists() {
                let _ = tokio::fs::remove_file(path).await;
            }
            let listener = UnixListener::bind(path)?;
            Ok(Self {
                listener,
                path: path.to_path_buf(),
            })
        }

        pub async fn accept(&self) -> Result<UnixStream, IpcError> {
            let (stream, _addr) = self.listener.accept().await?;
            Ok(stream)
        }

        pub fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for PlatformListener {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub async fn connect(path: &Path) -> Result<UnixStream, IpcError> {
        Ok(UnixStream::connect(path).await?)
    }

    pub fn into_split(stream: UnixStream) -> (InnerReadHalf, InnerWriteHalf) {
        stream.into_split()
    }
}

#[cfg(windows)]
mod platform {
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::task::{Context, Poll};
    use std::time::Duration;

    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf, ReadHalf, WriteHalf};
    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };
    use tokio::sync::Mutex;

    use super::IpcError;

    const PIPE_PREFIX: &str = r"\\.\pipe\lirai-ipc-";
    const ERROR_PIPE_BUSY: i32 = 231;

    static PIPE_SEQ: AtomicU64 = AtomicU64::new(1);

    pub enum InnerStream {
        Server(NamedPipeServer),
        Client(NamedPipeClient),
    }

    impl AsyncRead for InnerStream {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            match self.get_mut() {
                Self::Server(s) => Pin::new(s).poll_read(cx, buf),
                Self::Client(c) => Pin::new(c).poll_read(cx, buf),
            }
        }
    }

    impl AsyncWrite for InnerStream {
        fn poll_write(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            match self.get_mut() {
                Self::Server(s) => Pin::new(s).poll_write(cx, buf),
                Self::Client(c) => Pin::new(c).poll_write(cx, buf),
            }
        }

        fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            match self.get_mut() {
                Self::Server(s) => Pin::new(s).poll_flush(cx),
                Self::Client(c) => Pin::new(c).poll_flush(cx),
            }
        }

        fn poll_shutdown(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            match self.get_mut() {
                Self::Server(s) => Pin::new(s).poll_shutdown(cx),
                Self::Client(c) => Pin::new(c).poll_shutdown(cx),
            }
        }
    }

    pub type InnerReadHalf = ReadHalf<InnerStream>;
    pub type InnerWriteHalf = WriteHalf<InnerStream>;

    fn make_pipe_name(path: &Path) -> String {
        let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let mut hasher = Sha256::new();
        hasher.update(path.to_string_lossy().as_bytes());
        hasher.update(pid.to_le_bytes());
        hasher.update(seq.to_le_bytes());
        let digest = hex::encode(hasher.finalize());
        format!("{PIPE_PREFIX}{}", &digest[..32])
    }

    pub struct PlatformListener {
        pipe_name: String,
        next_server: Mutex<NamedPipeServer>,
        path: PathBuf,
    }

    impl PlatformListener {
        pub async fn bind(path: &Path) -> Result<Self, IpcError> {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    tokio::fs::create_dir_all(parent).await?;
                }
            }
            let pipe_name = make_pipe_name(path);
            let server = ServerOptions::new()
                .first_pipe_instance(true)
                .in_buffer_size(64 * 1024)
                .out_buffer_size(64 * 1024)
                .create(&pipe_name)?;
            tokio::fs::write(path, pipe_name.as_bytes()).await?;
            Ok(Self {
                pipe_name,
                next_server: Mutex::new(server),
                path: path.to_path_buf(),
            })
        }

        pub async fn accept(&self) -> Result<InnerStream, IpcError> {
            let mut guard = self.next_server.lock().await;
            guard.connect().await?;
            let replacement = ServerOptions::new()
                .in_buffer_size(64 * 1024)
                .out_buffer_size(64 * 1024)
                .create(&self.pipe_name)?;
            let connected = std::mem::replace(&mut *guard, replacement);
            Ok(InnerStream::Server(connected))
        }

        pub fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for PlatformListener {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub async fn connect(path: &Path) -> Result<InnerStream, IpcError> {
        let raw = tokio::fs::read_to_string(path).await?;
        let pipe_name = raw.trim();
        if !pipe_name.starts_with(PIPE_PREFIX) {
            return Err(IpcError::InvalidEndpoint {
                path: path.to_path_buf(),
                reason: format!("invalid Windows named pipe endpoint '{pipe_name}'"),
            });
        }

        for _ in 0..50 {
            match ClientOptions::new().open(pipe_name) {
                Ok(client) => return Ok(InnerStream::Client(client)),
                Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Err(err) => return Err(IpcError::Io(err)),
            }
        }
        Err(IpcError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("timed out waiting for busy named pipe '{pipe_name}'"),
        )))
    }

    pub fn into_split(stream: InnerStream) -> (InnerReadHalf, InnerWriteHalf) {
        tokio::io::split(stream)
    }
}

/// Cross-platform async local IPC server listener (`UnixListener` on Unix, Named Pipe on Windows).
pub struct IpcListener {
    inner: platform::PlatformListener,
    codec: FrameCodec,
}

impl IpcListener {
    /// Binds a local IPC endpoint at `path` with the default [`MAX_FRAME_SIZE`] guard.
    pub async fn bind(path: impl AsRef<Path>) -> Result<Self, IpcError> {
        Self::bind_with_codec(path, FrameCodec::new()).await
    }

    /// Binds a local IPC endpoint at `path` with a custom [`FrameCodec`].
    pub async fn bind_with_codec(
        path: impl AsRef<Path>,
        codec: FrameCodec,
    ) -> Result<Self, IpcError> {
        let inner = platform::PlatformListener::bind(path.as_ref()).await?;
        Ok(Self { inner, codec })
    }

    /// Accepts the next inbound [`IpcStream`] connection.
    pub async fn accept(&self) -> Result<IpcStream, IpcError> {
        let stream = self.inner.accept().await?;
        Ok(IpcStream::from_inner(stream, self.codec))
    }

    /// Returns the bound filesystem socket path.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.inner.path()
    }
}

/// Cross-platform async framed IPC connection (`UnixStream` on Unix, Named Pipe on Windows).
pub struct IpcStream {
    inner: BufReader<platform::InnerStream>,
    codec: FrameCodec,
    read_buf: Vec<u8>,
    write_buf: Vec<u8>,
}

impl IpcStream {
    fn from_inner(inner: platform::InnerStream, codec: FrameCodec) -> Self {
        Self {
            inner: BufReader::with_capacity(STREAM_READ_BUF_CAPACITY, inner),
            codec,
            read_buf: Vec::with_capacity(512),
            write_buf: Vec::with_capacity(512),
        }
    }

    /// Connects to a local IPC listener bound at `path`.
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self, IpcError> {
        Self::connect_with_codec(path, FrameCodec::new()).await
    }

    /// Connects to a local IPC listener bound at `path` using a custom [`FrameCodec`].
    pub async fn connect_with_codec(
        path: impl AsRef<Path>,
        codec: FrameCodec,
    ) -> Result<Self, IpcError> {
        let inner = platform::connect(path.as_ref()).await?;
        Ok(Self::from_inner(inner, codec))
    }

    /// Overrides the maximum frame size accepted/sent on this stream.
    #[must_use]
    pub const fn with_max_frame_size(mut self, max_frame_size: usize) -> Self {
        self.codec = FrameCodec::with_max_frame_size(max_frame_size);
        self
    }

    /// Sends one length-prefixed JSON frame.
    pub async fn send<T: Serialize>(&mut self, msg: &T) -> Result<(), IpcError> {
        self.codec
            .write_frame_buffered(&mut self.inner, msg, &mut self.write_buf)
            .await
    }

    /// Receives one length-prefixed JSON frame.
    pub async fn recv<T: DeserializeOwned>(&mut self) -> Result<T, IpcError> {
        self.codec
            .read_frame_buffered(&mut self.inner, &mut self.read_buf)
            .await
    }

    /// Receives one frame, returning `Ok(None)` if the peer closed the connection cleanly.
    pub async fn recv_opt<T: DeserializeOwned>(&mut self) -> Result<Option<T>, IpcError> {
        match self.recv().await {
            Ok(msg) => Ok(Some(msg)),
            Err(IpcError::ConnectionClosed) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Sends a request frame and awaits the corresponding response frame.
    pub async fn request<Req, Resp>(&mut self, req: &Req) -> Result<Resp, IpcError>
    where
        Req: Serialize,
        Resp: DeserializeOwned,
    {
        self.send(req).await?;
        self.recv().await
    }

    /// Splits the stream into independent owned read and write halves for full-duplex daemons.
    ///
    /// Should be called immediately after `connect()` or `accept()` before reading frames.
    #[must_use]
    pub fn into_split(self) -> (IpcReadHalf, IpcWriteHalf) {
        let (r, w) = platform::into_split(self.inner.into_inner());
        (
            IpcReadHalf {
                inner: BufReader::with_capacity(STREAM_READ_BUF_CAPACITY, r),
                codec: self.codec,
                buf: self.read_buf,
            },
            IpcWriteHalf {
                inner: w,
                codec: self.codec,
                buf: self.write_buf,
            },
        )
    }
}

/// Owned read half of a split [`IpcStream`].
pub struct IpcReadHalf {
    inner: BufReader<platform::InnerReadHalf>,
    codec: FrameCodec,
    buf: Vec<u8>,
}

impl IpcReadHalf {
    /// Receives one length-prefixed JSON frame.
    pub async fn recv<T: DeserializeOwned>(&mut self) -> Result<T, IpcError> {
        self.codec
            .read_frame_buffered(&mut self.inner, &mut self.buf)
            .await
    }

    /// Receives one frame, returning `Ok(None)` on clean EOF.
    pub async fn recv_opt<T: DeserializeOwned>(&mut self) -> Result<Option<T>, IpcError> {
        match self.recv().await {
            Ok(msg) => Ok(Some(msg)),
            Err(IpcError::ConnectionClosed) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

/// Owned write half of a split [`IpcStream`].
pub struct IpcWriteHalf {
    inner: platform::InnerWriteHalf,
    codec: FrameCodec,
    buf: Vec<u8>,
}

impl IpcWriteHalf {
    /// Sends one length-prefixed JSON frame.
    pub async fn send<T: Serialize>(&mut self, msg: &T) -> Result<(), IpcError> {
        self.codec
            .write_frame_buffered(&mut self.inner, msg, &mut self.buf)
            .await
    }
}
