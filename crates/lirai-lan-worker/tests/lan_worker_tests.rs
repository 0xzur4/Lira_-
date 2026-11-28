use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lirai_lan_worker::{
    decode_mdns_announcement, encode_mdns_announcement, encode_mdns_query, handle_connection,
    parse_llama_sse_line, AuthError, BackendError, InferenceBackend, InferenceRequest,
    LanOffloadClient, LanOffloadServer, LanPeerInfo, LanRequest, LanResponse, MdnsError,
    OffloadError, PairingAuth, PeerTable, TokenDelta, MDNS_SERVICE_TYPE,
};
use tokio::sync::{mpsc, watch};

fn sample_peer(id: &str, ip: [u8; 4], port: u16, gpu: &str, vram_free: u64, ttl: u32) -> LanPeerInfo {
    LanPeerInfo {
        worker_id: id.to_string(),
        hostname: format!("{id}.local"),
        service_type: MDNS_SERVICE_TYPE.to_string(),
        endpoint: SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port),
        gpu_model: gpu.to_string(),
        vram_total_mb: 24_576,
        vram_free_mb: vram_free,
        active_model: "Qwen3-30B-A3B-Q4_K_M".to_string(),
        ttl_seconds: ttl,
    }
}

struct MockStreamingBackend {
    chunks: Vec<TokenDelta>,
    fail_with: Option<String>,
    invocations: Arc<AtomicUsize>,
}

impl MockStreamingBackend {
    fn new(chunks: Vec<TokenDelta>) -> Self {
        Self {
            chunks,
            fail_with: None,
            invocations: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn failing(msg: &str) -> Self {
        Self {
            chunks: Vec::new(),
            fail_with: Some(msg.to_string()),
            invocations: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl InferenceBackend for MockStreamingBackend {
    fn stream_completion<'a>(
        &'a self,
        req: InferenceRequest,
        tx: mpsc::Sender<TokenDelta>,
    ) -> Pin<Box<dyn Future<Output = Result<String, BackendError>> + Send + 'a>> {
        Box::pin(async move {
            self.invocations.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = &self.fail_with {
                return Err(BackendError::Execution(err.clone()));
            }
            for chunk in &self.chunks {
                if tx.send(chunk.clone()).await.is_err() {
                    break;
                }
            }
            Ok(req
                .model
                .unwrap_or_else(|| "Qwen3-30B-A3B-Q4_K_M".to_string()))
        })
    }
}

#[test]
fn mdns_sd_wire_roundtrip_peer_table_ranking_ttl_and_goodbye() {
    let rtx4090 = sample_peer(
        "rtx-workstation",
        [192, 168, 1, 42],
        11436,
        "NVIDIA GeForce RTX 4090",
        21_500,
        30,
    );
    let rtx3060 = sample_peer(
        "rtx-desk",
        [192, 168, 1, 77],
        11436,
        "NVIDIA GeForce RTX 3060",
        9_200,
        10,
    );

    // 1. Binary RFC 6762/6763 PTR+SRV+TXT+A encode -> decode fidelity
    let pkt_4090 = encode_mdns_announcement(&rtx4090).unwrap();
    let decoded_4090 = decode_mdns_announcement(&pkt_4090).unwrap().unwrap();
    assert_eq!(decoded_4090, rtx4090);

    let pkt_3060 = encode_mdns_announcement(&rtx3060).unwrap();

    // Queries return Ok(None) rather than being mistaken for peer announcements
    let query = encode_mdns_query(MDNS_SERVICE_TYPE).unwrap();
    assert_eq!(decode_mdns_announcement(&query).unwrap(), None);

    // Malformed packets fail cleanly
    assert!(matches!(
        decode_mdns_announcement(&[0u8; 4]),
        Err(MdnsError::MalformedPacket(_))
    ));

    // 2. PeerTable ingestion, VRAM-descending selection, TTL expiry, and TTL=0 goodbye
    let t0 = Instant::now();
    let mut table = PeerTable::new();
    table.ingest_packet(&pkt_3060, t0).unwrap();
    table.ingest_packet(&pkt_4090, t0).unwrap();

    let peers = table.active_peers(t0);
    assert_eq!(peers.len(), 2);
    assert_eq!(peers[0].worker_id, "rtx-workstation");
    assert_eq!(peers[1].worker_id, "rtx-desk");

    let best_high_vram = table.select_best_peer(16_000, t0).unwrap();
    assert_eq!(best_high_vram.worker_id, "rtx-workstation");

    // Advance 15s: rtx-desk (TTL=10s) must expire; rtx-workstation (TTL=30s) stays live
    let t15 = t0 + Duration::from_secs(15);
    assert_eq!(table.evict_expired(t15), 1);
    let remaining = table.active_peers(t15);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].worker_id, "rtx-workstation");

    // RFC 6762 goodbye (TTL=0) removes peer immediately
    let mut goodbye = rtx4090.clone();
    goodbye.ttl_seconds = 0;
    let goodbye_pkt = encode_mdns_announcement(&goodbye).unwrap();
    table.ingest_packet(&goodbye_pkt, t15).unwrap();
    assert!(table.active_peers(t15).is_empty());
}

#[test]
fn pairing_auth_hmac_skew_and_replay_protection() {
    let auth = PairingAuth::new(b"lirai-shared-lan-pairing-key");
    let now = 1_700_000_000_000u64;

    let req = auth.build_auth_request_at("laptop-8gb", "nonce-001", now);
    let LanRequest::Authenticate {
        client_id,
        nonce,
        timestamp_ms,
        hmac_hex,
    } = req
    else {
        panic!("expected Authenticate variant");
    };

    // Valid first verification
    assert!(auth
        .verify_auth(&client_id, &nonce, timestamp_ms, &hmac_hex, now + 500)
        .is_ok());

    // Replay of identical valid nonce must be rejected
    assert_eq!(
        auth.verify_auth(&client_id, &nonce, timestamp_ms, &hmac_hex, now + 600),
        Err(AuthError::NonceReplayed)
    );

    // Expired timestamp (> 30s skew) must be rejected
    assert!(matches!(
        auth.verify_auth(&client_id, "nonce-002", now, &hmac_hex, now + 31_000),
        Err(AuthError::TimestampOutOfWindow { .. })
    ));

    // Wrong secret / tampered signature must be rejected
    let evil = PairingAuth::new(b"wrong-key");
    let LanRequest::Authenticate {
        client_id: c2,
        nonce: n2,
        timestamp_ms: ts2,
        hmac_hex: bad_mac,
    } = evil.build_auth_request_at("rogue-client", "nonce-evil", now)
    else {
        unreachable!();
    };
    assert_eq!(
        auth.verify_auth(&c2, &n2, ts2, &bad_mac, now),
        Err(AuthError::InvalidSignature)
    );
}

#[tokio::test]
async fn unauthorized_lan_clients_are_rejected_before_inference() {
    let peer_info = Arc::new(sample_peer(
        "rtx-guard",
        [192, 168, 1, 50],
        11436,
        "RTX 4080",
        14_000,
        60,
    ));
    let server_auth = Arc::new(PairingAuth::new(b"correct-pairing-token"));
    let rogue_auth = PairingAuth::new(b"attacker-wrong-token");
    let backend = Arc::new(MockStreamingBackend::new(vec![TokenDelta {
        token: "secret".into(),
        is_thinking: false,
    }]));
    let invocations = Arc::clone(&backend.invocations);

    // Case 1: Wrong HMAC token -> AuthDenied
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let srv = tokio::spawn(handle_connection(
        server_io,
        Arc::clone(&peer_info),
        Arc::clone(&server_auth),
        Arc::clone(&backend),
    ));
    let mut client = LanOffloadClient::from_stream(client_io);
    let resp = client
        .authenticate(&rogue_auth, "rogue-laptop")
        .await
        .unwrap();
    assert!(matches!(resp, LanResponse::AuthDenied { .. }));
    drop(client);
    srv.await.unwrap().unwrap();

    // Case 2: Unauthenticated Infer request -> fail-closed AuthDenied & backend NEVER called
    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let srv = tokio::spawn(handle_connection(
        server_io,
        Arc::clone(&peer_info),
        Arc::clone(&server_auth),
        Arc::clone(&backend),
    ));
    let mut client = LanOffloadClient::from_stream(client_io);
    let err = client
        .infer_streaming(
            InferenceRequest {
                request_id: "req-unauth".into(),
                session_id: "sess-unauth".into(),
                model: None,
                prompt: "bypass auth".into(),
                grammar: None,
                thinking_mode: false,
                max_tokens: 32,
                temperature: 0.2,
                stream: true,
            },
            |_, _, _| {},
        )
        .await
        .unwrap_err();
    assert!(matches!(err, OffloadError::AuthDenied(_)));
    assert_eq!(invocations.load(Ordering::SeqCst), 0);
    drop(client);
    srv.await.unwrap().unwrap();

    // Case 3: Replay of previously accepted Authenticate frame on a second connection -> AuthDenied
    let replayed_frame = server_auth.build_auth_request("laptop-1");
    let (c1, s1) = tokio::io::duplex(16 * 1024);
    let h1 = tokio::spawn(handle_connection(
        s1,
        Arc::clone(&peer_info),
        Arc::clone(&server_auth),
        Arc::clone(&backend),
    ));
    let mut client1 = LanOffloadClient::from_stream(c1);
    let first_resp = client1.send_and_recv(&replayed_frame).await.unwrap();
    assert!(matches!(first_resp, LanResponse::AuthOk { .. }));
    drop(client1);
    h1.await.unwrap().unwrap();

    let (c2, s2) = tokio::io::duplex(16 * 1024);
    let h2 = tokio::spawn(handle_connection(
        s2,
        Arc::clone(&peer_info),
        Arc::clone(&server_auth),
        Arc::clone(&backend),
    ));
    let mut client2 = LanOffloadClient::from_stream(c2);
    let replay_resp = client2.send_and_recv(&replayed_frame).await.unwrap();
    assert!(matches!(replay_resp, LanResponse::AuthDenied { .. }));
    drop(client2);
    h2.await.unwrap().unwrap();
}

#[tokio::test]
async fn end_to_end_authenticated_streaming_inference_offload() {
    let peer_info = Arc::new(sample_peer(
        "rtx-4090-node",
        [192, 168, 1, 99],
        11436,
        "NVIDIA GeForce RTX 4090",
        20_480,
        120,
    ));
    let auth = Arc::new(PairingAuth::new(b"lirai-paired-lan-secret-256"));
    let backend = Arc::new(MockStreamingBackend::new(vec![
        TokenDelta {
            token: "<think>cek jendela aktif</think>".into(),
            is_thinking: true,
        },
        TokenDelta {
            token: "{\"speech\":\"Siap, ".into(),
            is_thinking: false,
        },
        TokenDelta {
            token: "tema senja diterapkan.\",".into(),
            is_thinking: false,
        },
        TokenDelta {
            token: "\"tool_calls\":[]}".into(),
            is_thinking: false,
        },
    ]));

    let (client_io, server_io) = tokio::io::duplex(32 * 1024);
    let server = tokio::spawn(handle_connection(
        server_io,
        Arc::clone(&peer_info),
        Arc::clone(&auth),
        Arc::clone(&backend),
    ));

    let mut client = LanOffloadClient::from_stream(client_io);

    // 1. Ping works before auth
    let pong = client.send_and_recv(&LanRequest::Ping).await.unwrap();
    assert!(matches!(pong, LanResponse::Pong { .. }));

    // 2. Authenticate with shared HMAC pairing key
    let auth_resp = client.authenticate(&auth, "laptop-lite-8gb").await.unwrap();
    match auth_resp {
        LanResponse::AuthOk {
            worker_id,
            gpu_model,
            active_model,
            vram_free_mb,
        } => {
            assert_eq!(worker_id, "rtx-4090-node");
            assert_eq!(gpu_model, "NVIDIA GeForce RTX 4090");
            assert_eq!(active_model, "Qwen3-30B-A3B-Q4_K_M");
            assert_eq!(vram_free_mb, 20_480);
        }
        other => panic!("expected AuthOk, got {other:?}"),
    }

    // 3. Query worker status
    let status = client.send_and_recv(&LanRequest::Status).await.unwrap();
    assert_eq!(status, LanResponse::WorkerStatus((*peer_info).clone()));

    // 4. Stream inference tokens end-to-end
    let mut received: Vec<(u32, String, bool)> = Vec::new();
    let done = client
        .infer_streaming(
            InferenceRequest {
                request_id: "req-42".into(),
                session_id: "sess-42".into(),
                model: Some("Qwen3-30B-A3B-Q4_K_M".into()),
                prompt: "Ubah tema menjadi senja /think".into(),
                grammar: None,
                thinking_mode: true,
                max_tokens: 256,
                temperature: 0.2,
                stream: true,
            },
            |idx, tok, thinking| {
                received.push((idx, tok.to_string(), thinking));
            },
        )
        .await
        .unwrap();

    assert_eq!(received.len(), 4);
    assert_eq!(received[0], (0, "<think>cek jendela aktif</think>".into(), true));
    assert_eq!(received[1].2, false);
    let combined_speech: String = received
        .iter()
        .filter(|(_, _, thinking)| !thinking)
        .map(|(_, tok, _)| tok.as_str())
        .collect();
    assert_eq!(
        combined_speech,
        "{\"speech\":\"Siap, tema senja diterapkan.\",\"tool_calls\":[]}"
    );

    match done {
        LanResponse::InferenceDone {
            request_id,
            total_tokens,
            model_used,
            ..
        } => {
            assert_eq!(request_id, "req-42");
            assert_eq!(total_tokens, 4);
            assert_eq!(model_used, "Qwen3-30B-A3B-Q4_K_M");
        }
        other => panic!("expected InferenceDone, got {other:?}"),
    }

    drop(client);
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn backend_failure_returns_structured_error_without_dropping_session() {
    let peer_info = Arc::new(sample_peer(
        "rtx-err",
        [192, 168, 1, 88],
        11436,
        "RTX 4070",
        10_000,
        60,
    ));
    let auth = Arc::new(PairingAuth::new(b"secret-err-test"));
    let backend = Arc::new(MockStreamingBackend::failing("llama-server OOM"));

    let (client_io, server_io) = tokio::io::duplex(16 * 1024);
    let server = tokio::spawn(handle_connection(server_io, peer_info, Arc::clone(&auth), backend));

    let mut client = LanOffloadClient::from_stream(client_io);
    let ok = client.authenticate(&auth, "laptop-1").await.unwrap();
    assert!(matches!(ok, LanResponse::AuthOk { .. }));

    let err = client
        .infer_streaming(
            InferenceRequest {
                request_id: "req-oom".into(),
                session_id: "sess-oom".into(),
                model: None,
                prompt: "heavy task".into(),
                grammar: None,
                thinking_mode: false,
                max_tokens: 128,
                temperature: 0.1,
                stream: true,
            },
            |_, _, _| {},
        )
        .await
        .unwrap_err();
    assert!(matches!(err, OffloadError::Protocol(msg) if msg.contains("llama-server OOM")));

    // Session remains healthy after structured backend error
    let pong = client.send_and_recv(&LanRequest::Ping).await.unwrap();
    assert!(matches!(pong, LanResponse::Pong { .. }));

    drop(client);
    server.await.unwrap().unwrap();
}

#[test]
fn llama_server_sse_line_parser_handles_native_and_openai_chunks() {
    let native = parse_llama_sse_line(r#"data: {"content":"Halo","stop":false}"#).unwrap();
    assert_eq!(native.content, "Halo");
    assert!(!native.stop);

    let oai = parse_llama_sse_line(
        r#"data: {"choices":[{"delta":{"content":" dunia"}}],"stop":false}"#,
    )
    .unwrap();
    assert_eq!(oai.content, " dunia");
    assert!(!oai.stop);

    let done = parse_llama_sse_line("data: [DONE]").unwrap();
    assert!(done.stop);
    assert!(done.content.is_empty());

    assert!(parse_llama_sse_line(": keepalive").is_none());
}

#[tokio::test]
async fn tcp_server_roundtrip_when_socket_bind_permitted() {
    let peer_info = sample_peer(
        "rtx-tcp-test",
        [127, 0, 0, 1],
        0,
        "RTX 4090",
        22_000,
        60,
    );
    let auth = Arc::new(PairingAuth::new(b"tcp-test-secret"));
    let backend = Arc::new(MockStreamingBackend::new(vec![TokenDelta {
        token: "ok".into(),
        is_thinking: false,
    }]));

    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = match LanOffloadServer::bind_tcp(bind_addr, peer_info, Arc::clone(&auth), backend).await {
        Ok(s) => s,
        Err(OffloadError::Io(err)) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            // Expected inside restricted Windows AppContainer sandboxes that disallow AF_INET bind.
            return;
        }
        Err(err) => panic!("unexpected TCP bind failure: {err}"),
    };

    let addr = server.local_addr().unwrap();
    let (tx, rx) = watch::channel(false);
    let srv_task = tokio::spawn(server.serve(rx));

    let mut client = match LanOffloadClient::connect_tcp(addr).await {
        Ok(c) => c,
        Err(OffloadError::Io(err)) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            // Expected inside restricted Windows AppContainer sandboxes that disallow AF_INET connect.
            let _ = tx.send(true);
            srv_task.await.unwrap().unwrap();
            return;
        }
        Err(err) => panic!("unexpected TCP connect failure: {err}"),
    };
    let auth_ok = client.authenticate(&auth, "laptop-tcp").await.unwrap();
    assert!(matches!(auth_ok, LanResponse::AuthOk { .. }));

    let mut tokens = String::new();
    let done = client
        .infer_streaming(
            InferenceRequest {
                request_id: "tcp-1".into(),
                session_id: "sess-tcp".into(),
                model: None,
                prompt: "ping".into(),
                grammar: None,
                thinking_mode: false,
                max_tokens: 8,
                temperature: 0.0,
                stream: true,
            },
            |_, tok, _| tokens.push_str(tok),
        )
        .await
        .unwrap();
    assert_eq!(tokens, "ok");
    assert!(matches!(done, LanResponse::InferenceDone { total_tokens: 1, .. }));

    drop(client);
    let _ = tx.send(true);
    srv_task.await.unwrap().unwrap();
}

#[tokio::test]
async fn concurrent_authenticated_clients_stream_independently() {
    let peer_info = Arc::new(sample_peer(
        "rtx-multi",
        [192, 168, 1, 100],
        11436,
        "NVIDIA GeForce RTX 4090",
        20_000,
        120,
    ));
    let auth = Arc::new(PairingAuth::new(b"multi-client-shared-secret"));
    let backend = Arc::new(MockStreamingBackend::new(vec![
        TokenDelta {
            token: "chunk-a ".into(),
            is_thinking: false,
        },
        TokenDelta {
            token: "chunk-b".into(),
            is_thinking: false,
        },
    ]));

    let mut handles = Vec::new();
    for i in 0..4usize {
        let peer_info = Arc::clone(&peer_info);
        let auth = Arc::clone(&auth);
        let backend = Arc::clone(&backend);
        handles.push(tokio::spawn(async move {
            let (client_io, server_io) = tokio::io::duplex(16 * 1024);
            let srv = tokio::spawn(handle_connection(
                server_io,
                peer_info,
                Arc::clone(&auth),
                backend,
            ));
            let mut client = LanOffloadClient::from_stream(client_io);
            let ok = client
                .authenticate(&auth, format!("laptop-{i}"))
                .await
                .unwrap();
            assert!(matches!(ok, LanResponse::AuthOk { .. }));

            let mut output = String::new();
            let done = client
                .infer_streaming(
                    InferenceRequest {
                        request_id: format!("req-{i}"),
                        session_id: format!("sess-{i}"),
                        model: None,
                        prompt: format!("prompt {i}"),
                        grammar: None,
                        thinking_mode: false,
                        max_tokens: 32,
                        temperature: 0.1,
                        stream: true,
                    },
                    |_, tok, _| output.push_str(tok),
                )
                .await
                .unwrap();
            assert_eq!(output, "chunk-a chunk-b");
            assert!(matches!(
                done,
                LanResponse::InferenceDone {
                    total_tokens: 2,
                    ..
                }
            ));
            drop(client);
            srv.await.unwrap().unwrap();
        }));
    }

    for h in handles {
        h.await.unwrap();
    }
    assert_eq!(backend.invocations.load(Ordering::SeqCst), 4);
}
