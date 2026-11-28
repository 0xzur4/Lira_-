use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use lirai_lan_worker::{
    LanOffloadServer, LanPeerInfo, LlamaServerBackend, MdnsBeacon, PairingAuth, PeerTable,
    DEFAULT_LLAMA_SERVER_ADDR, DEFAULT_OFFLOAD_PORT, MDNS_SERVICE_TYPE,
};
use lirai_proto::SocketPaths;
use tokio::sync::watch;
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();

    let paths = SocketPaths::resolve();
    let port: u16 = std::env::var("LIRAI_LAN_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_OFFLOAD_PORT);
    let llama_addr = std::env::var("LIRAI_LLAMA_ADDR")
        .unwrap_or_else(|_| DEFAULT_LLAMA_SERVER_ADDR.to_string());
    let gpu_model =
        std::env::var("LIRAI_GPU_MODEL").unwrap_or_else(|_| "RTX-LAN-Worker".to_string());
    let vram_total_mb: u64 = std::env::var("LIRAI_VRAM_TOTAL_MB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(16_384);
    let vram_free_mb: u64 = std::env::var("LIRAI_VRAM_FREE_MB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(14_336);
    let active_model = std::env::var("LIRAI_ACTIVE_MODEL")
        .unwrap_or_else(|_| "Qwen3-30B-A3B-Q4_K_M".to_string());
    let secret = std::env::var("LIRAI_LAN_SECRET")
        .unwrap_or_else(|_| Uuid::new_v4().simple().to_string());

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    let advertise_ip: IpAddr = std::env::var("LIRAI_ADVERTISE_IP")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let advertise_addr = SocketAddr::new(advertise_ip, port);

    let peer_info = LanPeerInfo {
        worker_id: format!("worker-{}", &Uuid::new_v4().simple().to_string()[..8]),
        hostname: "lirai-rtx-node.local".to_string(),
        service_type: MDNS_SERVICE_TYPE.to_string(),
        endpoint: advertise_addr,
        gpu_model,
        vram_total_mb,
        vram_free_mb,
        active_model: active_model.clone(),
        ttl_seconds: 120,
    };

    tracing::info!(
        worker_id = %peer_info.worker_id,
        bind = %bind_addr,
        advertise = %advertise_addr,
        llama = %llama_addr,
        brain_socket = %paths.brain.display(),
        "starting lirai-lan-worker"
    );

    let auth = Arc::new(PairingAuth::new(secret.into_bytes()));
    let backend = Arc::new(LlamaServerBackend::new(llama_addr, active_model));
    let server = LanOffloadServer::bind_tcp(bind_addr, peer_info.clone(), auth, backend).await?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let peer_table = Arc::new(Mutex::new(PeerTable::new()));
    if let Ok(beacon) = MdnsBeacon::bind_multicast(peer_info, peer_table).await {
        let beacon_rx = shutdown_rx.clone();
        tokio::spawn(async move {
            if let Err(err) = beacon.run(Duration::from_secs(30), beacon_rx).await {
                tracing::warn!(error = %err, "mDNS beacon stopped");
            }
        });
    } else {
        tracing::warn!("unable to bind UDP multicast 224.0.0.251:5353; running TCP offload only");
    }

    tokio::select! {
        res = server.serve(shutdown_rx) => res?,
        _ = tokio::signal::ctrl_c() => {
            tracing::info!("shutting down lirai-lan-worker");
            let _ = shutdown_tx.send(true);
        }
    }

    Ok(())
}
