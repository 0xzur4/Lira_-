//! `lirai-brain` user-session daemon entrypoint (`$XDG_RUNTIME_DIR/lirai/brain.sock`).

use std::sync::Arc;

use anyhow::Result;
use lirai_brain::{BrainRuntime, BrainServer};
use lirai_proto::SocketPaths;
use tokio::sync::watch;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let paths = SocketPaths::resolve();
    let runtime = Arc::new(BrainRuntime::build_default()?);

    if !runtime.db.is_ai_enabled()? {
        tracing::info!(
            "os_settings.ai_enabled = false (Pure OS Mode): keeping inference unloaded while serving minimal toggle IPC"
        );
    }

    let server = BrainServer::bind(&paths.brain, runtime).await?;
    tracing::info!(
        socket = %server.socket_path().display(),
        "lirai-brain daemon listening"
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("lirai-brain received shutdown signal");
        let _ = shutdown_tx.send(true);
    });

    server.serve(shutdown_rx).await?;
    Ok(())
}
