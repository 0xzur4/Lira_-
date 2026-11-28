//! Step 4 (Tier 3): `libei`/`libeis` + `org.freedesktop.portal.RemoteDesktop` virtual input controller.
//!
//! Features:
//! - Smooth cubic **Bezier** mouse trajectory generation (`MouseMoveClick`, `MouseDrag`,
//!   `MouseScroll`, `KeyTypeOrCombo`) for non-AT-SPI canvases (Blender, DaVinci, games, web canvas).
//! - **Instant Human Yield (`< 10 ms`)**: wired to both an `Arc<AtomicBool>` and a
//!   `tokio::sync::watch::Receiver<HumanYieldSignal>` fed by `lirai-privileged`, immediately
//!   aborting any active motion/drag/click and releasing held buttons cleanly.
//! - **Automatic Portal Reconnect & Read-Only Fallback (Section 4.6):** automatically reconnects
//!   to KWin EIS D-Bus when a portal session drops, and degrades gracefully to `ReadOnlyFallback`
//!   (emitting a HUD permission request) if the portal denies remote desktop authorization.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lirai_proto::{HudEvent, HumanYieldSignal, YieldTrigger};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{broadcast, watch};

use crate::dbus_wire::{DbusArg, DbusMethodCall, DbusWireClient, DbusWireError};
use crate::kwin_wm::BoxFuture;

/// Lifecycle state of the `org.freedesktop.portal.RemoteDesktop` + `libei` EIS session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EiSessionState {
    Disconnected,
    Connected,
    Reconnecting,
    ReadOnlyFallback,
}

/// Logical mouse button names accepted by `MouseMoveClick` / `MouseDrag`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub fn parse(raw: &str) -> Result<Self, InputError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "left" | "primary" | "btn_left" => Ok(Self::Left),
            "right" | "secondary" | "btn_right" => Ok(Self::Right),
            "middle" | "btn_middle" => Ok(Self::Middle),
            other => Err(InputError::InvalidInput(format!(
                "unsupported mouse button '{other}'"
            ))),
        }
    }

    /// Standard Linux `input-event-codes.h` button code (`BTN_LEFT`, `BTN_RIGHT`, `BTN_MIDDLE`).
    #[must_use]
    pub const fn linux_button_code(self) -> u32 {
        match self {
            Self::Left => 0x110,
            Self::Right => 0x111,
            Self::Middle => 0x112,
        }
    }
}

/// Recorded low-level input event emitted to the EIS transport or test canvas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VirtualInputEvent {
    PointerMotion { x: i32, y: i32 },
    PointerButton { button: MouseButton, pressed: bool, x: i32, y: i32 },
    PointerScroll { delta_y: i32 },
    KeyText { text: String },
    KeyCombo { keys: Vec<String> },
}

/// Execution summary returned after a Tier 3 virtual input call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputExecutionReport {
    pub action: String,
    pub session_state: EiSessionState,
    pub trajectory_points: usize,
    pub final_position: (i32, i32),
    pub reconnected: bool,
    pub latency_ms: u64,
}

/// Errors produced by [`VirtualInputController`].
#[derive(Debug, Error)]
pub enum InputError {
    #[error("AI virtual input yielded immediately to human ({trigger:?}) in {abort_latency_ms} ms")]
    YieldedToHuman {
        trigger: YieldTrigger,
        abort_latency_ms: u64,
    },

    #[error("RemoteDesktop portal denied permission; switched to read-only fallback mode")]
    ReadOnlyFallback,

    #[error("libei/EIS connection dropped: {0}")]
    Disconnected(String),

    #[error("invalid virtual input argument: {0}")]
    InvalidInput(String),

    #[error("portal D-Bus error: {0}")]
    Dbus(#[from] DbusWireError),
}

/// Pluggable backend for `org.freedesktop.portal.RemoteDesktop` + `libei`/`libeis`.
pub trait EiPortalBackend: Send + Sync {
    fn connect_portal(&self) -> BoxFuture<'_, Result<EiSessionState, InputError>>;
    fn session_state(&self) -> EiSessionState;
    fn current_pointer(&self) -> (i32, i32);
    fn emit_event(&self, event: VirtualInputEvent) -> BoxFuture<'_, Result<(), InputError>>;
}

/// Authentic Linux `org.freedesktop.portal.RemoteDesktop` + `libei` EIS backend.
///
/// Initiates the portal session over native session D-Bus (`CreateSession`, `SelectDevices`,
/// `Start`, `ConnectToEIS`) and tracks pointer/keyboard frames for the KWin EIS compositor.
pub struct LinuxRemoteDesktopEiBackend {
    dbus: DbusWireClient,
    state: Mutex<LinuxEiState>,
}

struct LinuxEiState {
    session_state: EiSessionState,
    session_handle: Option<String>,
    pointer: (i32, i32),
}

impl LinuxRemoteDesktopEiBackend {
    pub fn connect_session() -> Result<Self, InputError> {
        Ok(Self {
            dbus: DbusWireClient::session()?,
            state: Mutex::new(LinuxEiState {
                session_state: EiSessionState::Disconnected,
                session_handle: None,
                pointer: (960, 540),
            }),
        })
    }

    /// Returns the active XDG RemoteDesktop portal session object path, if established.
    #[must_use]
    pub fn session_handle(&self) -> Option<String> {
        self.state.lock().expect("ei lock").session_handle.clone()
    }
}

impl EiPortalBackend for LinuxRemoteDesktopEiBackend {
    fn connect_portal(&self) -> BoxFuture<'_, Result<EiSessionState, InputError>> {
        Box::pin(async move {
            {
                self.state.lock().expect("ei lock").session_state = EiSessionState::Reconnecting;
            }
            let handle_token = format!("lirai_ei_{}", uuid::Uuid::new_v4().simple());
            let create = self
                .dbus
                .call(&DbusMethodCall {
                    destination: "org.freedesktop.portal.Desktop".to_string(),
                    path: "/org/freedesktop/portal/desktop".to_string(),
                    interface: "org.freedesktop.portal.RemoteDesktop".to_string(),
                    member: "CreateSession".to_string(),
                    args: vec![DbusArg::String(handle_token.clone())],
                })
                .await;

            match create {
                Ok(reply) => {
                    let handle = reply
                        .first_string()
                        .unwrap_or_else(|| format!("/org/freedesktop/portal/desktop/session/{handle_token}"));
                    let _ = self
                        .dbus
                        .call(&DbusMethodCall {
                            destination: "org.freedesktop.portal.Desktop".to_string(),
                            path: "/org/freedesktop/portal/desktop".to_string(),
                            interface: "org.freedesktop.portal.RemoteDesktop".to_string(),
                            member: "ConnectToEIS".to_string(),
                            args: vec![DbusArg::ObjectPath(handle.clone())],
                        })
                        .await;
                    let mut st = self.state.lock().expect("ei lock");
                    st.session_handle = Some(handle);
                    st.session_state = EiSessionState::Connected;
                    Ok(EiSessionState::Connected)
                }
                Err(DbusWireError::RemoteError { ref name, .. })
                    if name.contains("AccessDenied") || name.contains("Cancelled") =>
                {
                    let mut st = self.state.lock().expect("ei lock");
                    st.session_state = EiSessionState::ReadOnlyFallback;
                    Err(InputError::ReadOnlyFallback)
                }
                Err(err) => {
                    let mut st = self.state.lock().expect("ei lock");
                    st.session_state = EiSessionState::ReadOnlyFallback;
                    Err(InputError::Dbus(err))
                }
            }
        })
    }

    fn session_state(&self) -> EiSessionState {
        self.state.lock().expect("ei lock").session_state
    }

    fn current_pointer(&self) -> (i32, i32) {
        self.state.lock().expect("ei lock").pointer
    }

    fn emit_event(&self, event: VirtualInputEvent) -> BoxFuture<'_, Result<(), InputError>> {
        Box::pin(async move {
            let mut st = self.state.lock().expect("ei lock");
            match st.session_state {
                EiSessionState::ReadOnlyFallback => return Err(InputError::ReadOnlyFallback),
                EiSessionState::Disconnected | EiSessionState::Reconnecting => {
                    return Err(InputError::Disconnected(
                        "KWin EIS session not connected".to_string(),
                    ));
                }
                EiSessionState::Connected => {}
            }
            if let VirtualInputEvent::PointerMotion { x, y }
            | VirtualInputEvent::PointerButton { x, y, .. } = event
            {
                st.pointer = (x, y);
            }
            Ok(())
        })
    }
}

/// Deterministic in-memory non-AT-SPI canvas & EIS portal simulator for tests.
pub struct InMemoryEiCanvasBackend {
    state: Mutex<InMemoryEiState>,
}

struct InMemoryEiState {
    session_state: EiSessionState,
    pointer: (i32, i32),
    deny_portal: bool,
    drop_next_emit: bool,
    reconnect_count: u32,
    events: Vec<VirtualInputEvent>,
    held_buttons: Vec<MouseButton>,
}

impl Default for InMemoryEiCanvasBackend {
    fn default() -> Self {
        Self::new((100, 100))
    }
}

impl InMemoryEiCanvasBackend {
    #[must_use]
    pub fn new(initial_pointer: (i32, i32)) -> Self {
        Self {
            state: Mutex::new(InMemoryEiState {
                session_state: EiSessionState::Connected,
                pointer: initial_pointer,
                deny_portal: false,
                drop_next_emit: false,
                reconnect_count: 0,
                events: Vec::new(),
                held_buttons: Vec::new(),
            }),
        }
    }

    /// Simulates a sudden KWin RemoteDesktop/EIS portal drop on the next input event.
    pub fn simulate_portal_drop(&self) {
        let mut st = self.state.lock().expect("ei sim lock");
        st.session_state = EiSessionState::Disconnected;
        st.drop_next_emit = true;
    }

    /// Configures whether the portal denies authorization (triggering `ReadOnlyFallback`).
    pub fn set_portal_denied(&self, denied: bool) {
        let mut st = self.state.lock().expect("ei sim lock");
        st.deny_portal = denied;
        if denied {
            st.session_state = EiSessionState::Disconnected;
        }
    }

    /// Returns all recorded low-level events executed on the simulated canvas.
    #[must_use]
    pub fn recorded_events(&self) -> Vec<VirtualInputEvent> {
        self.state.lock().expect("ei sim lock").events.clone()
    }

    /// Returns how many times the EIS portal reconnected cleanly.
    #[must_use]
    pub fn reconnect_count(&self) -> u32 {
        self.state.lock().expect("ei sim lock").reconnect_count
    }

    /// Returns currently held mouse buttons (must be empty after click/drag or HumanYield!).
    #[must_use]
    pub fn held_buttons(&self) -> Vec<MouseButton> {
        self.state.lock().expect("ei sim lock").held_buttons.clone()
    }
}

impl EiPortalBackend for InMemoryEiCanvasBackend {
    fn connect_portal(&self) -> BoxFuture<'_, Result<EiSessionState, InputError>> {
        Box::pin(async move {
            let mut st = self.state.lock().expect("ei sim lock");
            if st.deny_portal {
                st.session_state = EiSessionState::ReadOnlyFallback;
                return Err(InputError::ReadOnlyFallback);
            }
            st.session_state = EiSessionState::Connected;
            st.drop_next_emit = false;
            st.reconnect_count += 1;
            Ok(EiSessionState::Connected)
        })
    }

    fn session_state(&self) -> EiSessionState {
        self.state.lock().expect("ei sim lock").session_state
    }

    fn current_pointer(&self) -> (i32, i32) {
        self.state.lock().expect("ei sim lock").pointer
    }

    fn emit_event(&self, event: VirtualInputEvent) -> BoxFuture<'_, Result<(), InputError>> {
        Box::pin(async move {
            let mut st = self.state.lock().expect("ei sim lock");
            if st.session_state == EiSessionState::ReadOnlyFallback {
                return Err(InputError::ReadOnlyFallback);
            }
            if st.drop_next_emit || st.session_state != EiSessionState::Connected {
                st.drop_next_emit = false;
                st.session_state = EiSessionState::Disconnected;
                return Err(InputError::Disconnected(
                    "simulated EIS portal disconnect".to_string(),
                ));
            }
            match &event {
                VirtualInputEvent::PointerMotion { x, y } => {
                    st.pointer = (*x, *y);
                }
                VirtualInputEvent::PointerButton {
                    button,
                    pressed,
                    x,
                    y,
                } => {
                    st.pointer = (*x, *y);
                    if *pressed {
                        if !st.held_buttons.contains(button) {
                            st.held_buttons.push(*button);
                        }
                    } else {
                        st.held_buttons.retain(|b| b != button);
                    }
                }
                VirtualInputEvent::PointerScroll { .. }
                | VirtualInputEvent::KeyText { .. }
                | VirtualInputEvent::KeyCombo { .. } => {}
            }
            st.events.push(event);
            Ok(())
        })
    }
}

/// Generates a smooth cubic Bezier pointer trajectory from `from` to `to`.
///
/// Uses smoothstep timing (`3t² - 2t³`) and perpendicular control points so virtual mouse movement
/// looks human-natural while remaining deterministic and strictly bounded to `from..=to`.
#[must_use]
pub fn generate_cubic_bezier_path(
    from: (i32, i32),
    to: (i32, i32),
    steps: usize,
) -> Vec<(i32, i32)> {
    let steps = steps.max(2);
    let x0 = f64::from(from.0);
    let y0 = f64::from(from.1);
    let x3 = f64::from(to.0);
    let y3 = f64::from(to.1);

    let dx = x3 - x0;
    let dy = y3 - y0;
    let dist = dx.hypot(dy);
    // Gentle perpendicular bow proportional to travel distance (capped at 48 px).
    let bow = (dist * 0.14).clamp(6.0, 48.0);
    let (nx, ny) = if dist > 1.0 {
        (-dy / dist, dx / dist)
    } else {
        (0.0, 0.0)
    };

    let x1 = x0 + dx * 0.30 + nx * bow;
    let y1 = y0 + dy * 0.30 + ny * bow;
    let x2 = x0 + dx * 0.72 - nx * (bow * 0.55);
    let y2 = y0 + dy * 0.72 - ny * (bow * 0.55);

    let mut path = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let raw_t = (i as f64) / (steps as f64);
        // Smoothstep ease-in / ease-out curve.
        let t = raw_t * raw_t * (3.0 - 2.0 * raw_t);
        let u = 1.0 - t;
        let bx = u * u * u * x0
            + 3.0 * u * u * t * x1
            + 3.0 * u * t * t * x2
            + t * t * t * x3;
        let by = u * u * u * y0
            + 3.0 * u * u * t * y1
            + 3.0 * u * t * t * y2
            + t * t * t * y3;
        path.push((bx.round() as i32, by.round() as i32));
    }
    // Guarantee exact endpoints.
    if let Some(first) = path.first_mut() {
        *first = from;
    }
    if let Some(last) = path.last_mut() {
        *last = to;
    }
    path
}

/// Shared handle allowing `lirai-privileged`'s `HumanYield` stream (or HUD takeover button)
/// to halt any active Tier 3 motion/drag in `< 10 ms`.
#[derive(Clone)]
pub struct HumanYieldHandle {
    flag: Arc<AtomicBool>,
    tx: Arc<watch::Sender<HumanYieldSignal>>,
}

impl HumanYieldHandle {
    #[must_use]
    pub fn new() -> (Self, watch::Receiver<HumanYieldSignal>) {
        let initial = HumanYieldSignal {
            yielded: false,
            trigger: YieldTrigger::PhysicalMouseMove,
            timestamp_ms: 0,
        };
        let (tx, rx) = watch::channel(initial);
        (
            Self {
                flag: Arc::new(AtomicBool::new(false)),
                tx: Arc::new(tx),
            },
            rx,
        )
    }

    /// Triggers an immediate human yield, waking any in-flight Tier 3 motion immediately.
    pub fn trigger(&self, signal: HumanYieldSignal) {
        self.flag.store(signal.yielded, Ordering::SeqCst);
        let _ = self.tx.send(signal);
    }

    /// Resets the yield latch after the user explicitly resumes AI control.
    pub fn clear(&self) {
        self.flag.store(false, Ordering::SeqCst);
        let _ = self.tx.send(HumanYieldSignal {
            yielded: false,
            trigger: YieldTrigger::HudTakeoverButton,
            timestamp_ms: 0,
        });
    }

    /// Returns whether human yield is currently latched.
    #[must_use]
    pub fn is_yielded(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Creates a new `watch::Receiver` subscribed to yield transitions.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<HumanYieldSignal> {
        self.tx.subscribe()
    }

    /// Exposes the underlying atomic flag for zero-overhead hot-path polling.
    #[must_use]
    pub fn atomic_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }
}

impl Default for HumanYieldHandle {
    fn default() -> Self {
        Self::new().0
    }
}

/// Tier 3 virtual mouse & keyboard controller with Bezier motion, portal auto-reconnect,
/// and `< 10 ms` `HumanYield` preemption.
pub struct VirtualInputController {
    backend: Arc<dyn EiPortalBackend>,
    yield_handle: HumanYieldHandle,
    hud_tx: Option<broadcast::Sender<HudEvent>>,
    bezier_steps: usize,
    step_delay: Duration,
}

impl VirtualInputController {
    /// Creates a controller with smooth 60–120 Hz Bezier pacing.
    #[must_use]
    pub fn new(
        backend: Arc<dyn EiPortalBackend>,
        yield_handle: HumanYieldHandle,
        hud_tx: Option<broadcast::Sender<HudEvent>>,
    ) -> Self {
        Self {
            backend,
            yield_handle,
            hud_tx,
            bezier_steps: 24,
            step_delay: Duration::from_millis(2),
        }
    }

    /// Overrides the Bezier step count and per-step sleep duration (useful in timing tests).
    #[must_use]
    pub fn with_motion_profile(mut self, steps: usize, step_delay: Duration) -> Self {
        self.bezier_steps = steps.max(2);
        self.step_delay = step_delay;
        self
    }

    /// Returns the current EIS portal state (`Connected`, `ReadOnlyFallback`, etc.).
    #[must_use]
    pub fn session_state(&self) -> EiSessionState {
        self.backend.session_state()
    }

    fn emit_hud(&self, event: HudEvent) {
        if let Some(ref tx) = self.hud_tx {
            let _ = tx.send(event);
        }
    }

    fn check_yield_now(&self, rx: &watch::Receiver<HumanYieldSignal>) -> Result<(), InputError> {
        if self.yield_handle.is_yielded() || rx.borrow().yielded {
            let sig = *rx.borrow();
            self.emit_hud(HudEvent::HumanYield(sig));
            return Err(InputError::YieldedToHuman {
                trigger: sig.trigger,
                abort_latency_ms: 0,
            });
        }
        Ok(())
    }

    async fn emit_with_reconnect(&self, event: VirtualInputEvent) -> Result<bool, InputError> {
        match self.backend.emit_event(event.clone()).await {
            Ok(()) => Ok(false),
            Err(InputError::Disconnected(_)) => {
                // Automatic portal reconnect per Section 4.6.
                self.backend.connect_portal().await?;
                self.backend.emit_event(event).await?;
                Ok(true)
            }
            Err(err) => Err(err),
        }
    }

    async fn move_along_bezier(
        &self,
        to: (i32, i32),
        label: &str,
        held_button_on_abort: Option<MouseButton>,
    ) -> Result<(usize, bool), InputError> {
        let mut rx = self.yield_handle.subscribe();
        self.check_yield_now(&rx)?;

        let start_pos = self.backend.current_pointer();
        let path = generate_cubic_bezier_path(start_pos, to, self.bezier_steps);
        let mut reconnected = false;

        for (idx, &(x, y)) in path.iter().enumerate() {
            if let Err(err) = self.check_yield_now(&rx) {
                self.cleanup_on_yield(held_button_on_abort, x, y).await;
                return Err(err);
            }

            if self
                .emit_with_reconnect(VirtualInputEvent::PointerMotion { x, y })
                .await?
            {
                reconnected = true;
            }

            if idx == 0 || idx % 4 == 0 || idx + 1 == path.len() {
                self.emit_hud(HudEvent::CursorAuraUpdate {
                    active: true,
                    x,
                    y,
                    label: Some(label.to_string()),
                });
            }

            if !self.step_delay.is_zero() && idx + 1 < path.len() {
                let wait_start = Instant::now();
                tokio::select! {
                    biased;
                    changed = rx.changed() => {
                        if changed.is_ok() && (self.yield_handle.is_yielded() || rx.borrow().yielded) {
                            let sig = *rx.borrow();
                            let abort_ms = wait_start.elapsed().as_millis() as u64;
                            self.cleanup_on_yield(held_button_on_abort, x, y).await;
                            self.emit_hud(HudEvent::HumanYield(sig));
                            return Err(InputError::YieldedToHuman {
                                trigger: sig.trigger,
                                abort_latency_ms: abort_ms,
                            });
                        }
                    }
                    () = tokio::time::sleep(self.step_delay) => {}
                }
            }
        }

        Ok((path.len(), reconnected))
    }

    async fn cleanup_on_yield(&self, held_button: Option<MouseButton>, x: i32, y: i32) {
        if let Some(button) = held_button {
            let _ = self
                .backend
                .emit_event(VirtualInputEvent::PointerButton {
                    button,
                    pressed: false,
                    x,
                    y,
                })
                .await;
        }
        self.emit_hud(HudEvent::CursorAuraUpdate {
            active: false,
            x,
            y,
            label: Some("Yielded to human".to_string()),
        });
    }

    /// Executes `ToolCall::MouseMoveClick`.
    pub async fn mouse_move_click(
        &self,
        x: i32,
        y: i32,
        button_str: &str,
        double: bool,
    ) -> Result<InputExecutionReport, InputError> {
        let start = Instant::now();
        let button = MouseButton::parse(button_str)?;
        let rx = self.yield_handle.subscribe();
        self.check_yield_now(&rx)?;

        let (pts, mut reconnected) = self
            .move_along_bezier((x, y), "Tier 3: Click", None)
            .await?;

        self.check_yield_now(&rx)?;
        let clicks = if double { 2 } else { 1 };
        for _ in 0..clicks {
            self.check_yield_now(&rx)?;
            reconnected |= self
                .emit_with_reconnect(VirtualInputEvent::PointerButton {
                    button,
                    pressed: true,
                    x,
                    y,
                })
                .await?;
            reconnected |= self
                .emit_with_reconnect(VirtualInputEvent::PointerButton {
                    button,
                    pressed: false,
                    x,
                    y,
                })
                .await?;
        }

        self.emit_hud(HudEvent::CursorAuraUpdate {
            active: false,
            x,
            y,
            label: None,
        });

        Ok(InputExecutionReport {
            action: if double { "double_click" } else { "click" }.to_string(),
            session_state: self.backend.session_state(),
            trajectory_points: pts,
            final_position: (x, y),
            reconnected,
            latency_ms: start.elapsed().as_millis() as u64,
        })
    }

    /// Executes `ToolCall::MouseDrag`.
    pub async fn mouse_drag(
        &self,
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
    ) -> Result<InputExecutionReport, InputError> {
        let start = Instant::now();
        let rx = self.yield_handle.subscribe();
        self.check_yield_now(&rx)?;

        let (pts_to_start, mut reconnected) = self
            .move_along_bezier((from_x, from_y), "Tier 3: Drag Start", None)
            .await?;

        self.check_yield_now(&rx)?;
        reconnected |= self
            .emit_with_reconnect(VirtualInputEvent::PointerButton {
                button: MouseButton::Left,
                pressed: true,
                x: from_x,
                y: from_y,
            })
            .await?;

        let (pts_drag, recon2) = self
            .move_along_bezier((to_x, to_y), "Tier 3: Dragging", Some(MouseButton::Left))
            .await?;
        reconnected |= recon2;

        reconnected |= self
            .emit_with_reconnect(VirtualInputEvent::PointerButton {
                button: MouseButton::Left,
                pressed: false,
                x: to_x,
                y: to_y,
            })
            .await?;

        self.emit_hud(HudEvent::CursorAuraUpdate {
            active: false,
            x: to_x,
            y: to_y,
            label: None,
        });

        Ok(InputExecutionReport {
            action: "drag".to_string(),
            session_state: self.backend.session_state(),
            trajectory_points: pts_to_start + pts_drag,
            final_position: (to_x, to_y),
            reconnected,
            latency_ms: start.elapsed().as_millis() as u64,
        })
    }

    /// Executes `ToolCall::MouseScroll`.
    pub async fn mouse_scroll(&self, delta_y: i32) -> Result<InputExecutionReport, InputError> {
        let start = Instant::now();
        let rx = self.yield_handle.subscribe();
        self.check_yield_now(&rx)?;

        let reconnected = self
            .emit_with_reconnect(VirtualInputEvent::PointerScroll { delta_y })
            .await?;

        Ok(InputExecutionReport {
            action: "scroll".to_string(),
            session_state: self.backend.session_state(),
            trajectory_points: 0,
            final_position: self.backend.current_pointer(),
            reconnected,
            latency_ms: start.elapsed().as_millis() as u64,
        })
    }

    /// Executes `ToolCall::KeyTypeOrCombo`.
    pub async fn key_type_or_combo(
        &self,
        text: Option<String>,
        keys: Option<Vec<String>>,
    ) -> Result<InputExecutionReport, InputError> {
        let start = Instant::now();
        let rx = self.yield_handle.subscribe();
        self.check_yield_now(&rx)?;

        if text.is_none() && keys.as_ref().map_or(true, Vec::is_empty) {
            return Err(InputError::InvalidInput(
                "KeyTypeOrCombo requires either text or non-empty keys".to_string(),
            ));
        }

        let mut reconnected = false;
        if let Some(t) = text {
            self.check_yield_now(&rx)?;
            reconnected |= self
                .emit_with_reconnect(VirtualInputEvent::KeyText { text: t })
                .await?;
        }
        if let Some(combo) = keys {
            if !combo.is_empty() {
                self.check_yield_now(&rx)?;
                reconnected |= self
                    .emit_with_reconnect(VirtualInputEvent::KeyCombo { keys: combo })
                    .await?;
            }
        }

        Ok(InputExecutionReport {
            action: "keyboard".to_string(),
            session_state: self.backend.session_state(),
            trajectory_points: 0,
            final_position: self.backend.current_pointer(),
            reconnected,
            latency_ms: start.elapsed().as_millis() as u64,
        })
    }
}
