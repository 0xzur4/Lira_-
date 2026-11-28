//! Isolated Zero-Keylogger `evdev` Mouse & ESC Yield Watcher
//! (`LiraiOS-Plan.md` Section 0 #4, Section 1, Step 2, Section 8).
//!
//! ## CRITICAL SECURITY INVARIANT (Audit Fix #4)
//! This module ONLY inspects:
//! - `EV_REL` (`0x02`) with code `REL_X` (`0x00`) or `REL_Y` (`0x01`) and non-zero delta
//! - `EV_KEY` (`0x01`) with code `KEY_ESC` (`1`) and key-down/repeat (`value > 0`)
//!
//! ALL other keycodes (including every alphanumeric key `KEY_A`..`KEY_Z`, digits, symbols,
//! space, enter, and modifiers) are IMMEDIATELY DISCARDED without ever being stored,
//! logged, buffered, or forwarded across IPC. Only a minimal [`HumanYieldSignal`] boolean
//! event is broadcast in `< 10 ms`.

use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use std::sync::Arc;

use lirai_proto::{HumanYieldSignal, YieldTrigger};
use tokio::sync::broadcast;

use crate::guard::current_unix_ms;

/// Linux `<linux/input-event-codes.h>` key event type (`EV_KEY`).
pub const EV_KEY: u16 = 0x01;
/// Linux `<linux/input-event-codes.h>` relative axis event type (`EV_REL`).
pub const EV_REL: u16 = 0x02;
/// Relative pointer X movement (`REL_X`).
pub const REL_X: u16 = 0x00;
/// Relative pointer Y movement (`REL_Y`).
pub const REL_Y: u16 = 0x01;
/// Physical Escape key (`KEY_ESC`).
pub const KEY_ESC: u16 = 1;

/// Exact size of Linux 64-bit `struct input_event` in bytes.
pub const RAW_INPUT_EVENT_SIZE: usize = 24;

/// Raw 24-byte Linux `struct input_event` ABI representation (`<linux/input.h>`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawInputEvent {
    pub tv_sec: i64,
    pub tv_usec: i64,
    pub ev_type: u16,
    pub code: u16,
    pub value: i32,
}

const _: () = assert!(std::mem::size_of::<RawInputEvent>() == RAW_INPUT_EVENT_SIZE);

impl RawInputEvent {
    /// Constructs a raw `evdev` event with the specified type, code, and value.
    #[must_use]
    pub const fn new(ev_type: u16, code: u16, value: i32) -> Self {
        Self {
            tv_sec: 0,
            tv_usec: 0,
            ev_type,
            code,
            value,
        }
    }

    /// Decodes a 24-byte little-endian Linux `input_event` frame without `unsafe`.
    #[must_use]
    pub fn from_le_bytes(buf: &[u8; RAW_INPUT_EVENT_SIZE]) -> Self {
        let tv_sec = i64::from_le_bytes([
            buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
        ]);
        let tv_usec = i64::from_le_bytes([
            buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
        ]);
        let ev_type = u16::from_le_bytes([buf[16], buf[17]]);
        let code = u16::from_le_bytes([buf[18], buf[19]]);
        let value = i32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
        Self {
            tv_sec,
            tv_usec,
            ev_type,
            code,
            value,
        }
    }

    /// Encodes this `RawInputEvent` into its exact 24-byte Linux `input_event` binary form.
    #[must_use]
    pub fn to_le_bytes(self) -> [u8; RAW_INPUT_EVENT_SIZE] {
        let mut out = [0u8; RAW_INPUT_EVENT_SIZE];
        out[0..8].copy_from_slice(&self.tv_sec.to_le_bytes());
        out[8..16].copy_from_slice(&self.tv_usec.to_le_bytes());
        out[16..18].copy_from_slice(&self.ev_type.to_le_bytes());
        out[18..20].copy_from_slice(&self.code.to_le_bytes());
        out[20..24].copy_from_slice(&self.value.to_le_bytes());
        out
    }
}

/// Strictly filters a raw Linux `evdev` event under the zero-keylogger invariant.
///
/// ONLY `(EV_REL, REL_X | REL_Y, value != 0)` and `(EV_KEY, KEY_ESC, value > 0)` return `Some`.
/// Every other event (including every letter/number/symbol keystroke) returns `None` immediately.
#[inline]
#[must_use]
pub const fn classify_evdev_event(ev: RawInputEvent) -> Option<YieldTrigger> {
    match (ev.ev_type, ev.code) {
        (EV_REL, REL_X) | (EV_REL, REL_Y) if ev.value != 0 => Some(YieldTrigger::PhysicalMouseMove),
        (EV_KEY, KEY_ESC) if ev.value > 0 => Some(YieldTrigger::EscapeKey),
        _ => None,
    }
}

/// Isolated `HumanYieldSignal` broadcaster consuming raw 24-byte Linux `evdev` frames.
pub struct YieldWatcher {
    tx: broadcast::Sender<HumanYieldSignal>,
    debounce_ms: u64,
    last_emit_ms: AtomicU64,
}

impl std::fmt::Debug for YieldWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YieldWatcher")
            .field("debounce_ms", &self.debounce_ms)
            .field("subscribers", &self.tx.receiver_count())
            .finish()
    }
}

impl Default for YieldWatcher {
    fn default() -> Self {
        Self::new(256, 0)
    }
}

impl YieldWatcher {
    /// Creates a new [`YieldWatcher`] with the given broadcast channel capacity and debounce window.
    #[must_use]
    pub fn new(capacity: usize, debounce_ms: u64) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(16));
        Self {
            tx,
            debounce_ms,
            last_emit_ms: AtomicU64::new(0),
        }
    }

    /// Subscribes to live [`HumanYieldSignal`] notifications (`< 10 ms` latency).
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<HumanYieldSignal> {
        self.tx.subscribe()
    }

    /// Processes a raw 24-byte Linux `input_event` buffer from `/dev/input/event*`.
    ///
    /// Returns `Some(HumanYieldSignal)` ONLY for `REL_X`, `REL_Y`, or `KEY_ESC`;
    /// discards all other keycodes immediately with zero memory retention.
    pub fn process_raw_bytes(&self, bytes: &[u8; RAW_INPUT_EVENT_SIZE]) -> Option<HumanYieldSignal> {
        let ev = RawInputEvent::from_le_bytes(bytes);
        self.process_event(ev)
    }

    /// Processes a decoded [`RawInputEvent`] and broadcasts [`HumanYieldSignal`] if whitelisted.
    pub fn process_event(&self, ev: RawInputEvent) -> Option<HumanYieldSignal> {
        let trigger = classify_evdev_event(ev)?;
        self.emit_trigger(trigger)
    }

    /// Emits a [`HumanYieldSignal`] triggered by the HUD takeover button.
    pub fn emit_hud_takeover(&self) -> HumanYieldSignal {
        let sig = HumanYieldSignal::active(YieldTrigger::HudTakeoverButton, current_unix_ms());
        let _ = self.tx.send(sig);
        sig
    }

    fn emit_trigger(&self, trigger: YieldTrigger) -> Option<HumanYieldSignal> {
        let now_ms = current_unix_ms();

        // Optional rate-limiting for high-DPI pointer bursts while never suppressing Escape.
        if self.debounce_ms > 0 && trigger == YieldTrigger::PhysicalMouseMove {
            let prev = self.last_emit_ms.load(Ordering::Relaxed);
            if now_ms.saturating_sub(prev) < self.debounce_ms {
                return None;
            }
            self.last_emit_ms.store(now_ms, Ordering::Relaxed);
        }

        let signal = HumanYieldSignal::active(trigger, now_ms);
        let _ = self.tx.send(signal);
        Some(signal)
    }

    /// Spawns asynchronous `/dev/input/event*` readers on Linux hosts to emit `< 10 ms`
    /// [`HumanYieldSignal`] events on physical mouse motion or `KEY_ESC`.
    #[cfg(target_os = "linux")]
    pub fn spawn_linux_evdev_readers(
        self: &Arc<Self>,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let mut handles = Vec::new();
        let Ok(entries) = std::fs::read_dir("/dev/input") else {
            tracing::warn!("could not enumerate /dev/input for evdev yield watcher");
            return handles;
        };

        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if !name_str.starts_with("event") {
                continue;
            }
            let dev_path = entry.path();
            let watcher = Arc::clone(self);
            let mut stop_rx = shutdown.clone();

            let handle = tokio::spawn(async move {
                use tokio::io::AsyncReadExt;

                let Ok(mut file) = tokio::fs::File::open(&dev_path).await else {
                    return;
                };
                let mut buf = [0u8; RAW_INPUT_EVENT_SIZE];
                loop {
                    tokio::select! {
                        changed = stop_rx.changed() => {
                            if changed.is_err() || *stop_rx.borrow() {
                                break;
                            }
                        }
                        res = file.read_exact(&mut buf) => {
                            match res {
                                Ok(_) => {
                                    let _ = watcher.process_raw_bytes(&buf);
                                }
                                Err(_) => break,
                            }
                        }
                    }
                }
            });
            handles.push(handle);
        }
        handles
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// Linux QWERTY letter keycodes (`KEY_A`..`KEY_Z` in `<linux/input-event-codes.h>`).
    const LINUX_LETTER_KEYCODES: &[u16] = &[
        16, 17, 18, 19, 20, 21, 22, 23, 24, 25, // Q W E R T Y U I O P
        30, 31, 32, 33, 34, 35, 36, 37, 38,     // A S D F G H J K L
        44, 45, 46, 47, 48, 49, 50,             // Z X C V B N M
    ];

    #[tokio::test]
    async fn emits_human_yield_under_10ms_for_rel_xy_and_esc_and_drops_all_letters() {
        let watcher = YieldWatcher::new(64, 0);
        let mut rx = watcher.subscribe();

        // 1. REL_X physical mouse move emits HumanYieldSignal < 10 ms.
        let t0 = Instant::now();
        let rel_x_bytes = RawInputEvent::new(EV_REL, REL_X, 5).to_le_bytes();
        assert!(watcher.process_raw_bytes(&rel_x_bytes).is_some());
        let sig_x = rx.recv().await.expect("should receive REL_X yield");
        let lat_x = t0.elapsed();
        assert!(sig_x.yielded);
        assert_eq!(sig_x.trigger, YieldTrigger::PhysicalMouseMove);
        assert!(
            lat_x.as_millis() < 10,
            "REL_X yield latency {} ms exceeded 10 ms SLA",
            lat_x.as_millis()
        );

        // 2. REL_Y physical mouse move emits HumanYieldSignal < 10 ms.
        let t1 = Instant::now();
        let rel_y_bytes = RawInputEvent::new(EV_REL, REL_Y, -3).to_le_bytes();
        assert!(watcher.process_raw_bytes(&rel_y_bytes).is_some());
        let sig_y = rx.recv().await.expect("should receive REL_Y yield");
        assert!(sig_y.yielded);
        assert_eq!(sig_y.trigger, YieldTrigger::PhysicalMouseMove);
        assert!(t1.elapsed().as_millis() < 10);

        // 3. KEY_ESC press emits HumanYieldSignal < 10 ms (key release value=0 ignored).
        assert!(watcher
            .process_raw_bytes(&RawInputEvent::new(EV_KEY, KEY_ESC, 0).to_le_bytes())
            .is_none());
        let t2 = Instant::now();
        let esc_bytes = RawInputEvent::new(EV_KEY, KEY_ESC, 1).to_le_bytes();
        assert!(watcher.process_raw_bytes(&esc_bytes).is_some());
        let sig_esc = rx.recv().await.expect("should receive KEY_ESC yield");
        assert!(sig_esc.yielded);
        assert_eq!(sig_esc.trigger, YieldTrigger::EscapeKey);
        assert!(t2.elapsed().as_millis() < 10);

        // 4. ZERO KEYLOGGER INVARIANT: every letter key A..Z, digits, Enter, Space MUST be dropped!
        for &keycode in LINUX_LETTER_KEYCODES
            .iter()
            .chain(&[2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 28, 57])
        {
            for value in [0, 1, 2] {
                let raw = RawInputEvent::new(EV_KEY, keycode, value).to_le_bytes();
                assert!(
                    watcher.process_raw_bytes(&raw).is_none(),
                    "non-ESC keycode {keycode} (val={value}) MUST be strictly discarded"
                );
            }
        }

        // Verify broadcast channel received ZERO signals from all those keystrokes.
        assert!(
            rx.try_recv().is_err(),
            "no yield signal may ever be emitted for alphanumeric keystrokes"
        );
    }
}
