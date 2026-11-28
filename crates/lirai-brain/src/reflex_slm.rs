//! Reflex SLM Streaming Client & Dual-Path Inference Engine (Sections 2.3, 2.4 & Step 7).
//!
//! - Connects asynchronously to local `llama-server` (`127.0.0.1:11435`) over raw
//!   `tokio::net::TcpStream` HTTP/1.1 + SSE (zero external HTTP client dependencies).
//! - Provides a pluggable [`SlmBackend`] trait for deterministic streaming unit/integration tests.
//! - Enforces Dual GBNF Grammar:
//!   * `/no_think` Fast-Path streams `"speech"` clauses directly to `VoiceEvent::SpeakChunk`
//!     in `< 120 ms` / `< 350 ms` while `"tool_calls"` is still streaming.
//!   * `/think` Slow-Path emits `VoiceEvent::AudioFiller` immediately (`< 150 ms`) before
//!     awaiting `<think>...</think>\n{...}` generation.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lirai_proto::{ToolCall, VoiceEvent};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::grammar::{
    decorate_prompt, GrammarError, SpeechStreamExtractor, ThinkingMode,
};
use crate::profiler::{DEFAULT_LLAMA_HOST, DEFAULT_LLAMA_PORT};

/// Default natural acknowledgement played within 150 ms when entering `/think` Slow-Path (Section 2.4).
pub const DEFAULT_SLOW_PATH_FILLER_ID: &str = "Sebentar, saya analisis dulu...";
pub const DEFAULT_SLOW_PATH_FILLER_EN: &str = "One moment, let me analyze that...";

/// Errors returned by [`ReflexSlmEngine`] and [`SlmBackend`] implementations.
#[derive(Debug, Error)]
pub enum SlmError {
    #[error("AI is disabled in Pure OS Mode (os_settings.ai_enabled = false)")]
    AiDisabled,
    #[error("Failed to connect to local inference server at {endpoint}: {source}")]
    Connect {
        endpoint: String,
        #[source]
        source: std::io::Error,
    },
    #[error("HTTP/SSE stream error: {0}")]
    StreamIo(#[from] std::io::Error),
    #[error("Inference server returned HTTP status {status}: {body}")]
    HttpStatus { status: u16, body: String },
    #[error("Grammar/output parsing failed: {0}")]
    Grammar(#[from] GrammarError),
    #[error("Backend error: {0}")]
    Backend(String),
}

/// Request sent to an [`SlmBackend`] (`llama-server`, `bitnet-server`, LAN peer, or test mock).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlmRequest {
    pub prompt: String,
    pub grammar: String,
    pub mode: ThinkingMode,
    pub max_tokens: u32,
    pub temperature: f32,
}

/// Completed inference turn including streaming latency telemetry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlmTurnResult {
    pub session_id: String,
    pub mode: ThinkingMode,
    pub thinking: Option<String>,
    pub speech: String,
    pub tool_calls: Vec<ToolCall>,
    pub first_speech_latency_ms: Option<u64>,
    pub filler_latency_ms: Option<u64>,
    pub total_latency_ms: u64,
}

/// Boxed future type alias to avoid needing `async-trait` external dependency.
pub type BoxSlmFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Pluggable streaming SLM backend trait.
pub trait SlmBackend: Send + Sync {
    fn stream_completion<'a>(
        &'a self,
        request: SlmRequest,
        token_tx: mpsc::Sender<String>,
    ) -> BoxSlmFuture<'a, Result<(), SlmError>>;
}

/// Real async HTTP/1.1 + Server-Sent Events (SSE) client for `llama-server` (`127.0.0.1:11435`).
#[derive(Debug, Clone)]
pub struct LlamaServerBackend {
    pub host: String,
    pub port: u16,
    pub connect_timeout: Duration,
}

impl Default for LlamaServerBackend {
    fn default() -> Self {
        Self::new(DEFAULT_LLAMA_HOST, DEFAULT_LLAMA_PORT)
    }
}

impl LlamaServerBackend {
    #[must_use]
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            connect_timeout: Duration::from_secs(3),
        }
    }

    #[must_use]
    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

#[derive(Debug, Deserialize)]
struct LlamaSseChunk {
    #[serde(default)]
    content: String,
    #[serde(default)]
    stop: bool,
}

impl SlmBackend for LlamaServerBackend {
    fn stream_completion<'a>(
        &'a self,
        request: SlmRequest,
        token_tx: mpsc::Sender<String>,
    ) -> BoxSlmFuture<'a, Result<(), SlmError>> {
        Box::pin(async move {
            let endpoint = self.endpoint();
            let stream = tokio::time::timeout(self.connect_timeout, TcpStream::connect(&endpoint))
                .await
                .map_err(|_| SlmError::Connect {
                    endpoint: endpoint.clone(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "connection to llama-server timed out",
                    ),
                })?
                .map_err(|source| SlmError::Connect {
                    endpoint: endpoint.clone(),
                    source,
                })?;

            stream_http_sse_over(stream, &endpoint, &request, token_tx).await
        })
    }
}

/// Sends an HTTP/1.1 `POST /completion` streaming SSE request over any async byte stream
/// (`TcpStream` in production, `tokio::io::duplex` in sandboxed tests) and forwards tokens.
pub async fn stream_http_sse_over<S>(
    stream: S,
    endpoint: &str,
    request: &SlmRequest,
    token_tx: mpsc::Sender<String>,
) -> Result<(), SlmError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let body = serde_json::json!({
        "prompt": request.prompt,
        "grammar": request.grammar,
        "stream": true,
        "n_predict": request.max_tokens,
        "temperature": request.temperature,
        "cache_prompt": true,
    })
    .to_string();

    let http_req = format!(
        "POST /completion HTTP/1.1\r\nHost: {endpoint}\r\nContent-Type: application/json\r\nAccept: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );

    let (read_half, mut write_half) = tokio::io::split(stream);
    write_half.write_all(http_req.as_bytes()).await?;
    write_half.flush().await?;

    let mut reader = BufReader::new(read_half);

    // Parse HTTP status line
    let mut status_line = String::new();
    reader.read_line(&mut status_line).await?;
    let status_code = parse_http_status_code(&status_line).unwrap_or(500);

    // Drain HTTP response headers
    loop {
        let mut header = String::new();
        let n = reader.read_line(&mut header).await?;
        if n == 0 || header == "\r\n" || header == "\n" {
            break;
        }
    }

    if status_code >= 400 {
        let mut err_body = String::new();
        let mut line = String::new();
        while reader.read_line(&mut line).await? > 0 {
            err_body.push_str(&line);
            line.clear();
            if err_body.len() > 2048 {
                break;
            }
        }
        return Err(SlmError::HttpStatus {
            status: status_code,
            body: err_body,
        });
    }

    // Read SSE lines (`data: {"content":"...","stop":false}`)
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if let Some(json_part) = trimmed.strip_prefix("data:") {
            let payload = json_part.trim();
            if payload.is_empty() || payload == "[DONE]" {
                break;
            }
            if let Ok(chunk) = serde_json::from_str::<LlamaSseChunk>(payload) {
                if !chunk.content.is_empty() && token_tx.send(chunk.content).await.is_err() {
                    break;
                }
                if chunk.stop {
                    break;
                }
            }
        }
    }

    Ok(())
}

fn parse_http_status_code(status_line: &str) -> Option<u16> {
    status_line.split_whitespace().nth(1)?.parse::<u16>().ok()
}

/// Deterministic token-streaming mock backend for fast offline tests.
#[derive(Debug, Clone)]
pub struct MockSlmBackend {
    pub tokens: Vec<String>,
    pub per_token_delay: Duration,
    pub initial_delay: Duration,
}

impl MockSlmBackend {
    #[must_use]
    pub fn from_tokens(tokens: Vec<String>, per_token_delay: Duration) -> Self {
        Self {
            tokens,
            per_token_delay,
            initial_delay: Duration::ZERO,
        }
    }

    #[must_use]
    pub fn with_initial_delay(mut self, delay: Duration) -> Self {
        self.initial_delay = delay;
        self
    }
}

impl SlmBackend for MockSlmBackend {
    fn stream_completion<'a>(
        &'a self,
        _request: SlmRequest,
        token_tx: mpsc::Sender<String>,
    ) -> BoxSlmFuture<'a, Result<(), SlmError>> {
        Box::pin(async move {
            if !self.initial_delay.is_zero() {
                tokio::time::sleep(self.initial_delay).await;
            }
            for tok in &self.tokens {
                if !self.per_token_delay.is_zero() {
                    tokio::time::sleep(self.per_token_delay).await;
                }
                if token_tx.send(tok.clone()).await.is_err() {
                    break;
                }
            }
            Ok(())
        })
    }
}

/// Dual-Path Reflex SLM Engine combining Dual GBNF Grammar with incremental voice streaming.
pub struct ReflexSlmEngine {
    backend: Arc<dyn SlmBackend>,
}

impl ReflexSlmEngine {
    #[must_use]
    pub fn new(backend: Arc<dyn SlmBackend>) -> Self {
        Self { backend }
    }

    /// Streams inference from the configured [`SlmBackend`], forwarding incremental
    /// [`VoiceEvent::AudioFiller`] (on `/think`) and [`VoiceEvent::SpeakChunk`] (on `"speech"`
    /// clauses) onto `voice_tx` immediately as tokens arrive.
    pub async fn infer_streaming(
        &self,
        session_id: &str,
        system_prompt: &str,
        user_intent: &str,
        mode: ThinkingMode,
        language: &str,
        voice_tx: Option<mpsc::Sender<VoiceEvent>>,
    ) -> Result<SlmTurnResult, SlmError> {
        let started = Instant::now();
        let mut filler_latency_ms = None;

        // Slow-Path (/think) MUST emit < 150 ms AudioFiller BEFORE awaiting deep reasoning!
        if mode == ThinkingMode::SlowThink {
            let phrase = if language.eq_ignore_ascii_case("en") {
                DEFAULT_SLOW_PATH_FILLER_EN
            } else {
                DEFAULT_SLOW_PATH_FILLER_ID
            };
            let filler = VoiceEvent::AudioFiller {
                session_id: session_id.to_string(),
                phrase: phrase.to_string(),
                language: language.to_string(),
                latency_budget_ms: 150,
            };
            if let Some(ref tx) = voice_tx {
                let _ = tx.send(filler).await;
            }
            filler_latency_ms = Some(started.elapsed().as_millis() as u64);
        }

        let decorated_user = decorate_prompt(user_intent, mode);
        let full_prompt = format!("{system_prompt}\n\nUSER:\n{decorated_user}\n\nASSISTANT:\n");
        let req = SlmRequest {
            prompt: full_prompt,
            grammar: mode.gbnf_grammar().to_string(),
            mode,
            max_tokens: match mode {
                ThinkingMode::FastNoThink => 512,
                ThinkingMode::SlowThink => 2048,
            },
            temperature: match mode {
                ThinkingMode::FastNoThink => 0.15,
                ThinkingMode::SlowThink => 0.35,
            },
        };

        let (tok_tx, mut tok_rx) = mpsc::channel::<String>(64);
        let backend = Arc::clone(&self.backend);
        let stream_task = tokio::spawn(async move { backend.stream_completion(req, tok_tx).await });

        let mut extractor = SpeechStreamExtractor::new(mode);
        let mut first_speech_latency_ms: Option<u64> = None;

        while let Some(token) = tok_rx.recv().await {
            let clauses = extractor.push_token(&token);
            for clause in clauses {
                if first_speech_latency_ms.is_none() && !clause.text.is_empty() {
                    first_speech_latency_ms = Some(started.elapsed().as_millis() as u64);
                }
                if let Some(ref tx) = voice_tx {
                    let _ = tx
                        .send(VoiceEvent::SpeakChunk {
                            session_id: session_id.to_string(),
                            chunk_index: clause.chunk_index,
                            text: clause.text,
                            language: language.to_string(),
                            is_final: clause.is_final_speech,
                        })
                        .await;
                }
            }
        }

        let backend_res = stream_task
            .await
            .map_err(|e| SlmError::Backend(format!("stream task join error: {e}")))?;
        backend_res?;

        let parsed = extractor.finalize()?;
        let total_latency_ms = started.elapsed().as_millis() as u64;

        Ok(SlmTurnResult {
            session_id: session_id.to_string(),
            mode,
            thinking: parsed.thinking,
            speech: parsed.speech,
            tool_calls: parsed.tool_calls,
            first_speech_latency_ms,
            filler_latency_ms,
            total_latency_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fast_path_no_think_streams_speech_first_under_350ms() {
        let backend = Arc::new(MockSlmBackend::from_tokens(
            vec![
                "{\"speech\": \"Siap, ".to_string(),
                "volume saya naikkan sekarang.".to_string(),
                "\", \"tool_calls\": [".to_string(),
                "{\"tool\": \"SysControl\", \"args\": {\"subsystem\": \"audio\", \"value\": 80}}".to_string(),
                "]}".to_string(),
            ],
            Duration::from_millis(8),
        ));
        let engine = ReflexSlmEngine::new(backend);
        let (voice_tx, mut voice_rx) = mpsc::channel(16);

        let result = engine
            .infer_streaming(
                "sess-fast",
                "SYSTEM",
                "Naikkan volume ke 80%",
                ThinkingMode::FastNoThink,
                "id",
                Some(voice_tx),
            )
            .await
            .expect("fast path ok");

        assert!(result.filler_latency_ms.is_none());
        let first_ms = result.first_speech_latency_ms.expect("first speech ms");
        assert!(
            first_ms < 350,
            "expected first speech < 350 ms, got {first_ms} ms"
        );
        assert_eq!(result.tool_calls.len(), 1);

        let first_event = voice_rx.recv().await.expect("voice event");
        match first_event {
            VoiceEvent::SpeakChunk { text, .. } => assert!(text.contains("volume")),
            other => panic!("expected SpeakChunk first, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn slow_path_think_emits_filler_under_150ms_and_parses_think_block() {
        let backend = Arc::new(
            MockSlmBackend::from_tokens(
                vec![
                    "<think>".to_string(),
                    "Perlu 2 langkah: fokus aplikasi lalu klik ekspor.".to_string(),
                    "</think>\n".to_string(),
                    "{\"speech\": \"Selesai dianalisis, saya jalankan sekarang.\", ".to_string(),
                    "\"tool_calls\": [{\"tool\": \"UiReadTree\", \"args\": {\"max_nodes\": 120}}]}".to_string(),
                ],
                Duration::from_millis(10),
            )
            .with_initial_delay(Duration::from_millis(40)),
        );
        let engine = ReflexSlmEngine::new(backend);
        let (voice_tx, mut voice_rx) = mpsc::channel(16);

        let result = engine
            .infer_streaming(
                "sess-slow",
                "SYSTEM",
                "Rencanakan ekspor dokumen multi-langkah",
                ThinkingMode::SlowThink,
                "id",
                Some(voice_tx),
            )
            .await
            .expect("slow path ok");

        let filler_ms = result.filler_latency_ms.expect("filler latency");
        assert!(
            filler_ms < 150,
            "expected filler < 150 ms, got {filler_ms} ms"
        );
        assert!(result
            .thinking
            .as_deref()
            .unwrap()
            .contains("Perlu 2 langkah"));
        assert_eq!(result.tool_calls.len(), 1);

        // First emitted voice event MUST be AudioFiller before any SpeakChunk
        let first = voice_rx.recv().await.expect("filler event");
        assert!(matches!(first, VoiceEvent::AudioFiller { .. }));
        let second = voice_rx.recv().await.expect("speech event");
        assert!(matches!(second, VoiceEvent::SpeakChunk { .. }));
    }

    #[tokio::test]
    async fn llama_server_http_sse_client_streams_over_async_transport() {
        let (client_stream, mut server_stream) = tokio::io::duplex(8192);

        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(&mut server_stream);
            let mut line = String::new();
            let mut content_len = 0usize;
            loop {
                line.clear();
                let n = reader.read_line(&mut line).await.unwrap();
                if n == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_len];
            use tokio::io::AsyncReadExt;
            let _ = reader.read_exact(&mut body).await;
            let req_json: serde_json::Value = serde_json::from_slice(&body).expect("json body");
            assert_eq!(req_json["stream"], true);
            assert!(req_json["grammar"].as_str().unwrap().contains("json-obj"));

            let resp = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Connection: close\r\n\r\n",
                "data: {\"content\":\"{\\\"speech\\\":\\\"Halo dari llama-server!\\\",\",\"stop\":false}\n\n",
                "data: {\"content\":\"\\\"tool_calls\\\":[]}\",\"stop\":true}\n\n"
            );
            server_stream.write_all(resp.as_bytes()).await.unwrap();
            server_stream.shutdown().await.unwrap();
        });

        let req = SlmRequest {
            prompt: "Halo\n/no_think".to_string(),
            grammar: ThinkingMode::FastNoThink.gbnf_grammar().to_string(),
            mode: ThinkingMode::FastNoThink,
            max_tokens: 128,
            temperature: 0.15,
        };
        let (tok_tx, mut tok_rx) = mpsc::channel(16);
        stream_http_sse_over(client_stream, "127.0.0.1:11435", &req, tok_tx)
            .await
            .expect("sse stream ok");

        let mut extractor = SpeechStreamExtractor::new(ThinkingMode::FastNoThink);
        while let Some(tok) = tok_rx.recv().await {
            extractor.push_token(&tok);
        }
        let parsed = extractor.finalize().expect("parse sse output");
        assert_eq!(parsed.speech, "Halo dari llama-server!");
        assert!(parsed.tool_calls.is_empty());
        server.await.unwrap();
    }
}
