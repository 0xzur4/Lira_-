//! `lirai-voice` user-session daemon entry point (`$XDG_RUNTIME_DIR/lirai/voice.sock`).
//!
//! Runs the full-duplex PipeWire AEC + Silero VAD v5 + openWakeWord + Sherpa-ONNX STT +
//! Piper/Kokoro streaming TTS engine and respects clean `SIGTERM` / `SIGINT` and Pure OS
//! (`AI Off`) shutdown (Sections 1, 2.5B, 4.6 & Step 6).

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use lirai_proto::SocketPaths;
use tokio::sync::Mutex;

use lirai_voice::audio_pipewire::AudioDeviceInfo;
use lirai_voice::{VoiceCoordinator, VoiceDaemonConfig, VoiceIpcServer};

fn is_pure_os_disabled() -> bool {
    let env_disabled = std::env::var("LIRAI_AI_ENABLED")
        .ok()
        .map(|v| {
            let s = v.trim().to_ascii_lowercase();
            matches!(s.as_str(), "0" | "false" | "off" | "disabled")
        })
        .unwrap_or(false);
    if env_disabled {
        return true;
    }

    // Match systemd `ConditionPathExists=!%E/lirai/pure-os-mode` from lirai-voice.service
    let config_dir = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        });
    config_dir
        .map(|dir| dir.join("lirai").join("pure-os-mode").exists())
        .unwrap_or(false)
}

fn resolve_socket_path() -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--socket" {
            if let Some(path) = args.next() {
                return PathBuf::from(path);
            }
        }
    }
    if let Ok(override_path) = std::env::var("LIRAI_VOICE_SOCK") {
        if !override_path.trim().is_empty() {
            return PathBuf::from(override_path);
        }
    }
    SocketPaths::resolve().voice
}

fn discover_initial_devices() -> Vec<AudioDeviceInfo> {
    #[cfg(target_os = "linux")]
    {
        use lirai_voice::audio_pipewire::{AudioBackend, PipeWireBackend, SpeakerPlaybackBuffer};
        let probe = PipeWireBackend::new(SpeakerPlaybackBuffer::new(16));
        match probe.list_input_devices() {
            Ok(devs) => devs,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "PipeWire unavailable during startup; entering crash-free TextFallback (Super+Space)"
                );
                Vec::new()
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    if is_pure_os_disabled() {
        tracing::info!("Lirai OS Pure OS Mode (AI Off) active — lirai-voice exiting cleanly");
        return Ok(());
    }

    let socket_path = resolve_socket_path();
    let mut config = VoiceDaemonConfig::default();
    config.socket_path = socket_path.clone();

    let initial_devices = discover_initial_devices();
    let coordinator = Arc::new(Mutex::new(VoiceCoordinator::new(config, initial_devices)));
    let server = VoiceIpcServer::bind(&socket_path, Arc::clone(&coordinator)).await?;
    let shutdown_tx = server.shutdown_sender();

    // Spawn Linux PipeWire hotplug watcher when running on Arch Linux target.
    #[cfg(target_os = "linux")]
    let hotplug_handles = {
        use lirai_voice::audio_pipewire::{AudioDeviceEvent, PipeWireBackend};
        let (dev_tx, mut dev_rx) = tokio::sync::mpsc::channel::<AudioDeviceEvent>(32);
        let monitor_handle =
            PipeWireBackend::spawn_hotplug_monitor(dev_tx, shutdown_tx.subscribe());

        let coord_hp = Arc::clone(&coordinator);
        let event_tx = server.event_sender();
        let mut hp_shutdown = shutdown_tx.subscribe();
        let dispatch_handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = hp_shutdown.changed() => {
                        if *hp_shutdown.borrow() {
                            break;
                        }
                    }
                    maybe_ev = dev_rx.recv() => {
                        let Some(dev_ev) = maybe_ev else { break; };
                        let voice_ev = {
                            let mut guard = coord_hp.lock().await;
                            guard.handle_hotplug_event(dev_ev)
                        };
                        if let Some(ev) = voice_ev {
                            let _ = event_tx.send(ev);
                        }
                    }
                }
            }
        });
        (monitor_handle, dispatch_handle)
    };

    // Graceful OS signal handler (`SIGINT` + Linux `SIGTERM` for systemd / Pure OS stop).
    let sig_shutdown = shutdown_tx.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    tracing::info!("SIGINT received — stopping lirai-voice");
                }
                _ = async {
                    if let Some(ref mut s) = sigterm {
                        let _ = s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    tracing::info!("SIGTERM received — stopping lirai-voice cleanly");
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("Ctrl+C received — stopping lirai-voice");
        }
        let _ = sig_shutdown.send(true);
    });

    server.run().await?;

    #[cfg(target_os = "linux")]
    {
        let (monitor_handle, dispatch_handle) = hotplug_handles;
        let _ = monitor_handle.await;
        let _ = dispatch_handle.await;
    }

    tracing::info!("lirai-voice shut down cleanly");
    Ok(())
}
