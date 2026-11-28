//! Shared protocol contracts, security models, WCAG theme tokens, socket path resolution,
//! and cross-platform async length-prefixed JSON IPC for **Lirai OS v2.1**.

pub mod hardware;
pub mod hud;
pub mod ipc;
pub mod paths;
pub mod security;
pub mod theme;
pub mod tool;
pub mod voice;

pub use hardware::{AiModeState, HardwareCompatBadge, HardwareProfile, HardwareSnapshot};
pub use hud::{
    HudEvent, LiveActionStep, LiveActionStepStatus, PhysicalNonce, Ring3PermissionPrompt,
    SessionControlAction, DEFAULT_NONCE_TTL_MS,
};
pub use ipc::{FrameCodec, IpcError, IpcListener, IpcReadHalf, IpcStream, IpcWriteHalf, MAX_FRAME_SIZE};
pub use paths::{
    SocketPaths, DEFAULT_AGENT_SYSTEM_PATH, DEFAULT_PRIVILEGED_SOCKET, DEFAULT_SECLAB_SCOPE_PATH,
    DEFAULT_SECLAB_SUBVOL_MOUNT, DEFAULT_SNAPSHOTS_DIR, DEFAULT_STATE_SUBVOL_MOUNT,
};
pub use security::{
    BtrfsSnapshotManifest, PrivilegedRequest, PrivilegedResponse, SecLabMode, SecLabScope,
    SecurityEvent, SecuritySeverity,
};
pub use theme::{
    parse_hex_rgb, relative_luminance, wcag_contrast_ratio, ThemeTokens, WCAG_AA_MIN_RATIO,
};
pub use tool::{
    RingLevel, TaintContext, ToolCall, ToolRequest, ToolResponse, ToolStatus, VisualClarification,
};
pub use voice::{HumanYieldSignal, VoiceEvent, YieldTrigger};
