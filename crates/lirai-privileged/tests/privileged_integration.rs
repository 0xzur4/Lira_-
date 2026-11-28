//! Full async IPC integration tests for `lirai-privileged` covering all Step 2 acceptance criteria.

use std::fs;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use lirai_privileged::firewall::{
    render_daily_shield_nft, render_seclab_scope_nft, EgressPacket, PacketVerdict,
    SECLAB_SCOPE_DROP_PREFIX,
};
use lirai_privileged::yield_watch::{RawInputEvent, EV_KEY, EV_REL, KEY_ESC, REL_X, REL_Y};
use lirai_privileged::{PrivilegedServer, PrivilegedState};
use lirai_proto::{
    IpcStream, PrivilegedRequest, PrivilegedResponse, RingLevel, SecLabMode, SecLabScope,
    SocketPaths, TaintContext, ToolCall, ToolRequest, ToolStatus, YieldTrigger,
};
use tempfile::TempDir;
use tokio::sync::watch;

#[tokio::test]
async fn full_async_ipc_roundtrip_all_privileged_subsystems() {
    let tmp = TempDir::new().expect("tempdir");
    let sockets = SocketPaths::for_temp_dir(tmp.path());
    let state = Arc::new(PrivilegedState::new_sandboxed(tmp.path()).expect("sandboxed state"));

    let server = PrivilegedServer::bind(&sockets.privileged, Arc::clone(&state))
        .await
        .expect("bind privileged server");
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server_handle = tokio::spawn(async move { server.serve(shutdown_rx).await });

    let mut client = IpcStream::connect(&sockets.privileged)
        .await
        .expect("connect privileged IPC client");

    // 1. Ping -> Pong round-trip.
    let pong: PrivilegedResponse = client
        .request(&PrivilegedRequest::Ping)
        .await
        .expect("ping round-trip");
    assert!(matches!(pong, PrivilegedResponse::Pong { timestamp_ms } if timestamp_ms > 0));

    // 2. Taint check over IPC blocks ~/.ssh, ~/.gnupg, and external exfiltration.
    let taint_resp: PrivilegedResponse = client
        .request(&PrivilegedRequest::TaintCheck {
            taint: TaintContext::tainted(vec!["web:https://untrusted.example".into()]),
            target_paths: vec!["~/.ssh/id_ed25519".into()],
            egress_domains: vec![],
        })
        .await
        .expect("taint check ipc");
    assert!(matches!(
        taint_resp,
        PrivilegedResponse::Denied {
            status: ToolStatus::DeniedTaint,
            ..
        }
    ));

    // 3. ValidateAndAuthorize Ring 1, Ring 2, and Ring 3 (nonce required -> issued -> accepted -> replay rejected).
    let ring1_resp: PrivilegedResponse = client
        .request(&PrivilegedRequest::ValidateAndAuthorize {
            request: ToolRequest {
                session_id: "ipc-sess-1".into(),
                step_index: 0,
                control_tier: 1,
                taint: TaintContext::clean(),
                physical_nonce: None,
                call: ToolCall::UiReadTree { max_nodes: 120 },
            },
            signed_nonce: None,
        })
        .await
        .expect("ring1 auth");
    assert_eq!(
        ring1_resp,
        PrivilegedResponse::Authorized {
            ring_level: RingLevel::Ring1ReadOnly,
            requires_snapshot: false,
        }
    );

    let ring3_req = ToolRequest {
        session_id: "ipc-sess-1".into(),
        step_index: 1,
        control_tier: 1,
        taint: TaintContext::clean(),
        physical_nonce: None,
        call: ToolCall::FsPermanentDelete {
            paths: vec!["/home/alice/obsolete.bak".into()],
        },
    };
    let ring3_denied: PrivilegedResponse = client
        .request(&PrivilegedRequest::ValidateAndAuthorize {
            request: ring3_req.clone(),
            signed_nonce: None,
        })
        .await
        .expect("ring3 denied without nonce");
    assert!(matches!(
        ring3_denied,
        PrivilegedResponse::Denied {
            status: ToolStatus::DeniedRing3NonceRequired,
            ..
        }
    ));

    let issued: PrivilegedResponse = client
        .request(&PrivilegedRequest::IssuePhysicalNonce {
            request_id: "req-del-1".into(),
            session_id: "ipc-sess-1".into(),
        })
        .await
        .expect("issue nonce");
    let nonce = match issued {
        PrivilegedResponse::NonceIssued(n) => n,
        other => panic!("expected NonceIssued, got {other:?}"),
    };

    let verify_peek: PrivilegedResponse = client
        .request(&PrivilegedRequest::VerifyPhysicalNonce {
            nonce: nonce.clone(),
        })
        .await
        .expect("verify peek");
    assert_eq!(
        verify_peek,
        PrivilegedResponse::NonceVerified {
            valid: true,
            reason: None,
        }
    );

    let ring3_ok: PrivilegedResponse = client
        .request(&PrivilegedRequest::ValidateAndAuthorize {
            request: ring3_req.clone(),
            signed_nonce: Some(nonce.clone()),
        })
        .await
        .expect("ring3 accepted with valid nonce");
    assert_eq!(
        ring3_ok,
        PrivilegedResponse::Authorized {
            ring_level: RingLevel::Ring3PrivilegedCrit,
            requires_snapshot: true,
        }
    );

    // Replay of the consumed nonce MUST be rejected!
    let ring3_replay: PrivilegedResponse = client
        .request(&PrivilegedRequest::ValidateAndAuthorize {
            request: ring3_req,
            signed_nonce: Some(nonce),
        })
        .await
        .expect("ring3 replay check");
    assert!(matches!(
        ring3_replay,
        PrivilegedResponse::Denied {
            status: ToolStatus::DeniedRing3NonceInvalid,
            ..
        }
    ));

    // 4. BTRFS RO Snapshot + Rollback 20 modified/deleted files + 5 created files over IPC (< 100 ms),
    //    preserving @lirai_state DB untouched!
    let home_docs = tmp.path().join("home").join("user").join("work");
    fs::create_dir_all(&home_docs).expect("create work dir");
    let mut orig_files: Vec<PathBuf> = Vec::with_capacity(20);
    for i in 0..20 {
        let p = home_docs.join(format!("item_{i:02}.md"));
        fs::write(&p, format!("v1-data-{i}")).expect("write original");
        orig_files.push(p);
    }
    let state_db = tmp.path().join("var_lib_lirai_state").join("lirai_state.db");
    fs::write(&state_db, "DB_BEFORE").expect("write state db");

    let snap_resp: PrivilegedResponse = client
        .request(&PrivilegedRequest::SnapshotCreateRo {
            session_id: "ipc-undo-sess".into(),
            subvolume_source: "@home".into(),
        })
        .await
        .expect("snapshot create");
    let manifest = match snap_resp {
        PrivilegedResponse::SnapshotCreated(m) => m,
        other => panic!("expected SnapshotCreated, got {other:?}"),
    };
    assert!(manifest.read_only);

    // Mutate 10 files, delete 10 files, create 5 new files, and update @lirai_state DB.
    let mut mod_paths = Vec::new();
    for (i, p) in orig_files.iter().enumerate() {
        if i < 10 {
            fs::write(p, "MUTATED").expect("mutate");
        } else {
            fs::remove_file(p).expect("delete");
        }
        mod_paths.push(p.to_string_lossy().into_owned());
    }
    let mut created_paths = Vec::new();
    for i in 0..5 {
        let p = home_docs.join(format!("created_{i}.tmp"));
        fs::write(&p, "NEW").expect("create");
        created_paths.push(p.to_string_lossy().into_owned());
    }
    fs::write(&state_db, "DB_AFTER_MUTATION").expect("update state db");

    let rec_resp: PrivilegedResponse = client
        .request(&PrivilegedRequest::SnapshotRecordPaths {
            snapshot_id: manifest.id.clone(),
            created_paths: created_paths.clone(),
            modified_paths: mod_paths,
        })
        .await
        .expect("record paths");
    assert!(matches!(rec_resp, PrivilegedResponse::SnapshotUpdated(_)));

    let undo_resp: PrivilegedResponse = client
        .request(&PrivilegedRequest::UndoSession {
            session_id: "ipc-undo-sess".into(),
        })
        .await
        .expect("undo session");
    match undo_resp {
        PrivilegedResponse::SessionReverted {
            restored_files,
            deleted_files,
            elapsed_ms,
            ..
        } => {
            assert_eq!(restored_files, 20);
            assert_eq!(deleted_files, 5);
            assert!(elapsed_ms < 100, "IPC undo took {elapsed_ms} ms");
        }
        other => panic!("expected SessionReverted, got {other:?}"),
    }
    assert_eq!(
        fs::read_to_string(&state_db).expect("read state db"),
        "DB_AFTER_MUTATION"
    );

    let list_resp: PrivilegedResponse = client
        .request(&PrivilegedRequest::ListSnapshots { limit: 10 })
        .await
        .expect("list snapshots");
    assert!(matches!(list_resp, PrivilegedResponse::SnapshotList(v) if v.len() == 1));

    // 5. SecLab 2-level switch + nftables scope guard + < 1s @seclab reset over IPC.
    let netaudit_blocked: PrivilegedResponse = client
        .request(&PrivilegedRequest::SecLabSwitchMode {
            mode: SecLabMode::SecLabNetAudit,
            scope: None,
            physical_nonce: None,
        })
        .await
        .expect("netaudit blocked");
    assert!(matches!(
        netaudit_blocked,
        PrivilegedResponse::Denied {
            status: ToolStatus::DeniedRing3NonceRequired,
            ..
        }
    ));

    let scope = SecLabScope {
        authorized_cidrs: vec!["127.0.0.0/8".into(), "10.10.0.0/16".into()],
        authorized_domains: vec!["ctf.local".into()],
        cgroup_id: "0x00100001".into(),
    };
    let netaudit_nonce = match client
        .request(&PrivilegedRequest::IssuePhysicalNonce {
            request_id: "req-netaudit-ipc".into(),
            session_id: "ipc-sess-1".into(),
        })
        .await
        .expect("issue netaudit nonce")
    {
        PrivilegedResponse::NonceIssued(n) => n,
        other => panic!("unexpected {other:?}"),
    };

    let netaudit_ok: PrivilegedResponse = client
        .request(&PrivilegedRequest::SecLabSwitchMode {
            mode: SecLabMode::SecLabNetAudit,
            scope: Some(scope.clone()),
            physical_nonce: Some(netaudit_nonce),
        })
        .await
        .expect("netaudit ok");
    assert!(matches!(
        netaudit_ok,
        PrivilegedResponse::SecLabState {
            mode: SecLabMode::SecLabNetAudit,
            active_nft_rules,
            ..
        } if active_nft_rules >= 7
    ));

    // Confirm rendered nftables rulesets and packet enforcement match Section 4.5.
    assert!(render_daily_shield_nft().contains("table inet lirai_shield"));
    assert!(render_seclab_scope_nft(&scope)
        .expect("render")
        .contains("SECLAB_SCOPE_DROP: "));
    assert!(matches!(
        state.firewall.evaluate_egress(EgressPacket {
            cgroup_id: 0x0010_0001,
            dst_ip: Ipv4Addr::new(9, 9, 9, 9),
            dst_port: 53,
        }),
        PacketVerdict::Drop {
            log_prefix: Some(SECLAB_SCOPE_DROP_PREFIX),
            ..
        }
    ));
    assert!(state
        .firewall
        .evaluate_egress(EgressPacket {
            cgroup_id: 0x0010_0001,
            dst_ip: Ipv4Addr::new(10, 10, 99, 5),
            dst_port: 443,
        })
        .is_accepted());

    let reset_resp: PrivilegedResponse = client
        .request(&PrivilegedRequest::SecLabReset {
            physical_nonce: None,
        })
        .await
        .expect("seclab reset");
    assert!(matches!(
        reset_resp,
        PrivilegedResponse::SecLabResetDone { elapsed_ms } if elapsed_ms < 1_000
    ));

    // 6. PkgInstall over IPC: rejects injection and accepts sanitized packages with Ring 3 nonce.
    let pkg_nonce_bad = match client
        .request(&PrivilegedRequest::IssuePhysicalNonce {
            request_id: "req-pkg-bad".into(),
            session_id: "ipc-sess-1".into(),
        })
        .await
        .expect("issue pkg nonce")
    {
        PrivilegedResponse::NonceIssued(n) => n,
        other => panic!("unexpected {other:?}"),
    };
    let pkg_injected: PrivilegedResponse = client
        .request(&PrivilegedRequest::PkgInstall {
            packages: vec!["gimp; rm -rf /".into()],
            physical_nonce: pkg_nonce_bad,
        })
        .await
        .expect("pkg injection check");
    assert!(matches!(pkg_injected, PrivilegedResponse::Denied { .. }));

    let pkg_nonce_ok = match client
        .request(&PrivilegedRequest::IssuePhysicalNonce {
            request_id: "req-pkg-ok".into(),
            session_id: "ipc-sess-1".into(),
        })
        .await
        .expect("issue pkg ok nonce")
    {
        PrivilegedResponse::NonceIssued(n) => n,
        other => panic!("unexpected {other:?}"),
    };
    let pkg_ok: PrivilegedResponse = client
        .request(&PrivilegedRequest::PkgInstall {
            packages: vec!["krita".into(), "linux-zen".into()],
            physical_nonce: pkg_nonce_ok,
        })
        .await
        .expect("pkg ok");
    assert!(matches!(
        pkg_ok,
        PrivilegedResponse::PkgResult { success: true, .. }
    ));

    // 7. Sentinel events recorded from earlier taint denial are queryable over IPC.
    let events_resp: PrivilegedResponse = client
        .request(&PrivilegedRequest::GetSentinelEvents { limit: 10 })
        .await
        .expect("get sentinel events");
    assert!(matches!(
        events_resp,
        PrivilegedResponse::SentinelEvents(ev) if !ev.is_empty()
    ));

    // 8. Live HumanYield subscription stream over IPC (< 10 ms) & zero keylogger drop of KEY_A.
    let mut yield_client = IpcStream::connect(&sockets.privileged)
        .await
        .expect("connect yield subscriber");
    yield_client
        .send(&PrivilegedRequest::SubscribeHumanYield)
        .await
        .expect("subscribe yield");

    // Yield brief tick so server task registers broadcast receiver before emitting events.
    tokio::time::sleep(std::time::Duration::from_millis(15)).await;

    // Letter key KEY_A (30) MUST be completely discarded.
    state
        .yield_watcher
        .process_raw_bytes(&RawInputEvent::new(EV_KEY, 30, 1).to_le_bytes());

    let t_mouse = Instant::now();
    state
        .yield_watcher
        .process_raw_bytes(&RawInputEvent::new(EV_REL, REL_X, 12).to_le_bytes());
    let ev1: PrivilegedResponse = yield_client.recv().await.expect("recv mouse yield");
    let yield_latency_ms = t_mouse.elapsed().as_millis();
    assert!(
        yield_latency_ms < 10,
        "IPC HumanYield latency {yield_latency_ms} ms exceeded 10 ms SLA"
    );
    assert!(matches!(
        ev1,
        PrivilegedResponse::HumanYield(s) if s.yielded && s.trigger == YieldTrigger::PhysicalMouseMove
    ));

    // Emit REL_Y and KEY_ESC sequentially; verify exact triggers.
    state
        .yield_watcher
        .process_raw_bytes(&RawInputEvent::new(EV_REL, REL_Y, -4).to_le_bytes());
    let ev2: PrivilegedResponse = yield_client.recv().await.expect("recv rel_y yield");
    assert!(matches!(
        ev2,
        PrivilegedResponse::HumanYield(s) if s.yielded && s.trigger == YieldTrigger::PhysicalMouseMove
    ));

    state
        .yield_watcher
        .process_raw_bytes(&RawInputEvent::new(EV_KEY, KEY_ESC, 1).to_le_bytes());
    let ev3: PrivilegedResponse = yield_client.recv().await.expect("recv esc yield");
    assert!(matches!(
        ev3,
        PrivilegedResponse::HumanYield(s) if s.yielded && s.trigger == YieldTrigger::EscapeKey
    ));

    // Clean shutdown.
    let _ = shutdown_tx.send(true);
    let _ = server_handle.await;
}
