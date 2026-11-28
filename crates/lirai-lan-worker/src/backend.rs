use std::future::Future;
use std::pin::Pin;

use serde_json::json;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::protocol::{InferenceRequest, DEFAULT_LLAMA_SERVER_ADDR};

/// Single streamed token emitted by an [`InferenceBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenDelta {
    pub token: String,
    pub is_thinking: bool,
}

/// Errors produced while executing inference on a local LLM backend.
#[derive(Debug, Error)]
pub enum BackendError {
    #[error("backend I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("backend HTTP protocol error: {0}")]
    Protocol(String),

    #[error("backend inference failed: {0}")]
    Execution(String),
}

/// Pluggable async inference engine (production `llama-server` or deterministic test mock).
pub trait InferenceBackend: Send + Sync {
    /// Streams generated tokens into `tx` and returns the resolved model identifier.
    fn stream_completion<'a>(
        &'a self,
        req: InferenceRequest,
        tx: mpsc::Sender<TokenDelta>,
    ) -> Pin<Box<dyn Future<Output = Result<String, BackendError>> + Send + 'a>>;
}

/// Parsed SSE payload chunk from `llama-server`'s `/completion` stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseTokenEvent {
    pub content: String,
    pub stop: bool,
}

/// Parses one `data: {...}` Server-Sent Events line returned by `llama-server`.
#[must_use]
pub fn parse_llama_sse_line(line: &str) -> Option<SseTokenEvent> {
    let trimmed = line.trim();
    let payload = trimmed.strip_prefix("data:")?.trim();
    if payload.is_empty() || payload == "[DONE]" {
        return Some(SseTokenEvent {
            content: String::new(),
            stop: true,
        });
    }
    let val: serde_json::Value = serde_json::from_str(payload).ok()?;
    let content = val
        .get("content")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            val.get("choices")
                .and_then(|c| c.get(0))
                .and_then(|c| c.get("delta"))
                .and_then(|d| d.get("content"))
                .and_then(serde_json::Value::as_str)
        })
        .unwrap_or_default()
        .to_string();
    let stop = val
        .get("stop")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Some(SseTokenEvent { content, stop })
}

/// Production HTTP/1.1 SSE client forwarding prompts to local `llama-server` (`127.0.0.1:11435`).
#[derive(Debug, Clone)]
pub struct LlamaServerBackend {
    endpoint: String,
    active_model: String,
}

impl LlamaServerBackend {
    /// Creates a backend pointing at `127.0.0.1:11435` (Section 2.3 default).
    #[must_use]
    pub fn default_local(active_model: impl Into<String>) -> Self {
        Self {
            endpoint: DEFAULT_LLAMA_SERVER_ADDR.to_string(),
            active_model: active_model.into(),
        }
    }

    /// Creates a backend pointing at a custom `host:port` `llama-server` endpoint.
    #[must_use]
    pub fn new(endpoint: impl Into<String>, active_model: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            active_model: active_model.into(),
        }
    }
}

impl InferenceBackend for LlamaServerBackend {
    fn stream_completion<'a>(
        &'a self,
        req: InferenceRequest,
        tx: mpsc::Sender<TokenDelta>,
    ) -> Pin<Box<dyn Future<Output = Result<String, BackendError>> + Send + 'a>> {
        Box::pin(async move {
            let mut stream = TcpStream::connect(&self.endpoint).await?;
            let _ = stream.set_nodelay(true);

            let mut body_obj = json!({
                "prompt": req.prompt,
                "n_predict": req.max_tokens,
                "temperature": req.temperature,
                "stream": true,
            });
            if let Some(grammar) = &req.grammar {
                body_obj["grammar"] = json!(grammar);
            }
            let body = serde_json::to_vec(&body_obj)
                .map_err(|e| BackendError::Protocol(e.to_string()))?;

            let http_req = format!(
                "POST /completion HTTP/1.1\r\n\
                 Host: {}\r\n\
                 Content-Type: application/json\r\n\
                 Accept: text/event-stream\r\n\
                 Connection: close\r\n\
                 Content-Length: {}\r\n\r\n",
                self.endpoint,
                body.len()
            );
            stream.write_all(http_req.as_bytes()).await?;
            stream.write_all(&body).await?;
            stream.flush().await?;

            let mut reader = BufReader::new(stream);
            let mut status_line = String::new();
            let n = reader.read_line(&mut status_line).await?;
            if n == 0 || !status_line.contains("200") {
                return Err(BackendError::Protocol(format!(
                    "unexpected llama-server status: {}",
                    status_line.trim()
                )));
            }

            // Consume response headers until blank line.
            loop {
                let mut hdr = String::new();
                let read = reader.read_line(&mut hdr).await?;
                if read == 0 || hdr == "\r\n" || hdr == "\n" {
                    break;
                }
            }

            let mut in_thinking = false;
            loop {
                let mut line = String::new();
                let read = reader.read_line(&mut line).await?;
                if read == 0 {
                    break;
                }
                if let Some(ev) = parse_llama_sse_line(&line) {
                    if !ev.content.is_empty() {
                        if ev.content.contains("<think>") {
                            in_thinking = true;
                        }
                        let delta = TokenDelta {
                            token: ev.content.clone(),
                            is_thinking: in_thinking,
                        };
                        if ev.content.contains("</think>") {
                            in_thinking = false;
                        }
                        if tx.send(delta).await.is_err() {
                            break;
                        }
                    }
                    if ev.stop {
                        break;
                    }
                }
            }

            Ok(req.model.unwrap_or_else(|| self.active_model.clone()))
        })
    }
}
