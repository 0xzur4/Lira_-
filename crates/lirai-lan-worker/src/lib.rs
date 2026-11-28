//! **Lirai OS LAN Offload Worker** (`lirai-lan-worker`)
//!
//! Optional peer worker for RTX/Workstation PCs on local Wi-Fi/LAN (Section 5 & Step 7):
//! - RFC 6762/6763 mDNS-SD service beacon & peer discovery (`_lirai-infer._tcp.local`) with TTL expiry
//! - HMAC-SHA256 shared pairing token authentication with timestamp-skew & replay protection
//! - Framed (`lirai_proto::FrameCodec`) async streaming inference server forwarding to `llama-server`
//!   (`127.0.0.1:11435`) or any custom [`InferenceBackend`].

pub mod auth;
pub mod backend;
pub mod mdns;
pub mod protocol;
pub mod server;

pub use auth::{AuthError, PairingAuth, DEFAULT_AUTH_SKEW_MS};
pub use backend::{
    parse_llama_sse_line, BackendError, InferenceBackend, LlamaServerBackend, SseTokenEvent,
    TokenDelta,
};
pub use mdns::{
    decode_mdns_announcement, encode_mdns_announcement, encode_mdns_query, MdnsBeacon, MdnsError,
    PeerEntry, PeerTable,
};
pub use protocol::{
    InferenceRequest, LanPeerInfo, LanRequest, LanResponse, DEFAULT_LLAMA_SERVER_ADDR,
    DEFAULT_OFFLOAD_PORT, MDNS_MULTICAST_ADDR, MDNS_PORT, MDNS_SERVICE_TYPE,
};
pub use server::{handle_connection, LanOffloadClient, LanOffloadServer, OffloadError};
