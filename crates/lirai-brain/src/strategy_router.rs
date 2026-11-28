//! Adaptive Strategy Router (`reflex_local`, `strategy_local`, `lan_offload`, `cloud`)
//! with Pure OS Mode short-circuit and Taint-safe LAN/Cloud guards (Section 4.3 & Step 7).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use lirai_proto::{FrameCodec, TaintContext};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use uuid::Uuid;

use crate::grammar::ThinkingMode;

type HmacSha256 = Hmac<Sha256>;

/// Canonical routing destination matching `action_sessions.brain_path` (Section 4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrainPath {
    ReflexLocal,
    StrategyLocal,
    LanOffload,
    Cloud,
}

impl BrainPath {
    /// Exact SQLite string stored in `action_sessions.brain_path`.
    #[must_use]
    pub const fn as_db_str(self) -> &'static str {
        match self {
            Self::ReflexLocal => "reflex_local",
            Self::StrategyLocal => "strategy_local",
            Self::LanOffload => "lan_offload",
            Self::Cloud => "cloud",
        }
    }
}

/// Discovered RTX / high-VRAM LAN peer advertised by `lirai-lan-worker` (`_lirai-infer._tcp.local`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanOffloadPeer {
    pub peer_id: String,
    pub endpoint: String,
    pub gpu_model: String,
    pub free_vram_mb: u64,
    pub active_model: String,
    pub last_seen_ms: u64,
    pub ttl_ms: u64,
}

impl LanOffloadPeer {
    #[must_use]
    pub fn is_alive(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.last_seen_ms) <= self.ttl_ms
    }
}

/// Optional cloud inference configuration (off by default — 100% local-first).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CloudFallbackConfig {
    pub enabled: bool,
    pub endpoint: Option<String>,
    pub model_name: Option<String>,
}

/// Decision produced by [`StrategyRouter::route`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RouteDecision {
    /// Short-circuit when `os_settings.ai_enabled == false` (Pure OS Mode).
    DisabledPureOs { reason: String },
    /// Execute locally on `llama-server` / `bitnet.cpp`.
    Local {
        path: BrainPath,
        thinking_mode: ThinkingMode,
        reason: String,
    },
    /// Offload complex reasoning to an authenticated RTX peer on the local Wi-Fi/LAN.
    LanOffload {
        peer: LanOffloadPeer,
        thinking_mode: ThinkingMode,
        reason: String,
    },
    /// Optional user-enabled cloud fallback (strictly forbidden when `taint.is_tainted == true`).
    Cloud {
        endpoint: String,
        model_name: String,
        thinking_mode: ThinkingMode,
        reason: String,
    },
}

/// Wire payload for `{"op":"infer","payload":{...}}` aligned byte-for-byte with
/// `lirai-lan-worker`'s `protocol::InferenceRequest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LanInferencePayload {
    pub request_id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grammar: Option<String>,
    #[serde(default)]
    pub thinking_mode: bool,
    pub max_tokens: u32,
    pub temperature: f32,
    pub stream: bool,
}

/// Framed client-to-worker requests matching `crates/lirai-lan-worker/src/protocol.rs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "payload", rename_all = "snake_case")]
pub enum LanWireRequest {
    Authenticate {
        client_id: String,
        nonce: String,
        timestamp_ms: u64,
        hmac_hex: String,
    },
    Infer(LanInferencePayload),
    Status,
    Ping,
}

/// Framed worker-to-client responses matching `crates/lirai-lan-worker/src/protocol.rs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", content = "payload", rename_all = "snake_case")]
pub enum LanWireResponse {
    AuthOk {
        worker_id: String,
        gpu_model: String,
        active_model: String,
        vram_free_mb: u64,
    },
    AuthDenied {
        reason: String,
    },
    TokenChunk {
        request_id: String,
        index: u32,
        token: String,
        is_thinking: bool,
        is_final: bool,
    },
    InferenceDone {
        request_id: String,
        total_tokens: u32,
        elapsed_ms: u64,
        model_used: String,
    },
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        message: String,
    },
}

/// Aggregated result returned after completing the 2-step LAN offload handshake + token stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanOffloadResponse {
    pub ok: bool,
    pub worker_id: String,
    pub model_used: String,
    pub output_text: String,
    pub total_tokens: u32,
    pub elapsed_ms: u64,
    pub error: Option<String>,
}

#[derive(Debug, Error)]
pub enum RouterError {
    #[error("LAN offload peer '{endpoint}' unreachable: {source}")]
    LanConnect {
        endpoint: String,
        #[source]
        source: std::io::Error,
    },
    #[error("LAN offload framing error: {0}")]
    Ipc(#[from] lirai_proto::IpcError),
    #[error("LAN offload authentication denied: {0}")]
    LanAuthDenied(String),
    #[error("LAN offload denied or failed: {0}")]
    LanRejected(String),
}

/// Intent classifier & destination router across local reflex, local strategy, LAN offload, and cloud.
pub struct StrategyRouter {
    lan_offload_enabled: Mutex<bool>,
    lan_peers: Mutex<HashMap<String, LanOffloadPeer>>,
    cloud: Mutex<CloudFallbackConfig>,
}

impl Default for StrategyRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl StrategyRouter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            lan_offload_enabled: Mutex::new(true),
            lan_peers: Mutex::new(HashMap::new()),
            cloud: Mutex::new(CloudFallbackConfig::default()),
        }
    }

    pub fn set_lan_offload_enabled(&self, enabled: bool) {
        if let Ok(mut g) = self.lan_offload_enabled.lock() {
            *g = enabled;
        }
    }

    pub fn configure_cloud(&self, cfg: CloudFallbackConfig) {
        if let Ok(mut g) = self.cloud.lock() {
            *g = cfg;
        }
    }

    /// Registers or refreshes a LAN offload worker peer discovered via mDNS/UDP beacon.
    pub fn register_lan_peer(&self, peer: LanOffloadPeer) {
        if let Ok(mut map) = self.lan_peers.lock() {
            map.insert(peer.peer_id.clone(), peer);
        }
    }

    /// Purges expired LAN peers and returns the currently healthy peer with highest free VRAM.
    #[must_use]
    pub fn best_healthy_lan_peer(&self, now_ms: u64) -> Option<LanOffloadPeer> {
        let mut map = self.lan_peers.lock().ok()?;
        map.retain(|_, peer| peer.is_alive(now_ms));
        map.values()
            .max_by_key(|p| p.free_vram_mb)
            .cloned()
    }

    /// Routes `user_intent` cleanly:
    /// 1. Short-circuits immediately if `ai_enabled == false` (Pure OS Mode).
    /// 2. Classifies simple 1–2 step reflex commands -> `ReflexLocal` (`/no_think`).
    /// 3. For complex / multi-step / analytical intents -> prefers healthy `LanOffload` peer if
    ///    enabled and available, otherwise `StrategyLocal` (`/think`), or optional `Cloud` ONLY if
    ///    untainted and explicitly requested/enabled.
    #[must_use]
    pub fn route(
        &self,
        ai_enabled: bool,
        user_intent: &str,
        taint: &TaintContext,
        prefer_cloud: bool,
    ) -> RouteDecision {
        if !ai_enabled {
            return RouteDecision::DisabledPureOs {
                reason: "Pure OS Mode active (os_settings.ai_enabled = false)".to_string(),
            };
        }

        let complex = is_complex_strategy_intent(user_intent);
        if !complex {
            return RouteDecision::Local {
                path: BrainPath::ReflexLocal,
                thinking_mode: ThinkingMode::FastNoThink,
                reason: "Single-step reflex command routed to Fast-Path /no_think (< 350 ms)"
                    .to_string(),
            };
        }

        // Complex intent: consider healthy RTX LAN Offload peer first if enabled
        let lan_allowed = self
            .lan_offload_enabled
            .lock()
            .map(|g| *g)
            .unwrap_or(false);
        if lan_allowed {
            if let Some(peer) = self.best_healthy_lan_peer(now_unix_ms()) {
                return RouteDecision::LanOffload {
                    peer,
                    thinking_mode: ThinkingMode::SlowThink,
                    reason: "Complex reasoning offloaded to healthy LAN RTX worker".to_string(),
                };
            }
        }

        // Optional Cloud fallback — STRICTLY blocked if session is TAINTED (AGENT_SYSTEM Rule #4!)
        if prefer_cloud && !taint.is_tainted {
            if let Ok(cfg) = self.cloud.lock() {
                if cfg.enabled {
                    if let Some(ref ep) = cfg.endpoint {
                        return RouteDecision::Cloud {
                            endpoint: ep.clone(),
                            model_name: cfg
                                .model_name
                                .clone()
                                .unwrap_or_else(|| "cloud-default".to_string()),
                            thinking_mode: ThinkingMode::SlowThink,
                            reason: "Untainted complex intent routed to configured Cloud endpoint"
                                .to_string(),
                        };
                    }
                }
            }
        }

        RouteDecision::Local {
            path: BrainPath::StrategyLocal,
            thinking_mode: ThinkingMode::SlowThink,
            reason: "Multi-step/analytical intent routed to local Slow-Path /think".to_string(),
        }
    }
}

/// Computes the canonical `lirai-lan-worker` HMAC-SHA256 pairing signature over
/// `"lirai-lan-v1:{client_id}:{nonce}:{timestamp_ms}"`.
#[must_use]
pub fn sign_lan_auth(
    client_id: &str,
    nonce: &str,
    timestamp_ms: u64,
    shared_secret: &[u8],
) -> String {
    let mut mac =
        HmacSha256::new_from_slice(shared_secret).expect("HMAC-SHA256 accepts any key length");
    let canonical = format!("lirai-lan-v1:{client_id}:{nonce}:{timestamp_ms}");
    mac.update(canonical.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Verifies a `lirai-lan-worker` HMAC-SHA256 pairing tag in constant time.
#[must_use]
pub fn verify_lan_auth_hmac(
    client_id: &str,
    nonce: &str,
    timestamp_ms: u64,
    hmac_hex: &str,
    shared_secret: &[u8],
) -> bool {
    let expected = sign_lan_auth(client_id, nonce, timestamp_ms, shared_secret);
    let Ok(provided_bytes) = hex::decode(hmac_hex) else {
        return false;
    };
    let Ok(expected_bytes) = hex::decode(&expected) else {
        return false;
    };
    provided_bytes.len() == expected_bytes.len()
        && bool::from(provided_bytes.ct_eq(&expected_bytes))
}

/// Executes `lirai-lan-worker`'s 2-step `FrameCodec` offload protocol over any async byte stream
/// (`TcpStream` in production, `tokio::io::duplex` in sandboxed tests):
///
/// 1. Send `{"op":"authenticate","payload":{"client_id","nonce","timestamp_ms","hmac_hex"}}`
///    signed over `"lirai-lan-v1:{client_id}:{nonce}:{timestamp_ms}"` with a fresh UUIDv4 nonce,
///    and require `{"event":"auth_ok",...}`.
/// 2. Send `{"op":"infer","payload":{...,"stream":true}}` and concatenate streamed
///    `{"event":"token_chunk",...}` tokens until `{"event":"inference_done",...}`.
#[allow(clippy::too_many_arguments)]
pub async fn send_lan_offload_over<S>(
    stream: &mut S,
    client_id: &str,
    session_id: &str,
    model: Option<&str>,
    prompt: &str,
    grammar: Option<&str>,
    mode: ThinkingMode,
    max_tokens: u32,
    temperature: f32,
    shared_secret: &[u8],
) -> Result<LanOffloadResponse, RouterError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let codec = FrameCodec::new();

    // Step 1: Authenticate with fresh UUIDv4 nonce + HMAC-SHA256 over canonical v1 payload
    let nonce = Uuid::new_v4().simple().to_string();
    let timestamp_ms = now_unix_ms();
    let hmac_hex = sign_lan_auth(client_id, &nonce, timestamp_ms, shared_secret);
    let auth_req = LanWireRequest::Authenticate {
        client_id: client_id.to_string(),
        nonce,
        timestamp_ms,
        hmac_hex,
    };
    codec.write_frame(stream, &auth_req).await?;

    let worker_id = match codec.read_frame::<_, LanWireResponse>(stream).await? {
        LanWireResponse::AuthOk { worker_id, .. } => worker_id,
        LanWireResponse::AuthDenied { reason } => return Err(RouterError::LanAuthDenied(reason)),
        LanWireResponse::Error { message, .. } => return Err(RouterError::LanRejected(message)),
        other => {
            return Err(RouterError::LanRejected(format!(
                "unexpected handshake response from LAN worker: {other:?}"
            )));
        }
    };

    // Step 2: Send streaming Infer request and collect TokenChunk frames until InferenceDone
    let request_id = format!("req-{}", Uuid::new_v4().simple());
    let grammar_opt = grammar
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(String::from);
    let infer_req = LanWireRequest::Infer(LanInferencePayload {
        request_id: request_id.clone(),
        session_id: session_id.to_string(),
        model: model.map(String::from),
        prompt: prompt.to_string(),
        grammar: grammar_opt,
        thinking_mode: mode == ThinkingMode::SlowThink,
        max_tokens,
        temperature,
        stream: true,
    });
    codec.write_frame(stream, &infer_req).await?;

    let mut output_text = String::new();
    let mut streamed_tokens: u32 = 0;

    loop {
        match codec.read_frame::<_, LanWireResponse>(stream).await? {
            LanWireResponse::TokenChunk { token, .. } => {
                output_text.push_str(&token);
                streamed_tokens = streamed_tokens.saturating_add(1);
            }
            LanWireResponse::InferenceDone {
                total_tokens,
                elapsed_ms,
                model_used,
                ..
            } => {
                return Ok(LanOffloadResponse {
                    ok: true,
                    worker_id,
                    model_used,
                    output_text,
                    total_tokens: total_tokens.max(streamed_tokens),
                    elapsed_ms,
                    error: None,
                });
            }
            LanWireResponse::AuthDenied { reason } => {
                return Err(RouterError::LanAuthDenied(reason));
            }
            LanWireResponse::Error { message, .. } => {
                return Err(RouterError::LanRejected(message));
            }
            other => {
                return Err(RouterError::LanRejected(format!(
                    "unexpected response during LAN inference stream: {other:?}"
                )));
            }
        }
    }
}

/// Connects to a `lirai-lan-worker` TCP endpoint and executes the authenticated 2-step streaming
/// inference offload protocol.
pub async fn send_lan_offload_request(
    peer_endpoint: &str,
    session_id: &str,
    prompt: &str,
    grammar: &str,
    mode: ThinkingMode,
    shared_secret: &[u8],
) -> Result<LanOffloadResponse, RouterError> {
    let addr: SocketAddr = peer_endpoint.parse().map_err(|e| RouterError::LanConnect {
        endpoint: peer_endpoint.to_string(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidInput, e),
    })?;

    let mut stream = tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(addr))
        .await
        .map_err(|_| RouterError::LanConnect {
            endpoint: peer_endpoint.to_string(),
            source: std::io::Error::new(std::io::ErrorKind::TimedOut, "LAN connect timed out"),
        })?
        .map_err(|source| RouterError::LanConnect {
            endpoint: peer_endpoint.to_string(),
            source,
        })?;
    let _ = stream.set_nodelay(true);

    let max_tokens = match mode {
        ThinkingMode::FastNoThink => 512,
        ThinkingMode::SlowThink => 2048,
    };
    let temperature = match mode {
        ThinkingMode::FastNoThink => 0.15,
        ThinkingMode::SlowThink => 0.35,
    };

    send_lan_offload_over(
        &mut stream,
        "lirai-brain",
        session_id,
        None,
        prompt,
        Some(grammar),
        mode,
        max_tokens,
        temperature,
        shared_secret,
    )
    .await
}

/// Classifies whether an intent warrants Slow-Path `/think` strategy planning vs Fast-Path reflex.
#[must_use]
pub fn is_complex_strategy_intent(intent: &str) -> bool {
    let lower = intent.trim().to_ascii_lowercase();
    if lower.split_whitespace().count() >= 18 {
        return true;
    }

    const STRATEGY_KEYWORDS: &[&str] = &[
        "analisis",
        "analyze",
        "rencana",
        "plan",
        "audit",
        "seclab",
        "pentest",
        "bandingkan",
        "compare",
        "debug",
        "refactor",
        "arsitektur",
        "multi-step",
        "lintas aplikasi",
        "langkah",
        "lalu ",
        "kemudian ",
        "setelah itu",
        "and then",
        "workflow",
        "ekspor pdf lalu",
    ];

    STRATEGY_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

#[must_use]
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_pure_os_reflex_strategy_lan_and_blocks_tainted_cloud() {
        let router = StrategyRouter::new();
        let clean = TaintContext::clean();

        // 1. Pure OS Mode short-circuits cleanly
        let off = router.route(false, "Ubah tema ke gelap", &clean, false);
        assert!(matches!(off, RouteDecision::DisabledPureOs { .. }));

        // 2. Simple command -> ReflexLocal /no_think
        let fast = router.route(true, "Naikkan volume ke 70%", &clean, false);
        assert!(matches!(
            fast,
            RouteDecision::Local {
                path: BrainPath::ReflexLocal,
                thinking_mode: ThinkingMode::FastNoThink,
                ..
            }
        ));

        // 3. Complex command without LAN peer -> StrategyLocal /think
        let slow = router.route(
            true,
            "Analisis log firewall lalu buat rencana audit SecLab",
            &clean,
            false,
        );
        assert!(matches!(
            slow,
            RouteDecision::Local {
                path: BrainPath::StrategyLocal,
                thinking_mode: ThinkingMode::SlowThink,
                ..
            }
        ));

        // 4. Complex command with healthy LAN RTX peer -> LanOffload
        router.register_lan_peer(LanOffloadPeer {
            peer_id: "rtx-4090-node".to_string(),
            endpoint: "192.168.1.42:11436".to_string(),
            gpu_model: "NVIDIA RTX 4090".to_string(),
            free_vram_mb: 21_500,
            active_model: "Qwen3-30B-A3B-Q4_K_M".to_string(),
            last_seen_ms: now_unix_ms(),
            ttl_ms: 30_000,
        });
        let lan = router.route(
            true,
            "Bandingkan laporan keuangan lalu ekspor ringkasan",
            &clean,
            false,
        );
        assert!(matches!(lan, RouteDecision::LanOffload { .. }));

        // 5. Tainted session MUST NEVER route to Cloud even when prefer_cloud = true
        router.set_lan_offload_enabled(false);
        router.configure_cloud(CloudFallbackConfig {
            enabled: true,
            endpoint: Some("https://api.example.invalid/v1".to_string()),
            model_name: Some("cloud-pro".to_string()),
        });
        let tainted = TaintContext::tainted(vec!["web:https://untrusted.test".to_string()]);
        let blocked_cloud = router.route(
            true,
            "Analisis PDF ini dan buat ringkasan",
            &tainted,
            true,
        );
        assert!(matches!(
            blocked_cloud,
            RouteDecision::Local {
                path: BrainPath::StrategyLocal,
                ..
            }
        ));

        // Untainted session with prefer_cloud = true CAN use Cloud
        let allowed_cloud = router.route(
            true,
            "Analisis arsitektur ini dan buat ringkasan",
            &clean,
            true,
        );
        assert!(matches!(allowed_cloud, RouteDecision::Cloud { .. }));
    }

    #[tokio::test]
    async fn authenticated_lan_offload_framed_roundtrip_and_hmac_rejection() {
        let secret = b"lirai-lan-pairing-secret";

        // 1. Valid 2-step handshake (authenticate -> auth_ok -> infer -> token_chunk* -> inference_done)
        let (mut client_stream, mut server_stream) = tokio::io::duplex(8192);
        let srv_secret = secret.to_vec();
        let server = tokio::spawn(async move {
            let codec = FrameCodec::new();

            // Verify exact wire JSON schema of Step 1: {"op":"authenticate","payload":{...}}
            let raw_auth: serde_json::Value = codec.read_frame(&mut server_stream).await.unwrap();
            assert_eq!(raw_auth["op"], "authenticate");
            let p = &raw_auth["payload"];
            let client_id = p["client_id"].as_str().unwrap();
            let nonce = p["nonce"].as_str().unwrap();
            let timestamp_ms = p["timestamp_ms"].as_u64().unwrap();
            let hmac_hex = p["hmac_hex"].as_str().unwrap();
            assert!(!nonce.is_empty());
            assert!(verify_lan_auth_hmac(
                client_id,
                nonce,
                timestamp_ms,
                hmac_hex,
                &srv_secret
            ));

            codec
                .write_frame(
                    &mut server_stream,
                    &LanWireResponse::AuthOk {
                        worker_id: "rtx-4090-node".to_string(),
                        gpu_model: "NVIDIA RTX 4090".to_string(),
                        active_model: "Qwen3-30B-A3B-Q4_K_M".to_string(),
                        vram_free_mb: 21_500,
                    },
                )
                .await
                .unwrap();

            // Verify exact wire JSON schema of Step 2: {"op":"infer","payload":{...}}
            let raw_infer: serde_json::Value = codec.read_frame(&mut server_stream).await.unwrap();
            assert_eq!(raw_infer["op"], "infer");
            let ip = &raw_infer["payload"];
            let req_id = ip["request_id"].as_str().unwrap().to_string();
            assert_eq!(ip["session_id"], "sess-lan");
            assert_eq!(ip["thinking_mode"], true);
            assert_eq!(ip["stream"], true);
            assert_eq!(ip["model"], "Qwen3-30B-A3B-Q4_K_M");

            // Stream multiple TokenChunk frames followed by InferenceDone
            let chunks = [
                ("{\"speech\":\"Selesai ", false),
                ("dari RTX LAN.\",", false),
                ("\"tool_calls\":[]}", false),
            ];
            for (idx, (tok, is_thinking)) in chunks.iter().enumerate() {
                codec
                    .write_frame(
                        &mut server_stream,
                        &LanWireResponse::TokenChunk {
                            request_id: req_id.clone(),
                            index: idx as u32,
                            token: (*tok).to_string(),
                            is_thinking: *is_thinking,
                            is_final: false,
                        },
                    )
                    .await
                    .unwrap();
            }
            codec
                .write_frame(
                    &mut server_stream,
                    &LanWireResponse::InferenceDone {
                        request_id: req_id,
                        total_tokens: chunks.len() as u32,
                        elapsed_ms: 42,
                        model_used: "Qwen3-30B-A3B-Q4_K_M".to_string(),
                    },
                )
                .await
                .unwrap();
        });

        let res = send_lan_offload_over(
            &mut client_stream,
            "lirai-brain-laptop",
            "sess-lan",
            Some("Qwen3-30B-A3B-Q4_K_M"),
            "Analisis proyek",
            Some(ThinkingMode::SlowThink.gbnf_grammar()),
            ThinkingMode::SlowThink,
            1024,
            0.35,
            secret,
        )
        .await
        .expect("2-step lan offload ok");
        assert!(res.ok);
        assert_eq!(res.worker_id, "rtx-4090-node");
        assert_eq!(res.model_used, "Qwen3-30B-A3B-Q4_K_M");
        assert_eq!(res.total_tokens, 3);
        assert_eq!(
            res.output_text,
            r#"{"speech":"Selesai dari RTX LAN.","tool_calls":[]}"#
        );
        server.await.unwrap();

        // 2. Wrong shared secret -> worker replies AuthDenied and client errors cleanly
        let (mut bad_client, mut bad_server) = tokio::io::duplex(4096);
        let srv_secret2 = secret.to_vec();
        let bad_srv = tokio::spawn(async move {
            let codec = FrameCodec::new();
            let req: LanWireRequest = codec.read_frame(&mut bad_server).await.unwrap();
            match req {
                LanWireRequest::Authenticate {
                    client_id,
                    nonce,
                    timestamp_ms,
                    hmac_hex,
                } => {
                    assert!(!verify_lan_auth_hmac(
                        &client_id,
                        &nonce,
                        timestamp_ms,
                        &hmac_hex,
                        &srv_secret2
                    ));
                    codec
                        .write_frame(
                            &mut bad_server,
                            &LanWireResponse::AuthDenied {
                                reason: "invalid HMAC-SHA256 pairing signature".to_string(),
                            },
                        )
                        .await
                        .unwrap();
                }
                other => panic!("expected Authenticate, got {other:?}"),
            }
        });

        let err = send_lan_offload_over(
            &mut bad_client,
            "lirai-brain-laptop",
            "sess-lan-bad",
            None,
            "Analisis proyek",
            None,
            ThinkingMode::SlowThink,
            512,
            0.35,
            b"wrong-secret",
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RouterError::LanAuthDenied(_)));
        bad_srv.await.unwrap();
    }
}
