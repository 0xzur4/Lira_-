use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use thiserror::Error;
use tokio::net::UdpSocket;
use tokio::sync::watch;

use crate::protocol::{LanPeerInfo, MDNS_MULTICAST_ADDR, MDNS_PORT, MDNS_SERVICE_TYPE};

const DNS_TYPE_A: u16 = 1;
const DNS_TYPE_PTR: u16 = 12;
const DNS_TYPE_TXT: u16 = 16;
const DNS_TYPE_SRV: u16 = 33;
const DNS_CLASS_IN: u16 = 1;
const DNS_FLAG_RESPONSE_AUTH: u16 = 0x8400;

/// Errors returned while encoding, decoding, or transporting mDNS-SD service packets.
#[derive(Debug, Error)]
pub enum MdnsError {
    #[error("mDNS packet truncated or malformed: {0}")]
    MalformedPacket(String),

    #[error("DNS label exceeds 63 bytes: {0}")]
    LabelTooLong(String),

    #[error("mDNS socket I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Entry tracked inside [`PeerTable`] with monotonic TTL expiration and UTC telemetry.
#[derive(Debug, Clone)]
pub struct PeerEntry {
    pub info: LanPeerInfo,
    pub expires_at: Instant,
    pub last_seen_utc: String,
}

/// Thread-safe peer discovery table with automatic RFC 6762 TTL expiry and VRAM ranking.
#[derive(Debug, Default)]
pub struct PeerTable {
    peers: HashMap<String, PeerEntry>,
}

impl PeerTable {
    /// Creates an empty peer table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            peers: HashMap::new(),
        }
    }

    /// Inserts or refreshes a discovered peer.
    ///
    /// Per RFC 6762 §10.1, a packet with `ttl_seconds == 0` acts as a goodbye record and
    /// immediately removes the peer from the table.
    pub fn upsert(&mut self, info: LanPeerInfo, now: Instant) {
        if info.ttl_seconds == 0 {
            self.peers.remove(&info.worker_id);
            return;
        }
        let expires_at = now + Duration::from_secs(u64::from(info.ttl_seconds));
        let entry = PeerEntry {
            last_seen_utc: Utc::now().to_rfc3339(),
            expires_at,
            info,
        };
        self.peers.insert(entry.info.worker_id.clone(), entry);
    }

    /// Decodes a raw mDNS-SD UDP packet and updates the peer table if it matches `_lirai-infer._tcp.local`.
    pub fn ingest_packet(
        &mut self,
        packet: &[u8],
        now: Instant,
    ) -> Result<Option<LanPeerInfo>, MdnsError> {
        let maybe_peer = decode_mdns_announcement(packet)?;
        if let Some(peer) = maybe_peer.clone() {
            self.upsert(peer, now);
        }
        Ok(maybe_peer)
    }

    /// Evicts all peers whose TTL has expired at `now`. Returns the number of evicted peers.
    pub fn evict_expired(&mut self, now: Instant) -> usize {
        let before = self.peers.len();
        self.peers.retain(|_, entry| now < entry.expires_at);
        before.saturating_sub(self.peers.len())
    }

    /// Returns all currently live peers sorted by `vram_free_mb` descending.
    pub fn active_peers(&mut self, now: Instant) -> Vec<LanPeerInfo> {
        self.evict_expired(now);
        let mut list: Vec<LanPeerInfo> = self.peers.values().map(|e| e.info.clone()).collect();
        list.sort_by(|a, b| {
            b.vram_free_mb
                .cmp(&a.vram_free_mb)
                .then_with(|| a.worker_id.cmp(&b.worker_id))
        });
        list
    }

    /// Picks the live LAN worker with the highest free VRAM meeting `min_vram_mb`.
    pub fn select_best_peer(&mut self, min_vram_mb: u64, now: Instant) -> Option<LanPeerInfo> {
        self.active_peers(now)
            .into_iter()
            .find(|peer| peer.vram_free_mb >= min_vram_mb)
    }

    /// Number of currently stored entries (prior to explicit eviction).
    #[must_use]
    pub fn len(&self) -> usize {
        self.peers.len()
    }

    /// True if no peers are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }
}

/// Encodes an RFC 6763 mDNS-SD PTR query packet asking for `_lirai-infer._tcp.local` workers.
pub fn encode_mdns_query(service_type: &str) -> Result<Vec<u8>, MdnsError> {
    let mut out = Vec::with_capacity(64);
    // Header: ID=0, Flags=0 (standard query), QDCOUNT=1, AN/NS/AR=0
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());

    write_dns_name(&mut out, service_type)?;
    out.extend_from_slice(&DNS_TYPE_PTR.to_be_bytes());
    out.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    Ok(out)
}

/// Encodes a complete RFC 6762/6763 mDNS-SD announcement packet (PTR + SRV + TXT + A) for `peer`.
pub fn encode_mdns_announcement(peer: &LanPeerInfo) -> Result<Vec<u8>, MdnsError> {
    let service = if peer.service_type.is_empty() {
        MDNS_SERVICE_TYPE
    } else {
        peer.service_type.as_str()
    };
    let instance_name = format!("{}.{}", peer.worker_id, service);
    let host_fqdn = if peer.hostname.ends_with(".local") {
        peer.hostname.clone()
    } else {
        format!("{}.local", peer.hostname)
    };

    let has_ipv4 = matches!(peer.endpoint.ip(), IpAddr::V4(_));
    let ancount: u16 = if has_ipv4 { 4 } else { 3 };

    let mut out = Vec::with_capacity(256);
    // DNS Header
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&DNS_FLAG_RESPONSE_AUTH.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // QDCOUNT
    out.extend_from_slice(&ancount.to_be_bytes()); // ANCOUNT
    out.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    out.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT

    // 1. PTR record: _lirai-infer._tcp.local -> <worker_id>._lirai-infer._tcp.local
    let mut ptr_rdata = Vec::new();
    write_dns_name(&mut ptr_rdata, &instance_name)?;
    write_rr(&mut out, service, DNS_TYPE_PTR, peer.ttl_seconds, &ptr_rdata)?;

    // 2. SRV record: <instance> -> priority=0, weight=0, port, target=<hostname>.local
    let mut srv_rdata = Vec::new();
    srv_rdata.extend_from_slice(&0u16.to_be_bytes());
    srv_rdata.extend_from_slice(&0u16.to_be_bytes());
    srv_rdata.extend_from_slice(&peer.endpoint.port().to_be_bytes());
    write_dns_name(&mut srv_rdata, &host_fqdn)?;
    write_rr(
        &mut out,
        &instance_name,
        DNS_TYPE_SRV,
        peer.ttl_seconds,
        &srv_rdata,
    )?;

    // 3. TXT record carrying GPU model, VRAM telemetry, active model, and endpoint metadata
    let txt_pairs = [
        format!("id={}", peer.worker_id),
        format!("gpu={}", peer.gpu_model),
        format!("vram_total={}", peer.vram_total_mb),
        format!("vram_free={}", peer.vram_free_mb),
        format!("model={}", peer.active_model),
        format!("ip={}", peer.endpoint.ip()),
        format!("port={}", peer.endpoint.port()),
    ];
    let mut txt_rdata = Vec::new();
    for pair in &txt_pairs {
        let bytes = pair.as_bytes();
        if bytes.len() > 255 {
            return Err(MdnsError::LabelTooLong(pair.clone()));
        }
        txt_rdata.push(bytes.len() as u8);
        txt_rdata.extend_from_slice(bytes);
    }
    write_rr(
        &mut out,
        &instance_name,
        DNS_TYPE_TXT,
        peer.ttl_seconds,
        &txt_rdata,
    )?;

    // 4. A record for IPv4 address
    if let IpAddr::V4(v4) = peer.endpoint.ip() {
        write_rr(&mut out, &host_fqdn, DNS_TYPE_A, peer.ttl_seconds, &v4.octets())?;
    }

    Ok(out)
}

/// Decodes a raw mDNS-SD announcement packet into [`LanPeerInfo`] if it advertises
/// `_lirai-infer._tcp.local`. Returns `Ok(None)` for unrelated mDNS traffic or queries.
pub fn decode_mdns_announcement(packet: &[u8]) -> Result<Option<LanPeerInfo>, MdnsError> {
    if packet.len() < 12 {
        return Err(MdnsError::MalformedPacket("header shorter than 12 bytes".into()));
    }

    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    if (flags & 0x8000) == 0 {
        // Query packet, not an announcement response
        return Ok(None);
    }

    let qdcount = u16::from_be_bytes([packet[4], packet[5]]);
    let ancount = u16::from_be_bytes([packet[6], packet[7]]);
    let nscount = u16::from_be_bytes([packet[8], packet[9]]);
    let arcount = u16::from_be_bytes([packet[10], packet[11]]);

    let mut offset = 12usize;
    for _ in 0..qdcount {
        let _ = read_dns_name(packet, &mut offset)?;
        if offset + 4 > packet.len() {
            return Err(MdnsError::MalformedPacket("truncated question".into()));
        }
        offset += 4;
    }

    let total_records = usize::from(ancount) + usize::from(nscount) + usize::from(arcount);

    let mut matched_service = false;
    let mut ttl_seconds: Option<u32> = None;
    let mut srv_port: Option<u16> = None;
    let mut srv_target: Option<String> = None;
    let mut ipv4_records: HashMap<String, Ipv4Addr> = HashMap::new();
    let mut txt_map: HashMap<String, String> = HashMap::new();

    for _ in 0..total_records {
        let name = read_dns_name(packet, &mut offset)?;
        if offset + 10 > packet.len() {
            return Err(MdnsError::MalformedPacket("truncated RR header".into()));
        }
        let rtype = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
        let _rclass = u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]);
        let ttl = u32::from_be_bytes([
            packet[offset + 4],
            packet[offset + 5],
            packet[offset + 6],
            packet[offset + 7],
        ]);
        let rdlen = usize::from(u16::from_be_bytes([packet[offset + 8], packet[offset + 9]]));
        offset += 10;

        if offset + rdlen > packet.len() {
            return Err(MdnsError::MalformedPacket("truncated RR rdata".into()));
        }
        let rdata_start = offset;
        let rdata_end = offset + rdlen;

        match rtype {
            DNS_TYPE_PTR if name.eq_ignore_ascii_case(MDNS_SERVICE_TYPE) => {
                let mut ptr_off = rdata_start;
                let _instance = read_dns_name(packet, &mut ptr_off)?;
                matched_service = true;
                ttl_seconds = Some(ttl);
            }
            DNS_TYPE_SRV if name.to_ascii_lowercase().ends_with(MDNS_SERVICE_TYPE) => {
                if rdlen < 6 {
                    return Err(MdnsError::MalformedPacket("SRV rdata shorter than 6 bytes".into()));
                }
                let port = u16::from_be_bytes([packet[rdata_start + 4], packet[rdata_start + 5]]);
                let mut target_off = rdata_start + 6;
                let target = read_dns_name(packet, &mut target_off)?;
                srv_port = Some(port);
                srv_target = Some(target);
                if ttl_seconds.is_none() {
                    ttl_seconds = Some(ttl);
                }
            }
            DNS_TYPE_TXT if name.to_ascii_lowercase().ends_with(MDNS_SERVICE_TYPE) => {
                let mut pos = rdata_start;
                while pos < rdata_end {
                    let len = usize::from(packet[pos]);
                    pos += 1;
                    if pos + len > rdata_end {
                        return Err(MdnsError::MalformedPacket("truncated TXT string".into()));
                    }
                    let raw = std::str::from_utf8(&packet[pos..pos + len])
                        .map_err(|e| MdnsError::MalformedPacket(e.to_string()))?;
                    if let Some((k, v)) = raw.split_once('=') {
                        txt_map.insert(k.to_string(), v.to_string());
                    }
                    pos += len;
                }
                if ttl_seconds.is_none() {
                    ttl_seconds = Some(ttl);
                }
            }
            DNS_TYPE_A if rdlen == 4 => {
                let ip = Ipv4Addr::new(
                    packet[rdata_start],
                    packet[rdata_start + 1],
                    packet[rdata_start + 2],
                    packet[rdata_start + 3],
                );
                ipv4_records.insert(name.to_ascii_lowercase(), ip);
            }
            _ => {}
        }

        offset = rdata_end;
    }

    if !matched_service {
        return Ok(None);
    }

    let worker_id = txt_map
        .remove("id")
        .ok_or_else(|| MdnsError::MalformedPacket("missing TXT id field".into()))?;
    let gpu_model = txt_map
        .remove("gpu")
        .unwrap_or_else(|| "Unknown GPU".to_string());
    let vram_total_mb = txt_map
        .remove("vram_total")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let vram_free_mb = txt_map
        .remove("vram_free")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let active_model = txt_map
        .remove("model")
        .unwrap_or_else(|| "unknown".to_string());

    let port = srv_port
        .or_else(|| txt_map.get("port").and_then(|s| s.parse::<u16>().ok()))
        .ok_or_else(|| MdnsError::MalformedPacket("missing SRV/TXT port".into()))?;

    let hostname = srv_target.unwrap_or_else(|| format!("{worker_id}.local"));
    let ip: IpAddr = ipv4_records
        .get(&hostname.to_ascii_lowercase())
        .copied()
        .map(IpAddr::V4)
        .or_else(|| txt_map.get("ip").and_then(|s| s.parse::<IpAddr>().ok()))
        .ok_or_else(|| MdnsError::MalformedPacket("missing A record or TXT ip".into()))?;

    Ok(Some(LanPeerInfo {
        worker_id,
        hostname,
        service_type: MDNS_SERVICE_TYPE.to_string(),
        endpoint: SocketAddr::new(ip, port),
        gpu_model,
        vram_total_mb,
        vram_free_mb,
        active_model,
        ttl_seconds: ttl_seconds.unwrap_or(120),
    }))
}

fn write_rr(
    out: &mut Vec<u8>,
    name: &str,
    rtype: u16,
    ttl: u32,
    rdata: &[u8],
) -> Result<(), MdnsError> {
    write_dns_name(out, name)?;
    out.extend_from_slice(&rtype.to_be_bytes());
    out.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    let rdlen = u16::try_from(rdata.len())
        .map_err(|_| MdnsError::MalformedPacket("rdata exceeds u16::MAX".into()))?;
    out.extend_from_slice(&rdlen.to_be_bytes());
    out.extend_from_slice(rdata);
    Ok(())
}

fn write_dns_name(out: &mut Vec<u8>, name: &str) -> Result<(), MdnsError> {
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() {
            continue;
        }
        let bytes = label.as_bytes();
        if bytes.len() > 63 {
            return Err(MdnsError::LabelTooLong(label.to_string()));
        }
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    out.push(0);
    Ok(())
}

fn read_dns_name(packet: &[u8], offset: &mut usize) -> Result<String, MdnsError> {
    let mut labels = Vec::new();
    let mut pos = *offset;
    let mut jumped = false;
    let mut jumps = 0u8;

    loop {
        if pos >= packet.len() {
            return Err(MdnsError::MalformedPacket("DNS name out of bounds".into()));
        }
        let len = packet[pos];
        if len == 0 {
            if !jumped {
                *offset = pos + 1;
            }
            break;
        }
        if (len & 0xC0) == 0xC0 {
            if pos + 1 >= packet.len() {
                return Err(MdnsError::MalformedPacket("truncated DNS compression pointer".into()));
            }
            let ptr = usize::from(((u16::from(len & 0x3F)) << 8) | u16::from(packet[pos + 1]));
            if !jumped {
                *offset = pos + 2;
                jumped = true;
            }
            pos = ptr;
            jumps += 1;
            if jumps > 16 {
                return Err(MdnsError::MalformedPacket("DNS compression loop".into()));
            }
            continue;
        }
        let label_len = usize::from(len);
        pos += 1;
        if pos + label_len > packet.len() {
            return Err(MdnsError::MalformedPacket("truncated DNS label".into()));
        }
        let label = std::str::from_utf8(&packet[pos..pos + label_len])
            .map_err(|e| MdnsError::MalformedPacket(e.to_string()))?;
        labels.push(label.to_string());
        pos += label_len;
    }

    Ok(labels.join("."))
}

/// Async UDP multicast mDNS-SD announcer & peer listener (`224.0.0.251:5353`).
pub struct MdnsBeacon {
    socket: UdpSocket,
    multicast_target: SocketAddr,
    local_peer: LanPeerInfo,
    peer_table: Arc<Mutex<PeerTable>>,
}

impl MdnsBeacon {
    /// Binds to UDP multicast `224.0.0.251:5353` for LAN service advertisement and discovery.
    pub async fn bind_multicast(
        local_peer: LanPeerInfo,
        peer_table: Arc<Mutex<PeerTable>>,
    ) -> Result<Self, MdnsError> {
        let socket = UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, MDNS_PORT))).await?;
        socket.join_multicast_v4(MDNS_MULTICAST_ADDR, Ipv4Addr::UNSPECIFIED)?;
        socket.set_multicast_loop_v4(true)?;
        Ok(Self {
            socket,
            multicast_target: SocketAddr::from((MDNS_MULTICAST_ADDR, MDNS_PORT)),
            local_peer,
            peer_table,
        })
    }

    /// Broadcasts one mDNS-SD service announcement packet onto the LAN multicast group.
    pub async fn announce_once(&self) -> Result<(), MdnsError> {
        let packet = encode_mdns_announcement(&self.local_peer)?;
        self.socket.send_to(&packet, self.multicast_target).await?;
        Ok(())
    }

    /// Broadcasts an RFC 6762 TTL=0 goodbye packet when shutting down gracefully.
    pub async fn send_goodbye(&self) -> Result<(), MdnsError> {
        let mut goodbye = self.local_peer.clone();
        goodbye.ttl_seconds = 0;
        let packet = encode_mdns_announcement(&goodbye)?;
        self.socket.send_to(&packet, self.multicast_target).await?;
        Ok(())
    }

    /// Runs the periodic beacon + multicast receive loop until `shutdown` signals `true`.
    pub async fn run(
        self,
        announce_interval: Duration,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), MdnsError> {
        let mut ticker = tokio::time::interval(announce_interval);
        let mut recv_buf = vec![0u8; 4096];

        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        let _ = self.send_goodbye().await;
                        return Ok(());
                    }
                }
                _ = ticker.tick() => {
                    if let Err(err) = self.announce_once().await {
                        tracing::warn!(error = %err, "mDNS announcement failed");
                    }
                }
                recv = self.socket.recv_from(&mut recv_buf) => {
                    if let Ok((n, _src)) = recv {
                        let mut table = self.peer_table.lock().expect("peer table mutex poisoned");
                        let _ = table.ingest_packet(&recv_buf[..n], Instant::now());
                    }
                }
            }
        }
    }
}
