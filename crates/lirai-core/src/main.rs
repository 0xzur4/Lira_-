//! Entry point for `lirai-core` — User Session OS Control Daemon (`$XDG_RUNTIME_DIR/lirai/core.sock`).

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use lirai_core::app_hub::{HardwareProbe, LinuxHardwareProbe};
use lirai_core::{run_core_server, CoreDaemon};
use lirai_proto::{
    IpcListener, IpcStream, PrivilegedRequest, PrivilegedResponse, SocketPaths,
};
use tokio::sync::watch;
use tracing::{info, warn};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let paths = SocketPaths::resolve();
    let hw = LinuxHardwareProbe.snapshot();
    let daemon = Arc::new(CoreDaemon::production(&paths, hw.recommended_profile));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Background bridge subscribing to `lirai-privileged`'s evdev HumanYield stream (< 10 ms).
    let yield_daemon = Arc::clone(&daemon);
    let priv_socket = paths.privileged.clone();
    let mut yield_shutdown = shutdown_rx.clone();
    tokio::spawn(async move {
        loop {
            if *yield_shutdown.borrow() {
                break;
            }
            match IpcStream::connect(&priv_socket).await {
                Ok(mut stream) => {
                    if stream.send(&PrivilegedRequest::SubscribeHumanYield).await.is_ok() {
                        info!(socket = %priv_socket.display(), "subscribed to lirai-privileged HumanYield stream");
                        loop {
                            tokio::select! {
                                biased;
                                _ = yield_shutdown.changed() => {
                                    if *yield_shutdown.borrow() {
                                        return;
                                    }
                                }
                                msg = stream.recv_opt::<PrivilegedResponse>() => {
                                    match msg {
                                        Ok(Some(PrivilegedResponse::HumanYield(sig))) => {
                                            yield_daemon.notify_human_yield(sig);
                                        }
                                        Ok(Some(_)) => {}
                                        Ok(None) | Err(_) => break,
                                    }
                                }
                            }
                        }
                    }
                }
                Err(_) => {
                    // Privileged daemon may still be starting; retry smoothly.
                }
            }
            tokio::select! {
                _ = yield_shutdown.changed() => {
                    if *yield_shutdown.borrow() {
                        break;
                    }
                }
                () = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
        }
    });

    // Graceful Ctrl-C / SIGTERM listener.
    let signal_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            info!("received shutdown signal");
            let _ = signal_tx.send(true);
        }
    });

    let listener = IpcListener::bind(&paths.core).await?;
    info!(
        socket = %paths.core.display(),
        profile = ?hw.recommended_profile,
        "lirai-core user daemon started"
    );

    if let Err(err) = run_core_server(listener, daemon, shutdown_rx).await {
        warn!(error = %err, "lirai-core server exited with error");
        return Err(err.into());
    }

    Ok(())
}
