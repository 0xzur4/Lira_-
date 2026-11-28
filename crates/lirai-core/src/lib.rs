//! **Lirai Core** — User-session OS control daemon (`$XDG_RUNTIME_DIR/lirai/core.sock`).
//!
//! Covers Plan Steps 3, 4, and 5:
//! - **Tier 1 (OS API):** [`kwin_wm`] (direct native D-Bus to `org.kde.KWin`, zero CLI forks),
//!   [`dbus_bridge`] (PipeWire, NetworkManager, BlueZ, UPower), [`fs_ops`] (Ring 2 RO snapshot gated),
//!   [`theme_engine`] (K-Means + WCAG 4.5:1 + `< 200 ms` atomic sync + Undo Theme), and
//!   [`app_hub`] (Flatpak, Pacman Ring 3, Steam+Proton+GameMode, Bottles, WinBoat 16 GB/KVM guard,
//!   Waydroid `binder_linux` guard, and Creator Auto-Yield).
//! - **Tier 2 (UI Tree):** [`atspi_bridge`] (`org.a11y.atspi`, `< 1,500 tokens`, `< 20 ms`).
//! - **Tier 3 (Visual Mouse):** [`input_virtual`] (`libei`/`RemoteDesktop` portal, cubic Bezier,
//!   `< 10 ms` `HumanYield` preemption) and [`vision_grounding`] (on-demand ScreenCast + perceptual
//!   frame hash + `< 0.65` confidence Co-Driving clarification).

pub mod app_hub;
pub mod atspi_bridge;
pub mod dbus_bridge;
pub mod dbus_wire;
pub mod fs_ops;
pub mod input_virtual;
pub mod kwin_wm;
pub mod theme_engine;
pub mod vision_grounding;

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use lirai_proto::{
    HardwareProfile, HardwareSnapshot, HudEvent, HumanYieldSignal, IpcError, IpcListener,
    IpcStream, SocketPaths, ToolCall, ToolRequest, ToolResponse, ToolStatus,
};
use serde_json::json;
use tokio::sync::{broadcast, watch};
use tracing::{debug, info, warn};

use crate::app_hub::{
    AppHubError, AppHubManager, InMemoryAppExecutorBackend, LinuxAppExecutorBackend,
    LinuxHardwareProbe, StaticHardwareProbe,
};
use crate::atspi_bridge::{AtspiBridge, InMemoryAtspiBackend, LinuxAtspiDbusBackend};
use crate::dbus_bridge::{DbusBridge, InMemorySysControlBackend, LinuxSysControlBackend};
use crate::fs_ops::{FsOpsError, FsOpsManager, MockSnapshotClient, PrivilegedIpcSnapshotClient};
use crate::input_virtual::{
    HumanYieldHandle, InMemoryEiCanvasBackend, InputError, LinuxRemoteDesktopEiBackend,
    VirtualInputController,
};
use crate::kwin_wm::{InMemoryKWinBackend, KWinManager, LinuxKWinDbusBackend};
use crate::theme_engine::{ThemeEngine, ThemeError, ThemeSyncPaths};
use crate::vision_grounding::{
    ConfigurableVisionModelBackend, GroundingOutcome, InMemoryScreenCaptureBackend,
    LinuxScreenCastBackend, VisionGroundingEngine,
};

/// Unified Lirai Core daemon orchestrating all Tier 1, Tier 2, and Tier 3 subsystems.
pub struct CoreDaemon {
    pub kwin: KWinManager,
    pub atspi: AtspiBridge,
    pub dbus: DbusBridge,
    pub fs_ops: FsOpsManager,
    pub input: VirtualInputController,
    pub vision: VisionGroundingEngine,
    pub theme: ThemeEngine,
    pub app_hub: AppHubManager,
    pub yield_handle: HumanYieldHandle,
    pub hud_tx: broadcast::Sender<HudEvent>,
}

impl CoreDaemon {
    /// Builds a production Linux user-session daemon wired to native D-Bus, XDG Portals,
    /// PipeWire, and `lirai-privileged`'s socket (`/run/lirai-sys/priv.sock`), falling back
    /// cleanly to in-memory drivers if a desktop session bus is absent (e.g. headless CI).
    #[must_use]
    pub fn production(paths: &SocketPaths, profile: HardwareProfile) -> Self {
        let (hud_tx, _) = broadcast::channel(128);
        let (yield_handle, _rx) = HumanYieldHandle::new();

        let kwin_backend: Arc<dyn kwin_wm::KWinBackend> =
            match LinuxKWinDbusBackend::connect_session() {
                Ok(b) if cfg!(target_os = "linux") => Arc::new(b),
                _ => Arc::new(InMemoryKWinBackend::with_default_desktop()),
            };
        let kwin = KWinManager::new(kwin_backend);

        let atspi_backend: Arc<dyn atspi_bridge::AtspiBackend> =
            match LinuxAtspiDbusBackend::connect_session() {
                Ok(b) if cfg!(target_os = "linux") => Arc::new(b),
                _ => Arc::new(InMemoryAtspiBackend::sample_libreoffice()),
            };
        let atspi = AtspiBridge::new(atspi_backend);

        let sys_backend: Arc<dyn dbus_bridge::SysControlBackend> = if cfg!(target_os = "linux") {
            Arc::new(LinuxSysControlBackend::new())
        } else {
            Arc::new(InMemorySysControlBackend::default())
        };
        let dbus = DbusBridge::new(sys_backend);

        let snap_client = Arc::new(PrivilegedIpcSnapshotClient::new(paths.privileged.clone()));
        let fs_ops = FsOpsManager::new(snap_client, FsOpsManager::default_trash_root());

        let ei_backend: Arc<dyn input_virtual::EiPortalBackend> =
            match LinuxRemoteDesktopEiBackend::connect_session() {
                Ok(b) if cfg!(target_os = "linux") => Arc::new(b),
                _ => Arc::new(InMemoryEiCanvasBackend::default()),
            };
        let input = VirtualInputController::new(ei_backend, yield_handle.clone(), Some(hud_tx.clone()));

        let capture_backend: Arc<dyn vision_grounding::ScreenCaptureBackend> =
            match LinuxScreenCastBackend::connect_session() {
                Ok(b) if cfg!(target_os = "linux") => Arc::new(b),
                _ => Arc::new(InMemoryScreenCaptureBackend::default()),
            };
        let vision_model = Arc::new(ConfigurableVisionModelBackend::sample_for_profile(profile));
        let vision = VisionGroundingEngine::new(capture_backend, vision_model, Some(hud_tx.clone()));

        let theme = ThemeEngine::new(
            ThemeSyncPaths::resolve_default(),
            kwin.clone(),
            Some(hud_tx.clone()),
        );

        let hw_probe: Arc<dyn app_hub::HardwareProbe> = if cfg!(target_os = "linux") {
            Arc::new(LinuxHardwareProbe)
        } else {
            Arc::new(StaticHardwareProbe::standard_16gb_kvm())
        };
        let app_exec = Arc::new(LinuxAppExecutorBackend::new(paths.privileged.clone()));
        let app_hub = AppHubManager::new(hw_probe, app_exec, kwin.clone(), Some(hud_tx.clone()));

        Self {
            kwin,
            atspi,
            dbus,
            fs_ops,
            input,
            vision,
            theme,
            app_hub,
            yield_handle,
            hud_tx,
        }
    }

    /// Builds a fully deterministic cross-platform daemon rooted in `sandbox_dir` for integration tests.
    #[must_use]
    pub fn for_testing(sandbox_dir: &Path, hardware: HardwareSnapshot) -> Self {
        let (hud_tx, _) = broadcast::channel(128);
        let (yield_handle, _rx) = HumanYieldHandle::new();

        let kwin = KWinManager::new(Arc::new(InMemoryKWinBackend::with_default_desktop()));
        let atspi = AtspiBridge::new(Arc::new(InMemoryAtspiBackend::sample_libreoffice()));
        let dbus = DbusBridge::new(Arc::new(InMemorySysControlBackend::default()));
        let fs_ops = FsOpsManager::new(
            Arc::new(MockSnapshotClient::confirming()),
            sandbox_dir.join("trash"),
        );
        let input = VirtualInputController::new(
            Arc::new(InMemoryEiCanvasBackend::default()),
            yield_handle.clone(),
            Some(hud_tx.clone()),
        );
        let vision = VisionGroundingEngine::new(
            Arc::new(InMemoryScreenCaptureBackend::default()),
            Arc::new(ConfigurableVisionModelBackend::sample_for_profile(
                hardware.recommended_profile,
            )),
            Some(hud_tx.clone()),
        );
        let theme = ThemeEngine::new(
            ThemeSyncPaths::for_home(sandbox_dir),
            kwin.clone(),
            Some(hud_tx.clone()),
        );
        let app_hub = AppHubManager::new(
            Arc::new(StaticHardwareProbe::new(hardware)),
            Arc::new(InMemoryAppExecutorBackend::default()),
            kwin.clone(),
            Some(hud_tx.clone()),
        );

        Self {
            kwin,
            atspi,
            dbus,
            fs_ops,
            input,
            vision,
            theme,
            app_hub,
            yield_handle,
            hud_tx,
        }
    }

    /// Subscribes to live [`HudEvent`] updates emitted by theme, virtual input, vision, and creator yield.
    #[must_use]
    pub fn subscribe_hud(&self) -> broadcast::Receiver<HudEvent> {
        self.hud_tx.subscribe()
    }

    /// Latches a [`HumanYieldSignal`] from `lirai-privileged` or `lirai-hud`, aborting Tier 3 input `< 10 ms`.
    pub fn notify_human_yield(&self, signal: HumanYieldSignal) {
        self.yield_handle.trigger(signal);
        let _ = self.hud_tx.send(HudEvent::HumanYield(signal));
    }

    /// Dispatches a [`ToolRequest`] to the appropriate Tier 1, Tier 2, or Tier 3 subsystem.
    pub async fn handle_tool_request(&self, req: ToolRequest) -> ToolResponse {
        let start = Instant::now();
        let ring = req.call.required_ring();
        let sid = req.session_id.clone();
        let step = req.step_index;

        match req.call {
            ToolCall::WmAction {
                action,
                target_window,
                layout,
            } => match self
                .kwin
                .handle_action(&action, target_window.as_deref(), layout.as_deref())
                .await
            {
                Ok(res) => {
                    let creator_yield = self
                        .app_hub
                        .evaluate_creator_auto_yield(res.active_app_class.as_deref())
                        .await;
                    let mut val = serde_json::to_value(&res).unwrap_or_default();
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert(
                            "creator_auto_yield".to_string(),
                            serde_json::to_value(creator_yield).unwrap_or_default(),
                        );
                    }
                    ToolResponse::ok(sid, step, ring, elapsed_ms(start), val)
                }
                Err(err) => ToolResponse::denied(
                    sid,
                    step,
                    ToolStatus::Error,
                    ring,
                    elapsed_ms(start),
                    err.to_string(),
                ),
            },

            ToolCall::SysControl { subsystem, value } => {
                match self.dbus.handle_sys_control(&subsystem, &value).await {
                    Ok(res) => ToolResponse::ok(sid, step, ring, elapsed_ms(start), res),
                    Err(err) => ToolResponse::denied(
                        sid,
                        step,
                        ToolStatus::Error,
                        ring,
                        elapsed_ms(start),
                        err.to_string(),
                    ),
                }
            }

            ToolCall::FsOrganize { op, src, dst } => {
                match self
                    .fs_ops
                    .organize(&sid, &req.taint, &op, &src, dst.as_deref())
                    .await
                {
                    Ok(report) => ToolResponse::ok(
                        sid,
                        step,
                        ring,
                        elapsed_ms(start),
                        serde_json::to_value(report).unwrap_or_default(),
                    ),
                    Err(FsOpsError::TaintDenied { path, sources }) => ToolResponse::denied(
                        sid,
                        step,
                        ToolStatus::DeniedTaint,
                        ring,
                        elapsed_ms(start),
                        format!("Tainted session blocked access to '{path}' (sources: {sources:?})"),
                    ),
                    Err(err) => ToolResponse::denied(
                        sid,
                        step,
                        ToolStatus::Error,
                        ring,
                        elapsed_ms(start),
                        err.to_string(),
                    ),
                }
            }

            ToolCall::ThemeSet { tokens } => match self.theme.apply_from_json(&tokens).await {
                Ok(report) => ToolResponse::ok(
                    sid,
                    step,
                    ring,
                    elapsed_ms(start),
                    serde_json::to_value(report).unwrap_or_default(),
                ),
                Err(err) => ToolResponse::denied(
                    sid,
                    step,
                    ToolStatus::Error,
                    ring,
                    elapsed_ms(start),
                    err.to_string(),
                ),
            },

            ToolCall::ThemeUndo => match self.theme.undo_theme().await {
                Ok(report) => ToolResponse::ok(
                    sid,
                    step,
                    ring,
                    elapsed_ms(start),
                    serde_json::to_value(report).unwrap_or_default(),
                ),
                Err(ThemeError::NothingToUndo) => ToolResponse::denied(
                    sid,
                    step,
                    ToolStatus::Error,
                    ring,
                    elapsed_ms(start),
                    "Tidak ada tema sebelumnya untuk di-undo.",
                ),
                Err(err) => ToolResponse::denied(
                    sid,
                    step,
                    ToolStatus::Error,
                    ring,
                    elapsed_ms(start),
                    err.to_string(),
                ),
            },

            ToolCall::AppHub {
                action,
                app_id,
                bridge,
            } => match self
                .app_hub
                .handle_request(&action, &app_id, &bridge, req.physical_nonce.as_deref())
                .await
            {
                Ok(res) => ToolResponse::ok(
                    sid,
                    step,
                    ring,
                    elapsed_ms(start),
                    serde_json::to_value(res).unwrap_or_default(),
                ),
                Err(AppHubError::HardwareLimit {
                    app_id,
                    bridge,
                    voice_explanation,
                    alternatives,
                    total_ram_mb,
                    has_kvm,
                    has_binder_linux,
                }) => ToolResponse {
                    session_id: sid,
                    step_index: step,
                    status: ToolStatus::DeniedHardwareLimit,
                    ring_level: ring,
                    latency_ms: elapsed_ms(start),
                    result: json!({
                        "app_id": app_id,
                        "bridge": bridge,
                        "voice_explanation": voice_explanation,
                        "alternatives": alternatives,
                        "hardware": {
                            "total_ram_mb": total_ram_mb,
                            "has_kvm": has_kvm,
                            "has_binder_linux": has_binder_linux,
                        }
                    }),
                    error_message: Some(voice_explanation),
                    clarification: None,
                },
                Err(AppHubError::Ring3NonceRequired) => ToolResponse::denied(
                    sid,
                    step,
                    ToolStatus::DeniedRing3NonceRequired,
                    ring,
                    elapsed_ms(start),
                    "Instalasi pacman membutuhkan konfirmasi klik fisik Ring 3 (physical_nonce).",
                ),
                Err(err) => ToolResponse::denied(
                    sid,
                    step,
                    ToolStatus::Error,
                    ring,
                    elapsed_ms(start),
                    err.to_string(),
                ),
            },

            ToolCall::UiReadTree { max_nodes } => match self.atspi.read_tree(max_nodes).await {
                Ok(snap) => ToolResponse::ok(
                    sid,
                    step,
                    ring,
                    elapsed_ms(start),
                    serde_json::to_value(snap).unwrap_or_default(),
                ),
                Err(err) => ToolResponse::denied(
                    sid,
                    step,
                    ToolStatus::Error,
                    ring,
                    elapsed_ms(start),
                    err.to_string(),
                ),
            },

            ToolCall::UiActNode {
                node_id,
                action,
                text,
            } => match self.atspi.act_node(node_id, &action, text).await {
                Ok(res) => ToolResponse::ok(
                    sid,
                    step,
                    ring,
                    elapsed_ms(start),
                    serde_json::to_value(res).unwrap_or_default(),
                ),
                Err(err) => ToolResponse::denied(
                    sid,
                    step,
                    ToolStatus::Error,
                    ring,
                    elapsed_ms(start),
                    err.to_string(),
                ),
            },

            ToolCall::VisionFind { description } => {
                match self.vision.find_element(&description).await {
                    Ok(GroundingOutcome::Located {
                        x,
                        y,
                        bbox_x,
                        bbox_y,
                        bbox_width,
                        bbox_height,
                        confidence,
                        label,
                        adapter,
                        frame_hash,
                        latency_ms,
                    }) => ToolResponse::ok(
                        sid,
                        step,
                        ring,
                        elapsed_ms(start),
                        json!({
                            "x": x,
                            "y": y,
                            "bbox": { "x": bbox_x, "y": bbox_y, "width": bbox_width, "height": bbox_height },
                            "confidence": confidence,
                            "label": label,
                            "adapter": adapter,
                            "frame_hash": frame_hash,
                            "vision_latency_ms": latency_ms,
                        }),
                    ),
                    Ok(GroundingOutcome::NeedsClarification {
                        clarification,
                        adapter,
                        frame_hash,
                        latency_ms,
                    }) => ToolResponse {
                        session_id: sid,
                        step_index: step,
                        status: ToolStatus::NeedHumanClarification,
                        ring_level: ring,
                        latency_ms: elapsed_ms(start),
                        result: json!({
                            "adapter": adapter,
                            "frame_hash": frame_hash,
                            "vision_latency_ms": latency_ms,
                        }),
                        error_message: Some(clarification.question.clone()),
                        clarification: Some(clarification),
                    },
                    Err(err) => ToolResponse::denied(
                        sid,
                        step,
                        ToolStatus::Error,
                        ring,
                        elapsed_ms(start),
                        err.to_string(),
                    ),
                }
            }

            ToolCall::MouseMoveClick {
                x,
                y,
                button,
                double,
            } => map_input_result(
                sid,
                step,
                ring,
                start,
                self.input.mouse_move_click(x, y, &button, double).await,
            ),

            ToolCall::MouseDrag {
                from_x,
                from_y,
                to_x,
                to_y,
            } => map_input_result(
                sid,
                step,
                ring,
                start,
                self.input.mouse_drag(from_x, from_y, to_x, to_y).await,
            ),

            ToolCall::MouseScroll { delta_y } => map_input_result(
                sid,
                step,
                ring,
                start,
                self.input.mouse_scroll(delta_y).await,
            ),

            ToolCall::KeyTypeOrCombo { text, keys } => map_input_result(
                sid,
                step,
                ring,
                start,
                self.input.key_type_or_combo(text, keys).await,
            ),

            ToolCall::OsUndoSession { .. }
            | ToolCall::SecLabControl { .. }
            | ToolCall::FsPermanentDelete { .. }
            | ToolCall::SysExecPrivileged { .. } => ToolResponse::denied(
                sid,
                step,
                ToolStatus::DeniedRing3NonceRequired,
                ring,
                elapsed_ms(start),
                "Privileged/system tool must be routed directly to lirai-privileged (/run/lirai-sys/priv.sock).",
            ),

            ToolCall::FsSemanticSearch { .. } => ToolResponse::denied(
                sid,
                step,
                ToolStatus::Error,
                ring,
                elapsed_ms(start),
                "FsSemanticSearch is served by lirai-brain's SQLite-vec indexer.",
            ),
        }
    }
}

fn elapsed_ms(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

fn map_input_result(
    sid: String,
    step: u32,
    ring: lirai_proto::RingLevel,
    start: Instant,
    res: Result<input_virtual::InputExecutionReport, InputError>,
) -> ToolResponse {
    match res {
        Ok(report) => ToolResponse::ok(
            sid,
            step,
            ring,
            elapsed_ms(start),
            serde_json::to_value(report).unwrap_or_default(),
        ),
        Err(InputError::YieldedToHuman {
            trigger,
            abort_latency_ms,
        }) => ToolResponse {
            session_id: sid,
            step_index: step,
            status: ToolStatus::YieldedToHuman,
            ring_level: ring,
            latency_ms: elapsed_ms(start),
            result: json!({
                "trigger": trigger,
                "abort_latency_ms": abort_latency_ms,
            }),
            error_message: Some(format!(
                "AI langsung melepas kendali mouse untuk pengguna ({trigger:?}, {abort_latency_ms} ms)."
            )),
            clarification: None,
        },
        Err(err) => ToolResponse::denied(
            sid,
            step,
            ToolStatus::Error,
            ring,
            elapsed_ms(start),
            err.to_string(),
        ),
    }
}

/// Runs the async framed IPC server on `listener` until `shutdown_rx` becomes `true`.
///
/// Seamlessly serves:
/// - Standard [`ToolRequest`] -> [`ToolResponse`] calls from `lirai-brain` and clients.
/// - `{"event": "hud_subscribe", ...}` streaming connections from `lirai-hud` (broadcasting
///   [`HudEvent`]s while continuing to accept dock `ToolRequest`s on the same channel).
/// - Direct [`HumanYieldSignal`] frames to preempt Tier 3 motion immediately.
pub async fn run_core_server(
    listener: IpcListener,
    daemon: Arc<CoreDaemon>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), IpcError> {
    info!(socket = %listener.path().display(), "lirai-core IPC server listening");

    loop {
        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    info!("lirai-core IPC server shutting down cleanly");
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok(stream) => {
                        let d = Arc::clone(&daemon);
                        tokio::spawn(async move {
                            if let Err(err) = handle_client_connection(stream, d).await {
                                debug!(error = %err, "lirai-core client connection closed");
                            }
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "lirai-core accept error");
                    }
                }
            }
        }
    }

    Ok(())
}

async fn handle_client_connection(
    stream: IpcStream,
    daemon: Arc<CoreDaemon>,
) -> Result<(), IpcError> {
    let (mut reader, mut writer) = stream.into_split();
    let mut hud_rx = daemon.subscribe_hud();
    let mut hud_subscribed = false;

    loop {
        tokio::select! {
            frame = reader.recv_opt::<serde_json::Value>() => {
                let Some(val) = frame? else {
                    return Ok(());
                };

                // 1. lirai-hud subscription handshake.
                if val.get("event").and_then(serde_json::Value::as_str) == Some("hud_subscribe") {
                    hud_subscribed = true;
                    let current_theme = daemon.theme.current_theme();
                    writer.send(&HudEvent::ThemeUpdated(current_theme)).await?;
                    continue;
                }

                // 2. Direct HumanYield push frame (either HudEvent::HumanYield or raw HumanYieldSignal).
                if val.get("event").and_then(serde_json::Value::as_str) == Some("human_yield") {
                    if let Some(data) = val.get("data") {
                        if let Ok(sig) = serde_json::from_value::<HumanYieldSignal>(data.clone()) {
                            daemon.notify_human_yield(sig);
                            continue;
                        }
                    }
                }
                if let Ok(sig) = serde_json::from_value::<HumanYieldSignal>(val.clone()) {
                    daemon.notify_human_yield(sig);
                    continue;
                }

                // 3. Standard ToolRequest -> ToolResponse RPC.
                match serde_json::from_value::<ToolRequest>(val) {
                    Ok(req) => {
                        let resp = daemon.handle_tool_request(req).await;
                        writer.send(&resp).await?;
                    }
                    Err(err) => {
                        let err_resp = ToolResponse::denied(
                            "unknown",
                            0,
                            ToolStatus::Error,
                            lirai_proto::RingLevel::Ring1ReadOnly,
                            0,
                            format!("invalid ToolRequest payload: {err}"),
                        );
                        writer.send(&err_resp).await?;
                    }
                }
            }

            hud_evt = hud_rx.recv(), if hud_subscribed => {
                match hud_evt {
                    Ok(evt) => {
                        writer.send(&evt).await?;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                }
            }
        }
    }
}
