use std::time::Instant;

use lirai_proto::{
    FrameCodec, IpcError, IpcListener, IpcStream, PrivilegedRequest, PrivilegedResponse, RingLevel,
    SocketPaths, TaintContext, ToolCall, ToolRequest, ToolResponse, ToolStatus,
};
use serde_json::json;
use tempfile::tempdir;
use tokio::io::AsyncWriteExt;

#[tokio::test]
async fn framing_wire_format_and_edge_cases() {
    let codec = FrameCodec::with_max_frame_size(128);

    // 1. Exact 4-byte big-endian u32 length prefix + JSON payload
    let ping = PrivilegedRequest::Ping;
    let wire = codec.encode(&ping).unwrap();
    let expected_json = serde_json::to_vec(&ping).unwrap();
    assert_eq!(wire.len(), 4 + expected_json.len());
    assert_eq!(u32::from_be_bytes([wire[0], wire[1], wire[2], wire[3]]) as usize, expected_json.len());
    assert_eq!(&wire[4..], expected_json.as_slice());

    // 2. Oversized frame rejection on encode
    let oversized = ToolRequest {
        session_id: "x".repeat(200),
        step_index: 0,
        control_tier: 1,
        taint: TaintContext::clean(),
        physical_nonce: None,
        call: ToolCall::ThemeUndo,
    };
    let err = codec.encode(&oversized).unwrap_err();
    assert!(matches!(err, IpcError::FrameTooLarge { max: 128, .. }));

    // 3. Oversized frame rejection on decode (malicious length prefix)
    let (mut writer, mut reader) = tokio::io::duplex(256);
    writer.write_all(&256u32.to_be_bytes()).await.unwrap();
    drop(writer);
    let err = codec.read_frame::<_, PrivilegedRequest>(&mut reader).await.unwrap_err();
    assert!(matches!(err, IpcError::FrameTooLarge { size: 256, max: 128 }));

    // 4. Zero-length frame rejection
    let (mut writer, mut reader) = tokio::io::duplex(64);
    writer.write_all(&0u32.to_be_bytes()).await.unwrap();
    drop(writer);
    let err = codec.read_frame::<_, PrivilegedRequest>(&mut reader).await.unwrap_err();
    assert!(matches!(err, IpcError::EmptyFrame));

    // 5. Clean EOF at frame boundary
    let (writer, mut reader) = tokio::io::duplex(64);
    drop(writer);
    let err = codec.read_frame::<_, PrivilegedRequest>(&mut reader).await.unwrap_err();
    assert!(matches!(err, IpcError::ConnectionClosed));

    let (writer, mut reader) = tokio::io::duplex(64);
    drop(writer);
    let opt = codec.read_frame_opt::<_, PrivilegedRequest>(&mut reader).await.unwrap();
    assert!(opt.is_none());

    // 6. Truncated header EOF
    let (mut writer, mut reader) = tokio::io::duplex(64);
    writer.write_all(&[0x00, 0x01]).await.unwrap();
    drop(writer);
    let err = codec.read_frame::<_, PrivilegedRequest>(&mut reader).await.unwrap_err();
    assert!(matches!(err, IpcError::TruncatedFrame));

    // 7. Truncated payload EOF
    let (mut writer, mut reader) = tokio::io::duplex(64);
    writer.write_all(&50u32.to_be_bytes()).await.unwrap();
    writer.write_all(b"{\"op\":\"ping").await.unwrap();
    drop(writer);
    let err = codec.read_frame::<_, PrivilegedRequest>(&mut reader).await.unwrap_err();
    assert!(matches!(err, IpcError::TruncatedFrame));
}

#[tokio::test]
async fn ipc_full_duplex_split_and_socket_cleanup() {
    let dir = tempdir().unwrap();
    let sockets = SocketPaths::for_temp_dir(dir.path());

    let listener = IpcListener::bind(&sockets.core).await.unwrap();
    assert!(sockets.core.exists(), "listener endpoint file should exist while bound");

    let server = tokio::spawn(async move {
        let stream = listener.accept().await.unwrap();
        let (mut rx, mut tx) = stream.into_split();
        while let Some(req) = rx.recv_opt::<ToolRequest>().await.unwrap() {
            let resp = ToolResponse::ok(
                req.session_id,
                req.step_index,
                req.call.required_ring(),
                1,
                json!({ "tool": req.call.tool_name() }),
            );
            tx.send(&resp).await.unwrap();
        }
    });

    let client = IpcStream::connect(&sockets.core).await.unwrap();
    let (mut rx, mut tx) = client.into_split();

    for i in 0..10u32 {
        let req = ToolRequest {
            session_id: "split-test".into(),
            step_index: i,
            control_tier: 2,
            taint: TaintContext::clean(),
            physical_nonce: None,
            call: ToolCall::UiReadTree { max_nodes: 64 },
        };
        tx.send(&req).await.unwrap();
        let resp: ToolResponse = rx.recv().await.unwrap();
        assert_eq!(resp.step_index, i);
        assert_eq!(resp.status, ToolStatus::Ok);
        assert_eq!(resp.ring_level, RingLevel::Ring1ReadOnly);
    }

    drop(tx);
    drop(rx);
    server.await.unwrap();
    assert!(!sockets.core.exists(), "listener drop should clean up socket file");
}

#[tokio::test]
async fn ipc_multiple_concurrent_clients() {
    const CLIENTS: usize = 4;
    const MSGS_PER_CLIENT: u32 = 25;

    let dir = tempdir().unwrap();
    let sockets = SocketPaths::for_temp_dir(dir.path());
    let listener = IpcListener::bind(&sockets.brain).await.unwrap();

    let server = tokio::spawn(async move {
        let mut handlers = Vec::with_capacity(CLIENTS);
        for _ in 0..CLIENTS {
            let mut conn = listener.accept().await.unwrap();
            handlers.push(tokio::spawn(async move {
                while let Some(req) = conn.recv_opt::<ToolRequest>().await.unwrap() {
                    let resp = ToolResponse::ok(
                        req.session_id,
                        req.step_index,
                        req.call.required_ring(),
                        0,
                        json!({ "ok": true }),
                    );
                    conn.send(&resp).await.unwrap();
                }
            }));
        }
        for h in handlers {
            h.await.unwrap();
        }
    });

    let mut client_tasks = Vec::with_capacity(CLIENTS);
    for cid in 0..CLIENTS {
        let path = sockets.brain.clone();
        client_tasks.push(tokio::spawn(async move {
            let mut stream = IpcStream::connect(&path).await.unwrap();
            for step in 0..MSGS_PER_CLIENT {
                let req = ToolRequest {
                    session_id: format!("client-{cid}"),
                    step_index: step,
                    control_tier: 1,
                    taint: TaintContext::clean(),
                    physical_nonce: None,
                    call: ToolCall::FsSemanticSearch {
                        query: format!("doc-{step}"),
                        limit: 5,
                    },
                };
                let resp: ToolResponse = stream.request(&req).await.unwrap();
                assert_eq!(resp.session_id, format!("client-{cid}"));
                assert_eq!(resp.step_index, step);
                assert_eq!(resp.status, ToolStatus::Ok);
            }
        }));
    }

    for task in client_tasks {
        task.await.unwrap();
    }
    server.await.unwrap();
}

/// Step 1 Acceptance Benchmark (LiraiOS-Plan.md Section 7 Step 1):
/// 1,000 async IPC round-trip messages must complete in < 50 ms.
#[tokio::test]
async fn benchmark_1000_async_ipc_roundtrips_under_50ms() {
    const ROUNDS: u32 = 1_000;

    let dir = tempdir().unwrap();
    let sockets = SocketPaths::for_temp_dir(dir.path());
    let listener = IpcListener::bind(&sockets.privileged).await.unwrap();

    let server = tokio::spawn(async move {
        let mut conn = listener.accept().await.unwrap();
        while let Some(req) = conn.recv_opt::<PrivilegedRequest>().await.unwrap() {
            let resp = match req {
                PrivilegedRequest::Ping => PrivilegedResponse::Pong { timestamp_ms: 42 },
                _ => PrivilegedResponse::Error {
                    message: "unexpected".into(),
                },
            };
            conn.send(&resp).await.unwrap();
        }
    });

    let mut client = IpcStream::connect(&sockets.privileged).await.unwrap();

    // Warm up connection + buffers once before timing 1,000 round-trips.
    let warm: PrivilegedResponse = client.request(&PrivilegedRequest::Ping).await.unwrap();
    assert!(matches!(warm, PrivilegedResponse::Pong { .. }));

    let start = Instant::now();
    for _ in 0..ROUNDS {
        let resp: PrivilegedResponse = client.request(&PrivilegedRequest::Ping).await.unwrap();
        assert!(matches!(resp, PrivilegedResponse::Pong { timestamp_ms: 42 }));
    }
    let elapsed = start.elapsed();

    drop(client);
    server.await.unwrap();

    eprintln!(
        "[lirai-proto benchmark] {ROUNDS} sequential async IPC round-trips completed in {:.2} ms",
        elapsed.as_secs_f64() * 1000.0
    );
    assert!(
        elapsed.as_millis() < 50,
        "Step 1 acceptance benchmark failed: {ROUNDS} round-trips took {:.2} ms (budget < 50 ms)",
        elapsed.as_secs_f64() * 1000.0
    );
}
