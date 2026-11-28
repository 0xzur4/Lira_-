//! `lirai-privileged` systemd system daemon entrypoint (`/run/lirai-sys/priv.sock`).

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use lirai_proto::SocketPaths;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

use lirai_privileged::{PrivilegedServer, PrivilegedState};

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let paths = SocketPaths::resolve();
    let state = build_runtime_state()?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    #[cfg(target_os = "linux")]
    let evdev_handles = state
        .yield_watcher
        .spawn_linux_evdev_readers(shutdown_rx.clone());

    let server = PrivilegedServer::bind(&paths.privileged, Arc::clone(&state)).await?;
    tracing::info!(
        socket = %server.socket_path().display(),
        "lirai-privileged daemon listening"
    );

    let ctrl_c_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            tracing::info!("received shutdown signal; stopping lirai-privileged");
            let _ = ctrl_c_tx.send(true);
        }
    });

    server.serve(shutdown_rx).await?;

    #[cfg(target_os = "linux")]
    for handle in evdev_handles {
        handle.abort();
    }

    Ok(())
}

fn build_runtime_state() -> Result<Arc<PrivilegedState>> {
    if let Ok(sandbox_dir) = std::env::var("LIRAI_PRIV_SANDBOX_DIR") {
        let dir = PathBuf::from(sandbox_dir);
        tracing::info!(dir = %dir.display(), "starting lirai-privileged in sandboxed backend mode");
        return Ok(Arc::new(PrivilegedState::new_sandboxed(&dir)?));
    }

    #[cfg(target_os = "linux")]
    {
        Ok(Arc::new(PrivilegedState::new_linux_production()?))
    }

    #[cfg(not(target_os = "linux"))]
    {
        let fallback_dir = std::env::temp_dir().join("lirai-privileged-dev");
        tracing::info!(
            dir = %fallback_dir.display(),
            "non-Linux host detected; using local sandboxed backend"
        );
        Ok(Arc::new(PrivilegedState::new_sandboxed(&fallback_dir)?))
    }
}
