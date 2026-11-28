use std::net::{Ipv4Addr, SocketAddr};

use serde::{Deserialize, Serialize};

/// mDNS-SD service type advertised by Lirai LAN inference workers (Section 5 & Step 7).
pub const MDNS_SERVICE_TYPE: &str = "_lirai-infer._tcp.local";

/// Standard IPv4 mDNS multicast group (`224.0.0.251`).
pub const MDNS_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);

/// Standard mDNS UDP port (`5353`).
pub const MDNS_PORT: u16 = 5353;

/// Default TCP port exposed by `lirai-lan-worker` for authenticated inference offload.
pub const DEFAULT_OFFLOAD_PORT: u16 = 11436;

/// Default local `llama-server` loopback endpoint (Section 2.3).
pub const DEFAULT_LLAMA_SERVER_ADDR: &str = "127.0.0.1:11435";

/// Advertised LAN offload worker metadata transmitted in mDNS-SD PTR/SRV/TXT/A records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanPeerInfo {
    pub worker_id: String,
    pub hostname: String,
    pub service_type: String,
    pub endpoint: SocketAddr,
    pub gpu_model: String,
    pub vram_total_mb: u64,
    pub vram_free_mb: u64,
    pub active_model: String,
    pub ttl_seconds: u32,
}

/// Inference offload request sent by a laptop's `lirai-brain` to a LAN RTX worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InferenceRequest {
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

/// Framed client-to-worker request messages (`lirai_proto::FrameCodec`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "payload", rename_all = "snake_case")]
pub enum LanRequest {
    Authenticate {
        client_id: String,
        nonce: String,
        timestamp_ms: u64,
        hmac_hex: String,
    },
    Infer(InferenceRequest),
    Status,
    Ping,
}

/// Framed worker-to-client response messages (`lirai_proto::FrameCodec`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", content = "payload", rename_all = "snake_case")]
pub enum LanResponse {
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
    WorkerStatus(LanPeerInfo),
    Pong {
        timestamp_ms: u64,
    },
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        message: String,
    },
}
