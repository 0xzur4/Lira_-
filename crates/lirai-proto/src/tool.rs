use serde::{Deserialize, Serialize};

/// Security ring level for every tool execution in Lirai OS (Section 4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RingLevel {
    /// Eksekusi langsung (read-only / non-mutating queries and safe window focus).
    Ring1ReadOnly,
    /// Wajib BTRFS RO Snapshot sebelum aksi pertama di sesi.
    Ring2MutatingSafe,
    /// Wajib One-Time Nonce dari klik fisik manusia di lirai-hud.
    Ring3PrivilegedCrit,
}

impl RingLevel {
    /// Numeric representation matching `action_steps.ring_level` in SQLite (Section 4.3).
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Ring1ReadOnly => 1,
            Self::Ring2MutatingSafe => 2,
            Self::Ring3PrivilegedCrit => 3,
        }
    }

    /// True if a read-only BTRFS snapshot is required before mutating filesystem state.
    #[must_use]
    pub const fn requires_btrfs_snapshot(self) -> bool {
        matches!(self, Self::Ring2MutatingSafe | Self::Ring3PrivilegedCrit)
    }

    /// True if a physical human click nonce from `lirai-hud` is mandatory.
    #[must_use]
    pub const fn requires_physical_nonce(self) -> bool {
        matches!(self, Self::Ring3PrivilegedCrit)
    }
}

/// Anti-prompt-injection provenance context attached to every tool request (Section 4.2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaintContext {
    pub is_tainted: bool,
    /// Untrusted data sources observed during the session, e.g.
    /// `["web:https://...", "pdf:/home/user/Downloads/x.pdf"]`.
    pub sources: Vec<String>,
}

impl TaintContext {
    /// Creates an untainted (trusted user-only) context.
    #[must_use]
    pub fn clean() -> Self {
        Self {
            is_tainted: false,
            sources: Vec::new(),
        }
    }

    /// Creates a tainted context with the given untrusted sources.
    #[must_use]
    pub fn tainted(sources: Vec<String>) -> Self {
        Self {
            is_tainted: true,
            sources,
        }
    }

    /// Marks the context as tainted and appends a new source identifier.
    pub fn mark_tainted(&mut self, source: impl Into<String>) {
        self.is_tainted = true;
        self.sources.push(source.into());
    }
}

/// Request envelope sent from `lirai-brain` to `lirai-core` or `lirai-privileged` (Section 4.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolRequest {
    pub session_id: String,
    pub step_index: u32,
    /// Control tier: `1` = OS API, `2` = AT-SPI2 UI Tree, `3` = Visual Mouse (`libei`).
    pub control_tier: u8,
    pub taint: TaintContext,
    /// Populated exclusively by `lirai-hud` after a real physical click for Ring 3 actions.
    pub physical_nonce: Option<String>,
    pub call: ToolCall,
}

/// Canonical 18-variant tool invocation union (Section 4.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tool", content = "args")]
pub enum ToolCall {
    // Tier 1: System, Window, Theme, App Hub, SecLab
    WmAction {
        action: String,
        target_window: Option<String>,
        layout: Option<String>,
    },
    SysControl {
        subsystem: String,
        value: serde_json::Value,
    },
    FsSemanticSearch {
        query: String,
        limit: u32,
    },
    FsOrganize {
        op: String,
        src: String,
        dst: Option<String>,
    },
    ThemeSet {
        tokens: serde_json::Value,
    },
    ThemeUndo,
    AppHub {
        action: String,
        app_id: String,
        bridge: String,
    },
    OsUndoSession {
        session_id: String,
    },
    SecLabControl {
        action: String,
        mode: String,
        scope_path: Option<String>,
    },
    // Tier 2: Structured Accessibility Tree
    UiReadTree {
        max_nodes: u16,
    },
    UiActNode {
        node_id: u16,
        action: String,
        text: Option<String>,
    },
    // Tier 3: Visual Grounding + libei Virtual Mouse/Keyboard
    VisionFind {
        description: String,
    },
    MouseMoveClick {
        x: i32,
        y: i32,
        button: String,
        double: bool,
    },
    MouseDrag {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
    },
    MouseScroll {
        delta_y: i32,
    },
    KeyTypeOrCombo {
        text: Option<String>,
        keys: Option<Vec<String>>,
    },
    // Ring 3 Critical
    FsPermanentDelete {
        paths: Vec<String>,
    },
    SysExecPrivileged {
        command: String,
        args: Vec<String>,
    },
}

impl ToolCall {
    /// Canonical tool identifier matching the serde `"tool"` tag name.
    #[must_use]
    pub const fn tool_name(&self) -> &'static str {
        match self {
            Self::WmAction { .. } => "WmAction",
            Self::SysControl { .. } => "SysControl",
            Self::FsSemanticSearch { .. } => "FsSemanticSearch",
            Self::FsOrganize { .. } => "FsOrganize",
            Self::ThemeSet { .. } => "ThemeSet",
            Self::ThemeUndo => "ThemeUndo",
            Self::AppHub { .. } => "AppHub",
            Self::OsUndoSession { .. } => "OsUndoSession",
            Self::SecLabControl { .. } => "SecLabControl",
            Self::UiReadTree { .. } => "UiReadTree",
            Self::UiActNode { .. } => "UiActNode",
            Self::VisionFind { .. } => "VisionFind",
            Self::MouseMoveClick { .. } => "MouseMoveClick",
            Self::MouseDrag { .. } => "MouseDrag",
            Self::MouseScroll { .. } => "MouseScroll",
            Self::KeyTypeOrCombo { .. } => "KeyTypeOrCombo",
            Self::FsPermanentDelete { .. } => "FsPermanentDelete",
            Self::SysExecPrivileged { .. } => "SysExecPrivileged",
        }
    }

    /// Default adaptive control tier (`1` = API, `2` = AT-SPI2, `3` = Visual/libei).
    #[must_use]
    pub const fn default_control_tier(&self) -> u8 {
        match self {
            Self::WmAction { .. }
            | Self::SysControl { .. }
            | Self::FsSemanticSearch { .. }
            | Self::FsOrganize { .. }
            | Self::ThemeSet { .. }
            | Self::ThemeUndo
            | Self::AppHub { .. }
            | Self::OsUndoSession { .. }
            | Self::SecLabControl { .. }
            | Self::FsPermanentDelete { .. }
            | Self::SysExecPrivileged { .. } => 1,
            Self::UiReadTree { .. } | Self::UiActNode { .. } => 2,
            Self::VisionFind { .. }
            | Self::MouseMoveClick { .. }
            | Self::MouseDrag { .. }
            | Self::MouseScroll { .. }
            | Self::KeyTypeOrCombo { .. } => 3,
        }
    }

    /// Baseline security ring required for executing this tool call.
    ///
    /// Note: `lirai-privileged/src/guard.rs` may further escalate specific invocations
    /// based on runtime policy and taint state.
    #[must_use]
    pub fn required_ring(&self) -> RingLevel {
        match self {
            Self::FsSemanticSearch { .. }
            | Self::UiReadTree { .. }
            | Self::VisionFind { .. }
            | Self::WmAction { .. }
            | Self::SysControl { .. } => RingLevel::Ring1ReadOnly,

            Self::FsOrganize { .. }
            | Self::ThemeSet { .. }
            | Self::ThemeUndo
            | Self::OsUndoSession { .. }
            | Self::UiActNode { .. }
            | Self::MouseMoveClick { .. }
            | Self::MouseDrag { .. }
            | Self::MouseScroll { .. }
            | Self::KeyTypeOrCombo { .. } => RingLevel::Ring2MutatingSafe,

            Self::AppHub { action, bridge, .. } => {
                let act = action.to_ascii_lowercase();
                let br = bridge.to_ascii_lowercase();
                if matches!(act.as_str(), "list" | "status" | "search" | "info") {
                    RingLevel::Ring1ReadOnly
                } else if br == "pacman" {
                    RingLevel::Ring3PrivilegedCrit
                } else {
                    RingLevel::Ring2MutatingSafe
                }
            }

            Self::SecLabControl { action, mode, .. } => {
                let act = action.to_ascii_lowercase();
                let m = mode.to_ascii_lowercase();
                if act == "status" {
                    RingLevel::Ring1ReadOnly
                } else if m.contains("netaudit") {
                    RingLevel::Ring3PrivilegedCrit
                } else {
                    RingLevel::Ring2MutatingSafe
                }
            }

            Self::FsPermanentDelete { .. } | Self::SysExecPrivileged { .. } => {
                RingLevel::Ring3PrivilegedCrit
            }
        }
    }
}

/// Outcome status of executing a [`ToolRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Ok,
    DeniedTaint,
    DeniedRing3NonceRequired,
    DeniedRing3NonceInvalid,
    DeniedScopeViolation,
    DeniedHardwareLimit,
    NeedHumanClarification,
    YieldedToHuman,
    LoopGuardPaused,
    Error,
}

/// Visual highlight & question payload emitted when Tier 3 grounding confidence `< 0.65` (Step 4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualClarification {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub confidence: f32,
    pub question: String,
}

/// Response returned after processing a [`ToolRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResponse {
    pub session_id: String,
    pub step_index: u32,
    pub status: ToolStatus,
    pub ring_level: RingLevel,
    pub latency_ms: u64,
    pub result: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clarification: Option<VisualClarification>,
}

impl ToolResponse {
    /// Constructs a successful tool response.
    #[must_use]
    pub fn ok(
        session_id: impl Into<String>,
        step_index: u32,
        ring_level: RingLevel,
        latency_ms: u64,
        result: serde_json::Value,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            step_index,
            status: ToolStatus::Ok,
            ring_level,
            latency_ms,
            result,
            error_message: None,
            clarification: None,
        }
    }

    /// Constructs a failure or policy-denied tool response.
    #[must_use]
    pub fn denied(
        session_id: impl Into<String>,
        step_index: u32,
        status: ToolStatus,
        ring_level: RingLevel,
        latency_ms: u64,
        message: impl Into<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            step_index,
            status,
            ring_level,
            latency_ms,
            result: serde_json::Value::Null,
            error_message: Some(message.into()),
            clarification: None,
        }
    }
}
