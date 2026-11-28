//! Comprehensive unit & integration tests for `lirai-core` (Steps 3, 4, and 5).
//!
//! Covers all required acceptance criteria natively on both Windows and Linux:
//! - `dbus_wire`: native D-Bus v1 binary wire encoding/decoding & address parsing (zero CLI forks)
//! - `kwin_wm` & `atspi_bridge`: window ops & `ui_read_tree` `< 20 ms`, strict `< 1,500 tokens` cap
//! - `dbus_bridge`: PipeWire, NetworkManager, BlueZ, UPower controls
//! - `fs_ops`: mandatory RO snapshot enforcement, manifest path recording, taint & `@lirai_state` guards
//! - `input_virtual`: cubic Bezier click/drag on non-AT-SPI canvas, `< 10 ms` `HumanYield`, portal reconnect & read-only fallback
//! - `vision_grounding`: `>= 0.65` coordinates vs `< 0.65` `NeedHumanClarification` + perceptual frame hash
//! - `theme_engine`: WCAG 4.5:1 validation/auto-correction, K-Means palette extraction, `< 200 ms` atomic sync + Undo Theme
//! - `app_hub`: WinBoat 8 GB rejection (+ LibreOffice/OnlyOffice/Word Web alternatives), 16 GB+KVM allow, Waydroid `binder_linux`, Creator Auto-Yield
//! - `ipc_server`: full async `IpcListener`/`IpcStream` dispatch + live `lirai-hud` `HudEvent` streaming

use std::sync::Arc;
use std::time::{Duration, Instant};

use lirai_core::app_hub::{
    AppHubError, AppHubManager, HardwareProbe, InMemoryAppExecutorBackend, StaticHardwareProbe,
};
use lirai_core::atspi_bridge::{
    estimate_tokens, AtspiBridge, InMemoryAtspiBackend, RawUiTree, UiBounds, UiNode,
    MAX_TREE_TOKENS,
};
use lirai_core::dbus_bridge::{DbusBridge, InMemorySysControlBackend};
use lirai_core::dbus_wire::{
    decode_message, encode_method_call, DbusAddress, DbusArg, DbusMessageType, DbusMethodCall,
};
use lirai_core::fs_ops::{FsOpsError, FsOpsManager, MockSnapshotClient};
use lirai_core::input_virtual::{
    generate_cubic_bezier_path, EiSessionState, HumanYieldHandle, InMemoryEiCanvasBackend,
    InputError, MouseButton, VirtualInputController, VirtualInputEvent,
};
use lirai_core::kwin_wm::{InMemoryKWinBackend, KWinManager, TileLayout};
use lirai_core::theme_engine::{
    derive_theme_from_wallpaper_pixels, enforce_wcag_aa, extract_palette_kmeans, ThemeEngine,
    ThemeSyncPaths,
};
use lirai_core::vision_grounding::{
    compute_perceptual_hash, perceptual_hash_hamming_distance, CapturedFrame,
    ConfigurableVisionModelBackend, GroundingOutcome, InMemoryScreenCaptureBackend,
    VisionAdapterKind, VisionGroundingEngine, CONFIDENCE_THRESHOLD,
};
use lirai_core::{run_core_server, CoreDaemon};
use lirai_proto::{
    HardwareProfile, HardwareSnapshot, HudEvent, HumanYieldSignal, IpcListener, IpcStream,
    SocketPaths, TaintContext, ThemeTokens, ToolCall, ToolRequest, ToolResponse, ToolStatus,
    YieldTrigger, WCAG_AA_MIN_RATIO,
};
use serde_json::json;
use tempfile::tempdir;
use tokio::sync::{broadcast, watch};

// ---------------------------------------------------------------------------
// Step 3: Native D-Bus Wire Protocol, KWin WM, AT-SPI2, System D-Bus, FS Ops
// ---------------------------------------------------------------------------

#[test]
fn dbus_wire_address_parsing_and_binary_roundtrip() {
    let addr = DbusAddress::parse("unix:path=/run/user/1000/bus,guid=abc123").unwrap();
    assert_eq!(addr, DbusAddress::UnixPath("/run/user/1000/bus".to_string()));

    let escaped = DbusAddress::parse("unix:path=/tmp/my%20bus/sock").unwrap();
    assert_eq!(
        escaped,
        DbusAddress::UnixPath("/tmp/my bus/sock".to_string())
    );

    let call = DbusMethodCall {
        destination: "org.kde.KWin".to_string(),
        path: "/KWin".to_string(),
        interface: "org.kde.KWin".to_string(),
        member: "reconfigure".to_string(),
        args: vec![DbusArg::String("blur".to_string())],
    };
    let wire = encode_method_call(42, &call);
    assert_eq!(wire[0], b'l');
    assert_eq!(wire[1], DbusMessageType::MethodCall as u8);

    let decoded = decode_message(&wire).expect("decode D-Bus wire frame");
    assert_eq!(decoded.msg_type, DbusMessageType::MethodCall);
    assert_eq!(decoded.signature, "s");
    assert_eq!(decoded.first_string().as_deref(), Some("blur"));
}

#[tokio::test]
async fn kwin_wm_window_ops_and_reconfigure_under_20ms() {
    let backend = Arc::new(InMemoryKWinBackend::with_default_desktop());
    let kwin = KWinManager::new(backend.clone());

    let start = Instant::now();

    let listed = kwin.handle_action("list", None, None).await.unwrap();
    assert_eq!(listed.windows.len(), 3);
    assert_eq!(listed.active_app_class.as_deref(), Some("org.kde.dolphin"));

    let focused = kwin
        .handle_action("focus", Some("firefox"), None)
        .await
        .unwrap();
    assert_eq!(focused.active_app_class.as_deref(), Some("firefox"));

    let tiled_left = kwin
        .handle_action("tile", Some("firefox"), Some("left"))
        .await
        .unwrap();
    let win_left = tiled_left.affected_window.unwrap();
    assert_eq!(win_left.tile_layout, TileLayout::Left);
    assert_eq!(win_left.x, 0);
    assert_eq!(win_left.width, 960);

    let tiled_right = kwin
        .handle_action("tile", Some("libreoffice"), Some("right"))
        .await
        .unwrap();
    let win_right = tiled_right.affected_window.unwrap();
    assert_eq!(win_right.tile_layout, TileLayout::Right);
    assert_eq!(win_right.x, 960);

    let maximized = kwin
        .handle_action("tile", Some("dolphin"), Some("maximize"))
        .await
        .unwrap();
    assert!(maximized.affected_window.unwrap().maximized);

    let grid = kwin
        .handle_action("tile", None, Some("grid"))
        .await
        .unwrap();
    assert!(grid
        .windows
        .iter()
        .all(|w| w.tile_layout == TileLayout::Grid));

    let closed = kwin
        .handle_action("close", Some("firefox"), None)
        .await
        .unwrap();
    assert_eq!(closed.windows.len(), 2);

    kwin.reconfigure().await.unwrap();
    assert_eq!(backend.reconfigure_count(), 1);

    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(20),
        "KWin window ops + reconfigure took {:?} (must be < 20 ms)",
        elapsed
    );
}

#[tokio::test]
async fn atspi_bridge_read_tree_under_20ms_and_strict_1500_token_budget() {
    // Build a huge 600-node accessibility tree with decorative fillers + interactive controls.
    let mut nodes = Vec::with_capacity(600);
    for i in 1u16..=600 {
        let is_filler = i % 3 == 0;
        nodes.push(UiNode {
            id: i,
            parent_id: if i == 1 { None } else { Some(1) },
            role: if is_filler {
                "filler".to_string()
            } else if i % 2 == 0 {
                "push button".to_string()
            } else {
                "text".to_string()
            },
            name: if is_filler {
                String::new()
            } else {
                format!(
                    "Interactive Control Label Number {i} With Descriptive Extra Metadata Payload"
                )
            },
            value: if i % 5 == 0 {
                Some(format!("value-{i}"))
            } else {
                None
            },
            bounds: UiBounds {
                x: (i32::from(i) * 12) % 1800,
                y: (i32::from(i) * 7) % 1000,
                w: 120,
                h: 30,
            },
            actions: if is_filler {
                Vec::new()
            } else {
                vec!["click".to_string(), "focus".to_string()]
            },
            states: if i == 2 {
                vec!["focused".to_string(), "enabled".to_string()]
            } else {
                vec!["enabled".to_string(), "visible".to_string()]
            },
            interactive: !is_filler,
        });
    }

    let backend = Arc::new(InMemoryAtspiBackend::new(RawUiTree {
        app_class: "libreoffice-writer".to_string(),
        window_title: "Large Document — LibreOffice Writer".to_string(),
        nodes,
    }));
    let bridge = AtspiBridge::new(backend.clone());

    let start = Instant::now();
    let snap = bridge.read_tree(500).await.unwrap();
    let elapsed = start.elapsed();

    assert!(
        elapsed < Duration::from_millis(20),
        "ui_read_tree took {:?} (must be < 20 ms)",
        elapsed
    );
    assert!(
        snap.estimated_tokens < MAX_TREE_TOKENS,
        "estimated_tokens {} must be strictly < {MAX_TREE_TOKENS}",
        snap.estimated_tokens
    );
    // Double-check against the actual serialized JSON string as well.
    let serialized = serde_json::to_string(&json!({
        "app_class": &snap.app_class,
        "window_title": &snap.window_title,
        "nodes": &snap.nodes,
    }))
    .unwrap();
    assert!(
        estimate_tokens(&serialized) < MAX_TREE_TOKENS,
        "serialized JSON exceeded 1,500 token cap"
    );
    // Focused node #2 MUST survive deterministic priority pruning.
    assert!(snap.nodes.iter().any(|n| n.id == 2));
    assert!(snap.pruned_nodes > 0);

    // Verify UiActNode (click, focus, set_text) completes < 20 ms.
    let act_start = Instant::now();
    let click_res = bridge.act_node(2, "click", None).await.unwrap();
    assert_eq!(click_res.action, "click");
    assert_eq!(backend.clicks_for(2), 1);

    let focus_res = bridge.act_node(5, "focus", None).await.unwrap();
    assert!(focus_res.focused);

    let text_res = bridge
        .act_node(5, "set_text", Some("Halo Lirai OS".to_string()))
        .await
        .unwrap();
    assert_eq!(text_res.updated_value.as_deref(), Some("Halo Lirai OS"));
    assert!(act_start.elapsed() < Duration::from_millis(20));
}

#[tokio::test]
async fn dbus_bridge_controls_pipewire_network_bluez_and_upower() {
    let bridge = DbusBridge::new(Arc::new(InMemorySysControlBackend::default()));

    let audio = bridge
        .handle_sys_control("audio", &json!({"volume": 42, "mute": true}))
        .await
        .unwrap();
    assert_eq!(audio["volume_percent"], 42);
    assert_eq!(audio["muted"], true);

    let wifi = bridge
        .handle_sys_control("wifi", &json!({"connect_ssid": "Studio-6E"}))
        .await
        .unwrap();
    assert_eq!(wifi["enabled"], true);
    assert_eq!(wifi["connected_ssid"], "Studio-6E");

    let bt = bridge
        .handle_sys_control("bluetooth", &json!({"connect": "AA:BB:CC:DD:EE:FF"}))
        .await
        .unwrap();
    assert_eq!(bt["powered"], true);
    assert_eq!(bt["connected_devices"][0], "AA:BB:CC:DD:EE:FF");

    let power = bridge
        .handle_sys_control("power", &json!({"profile": "performance"}))
        .await
        .unwrap();
    assert_eq!(power["profile"], "performance");

    assert!(bridge
        .handle_sys_control("power", &json!({"profile": "invalid-mode"}))
        .await
        .is_err());
}

#[tokio::test]
async fn fs_ops_refuses_writes_without_confirmed_ro_snapshot_and_records_manifest() {
    let dir = tempdir().unwrap();
    let src_file = dir.path().join("draft.txt");
    let copy_file = dir.path().join("draft_copy.txt");
    let moved_file = dir.path().join("renamed.txt");
    let new_folder = dir.path().join("organized");
    std::fs::write(&src_file, b"hello lirai").unwrap();

    // 1. Refusing snapshot client -> MUST block write and leave disk untouched.
    let refusing_fs = FsOpsManager::new(
        Arc::new(MockSnapshotClient::refusing()),
        dir.path().join("trash"),
    );
    let err = refusing_fs
        .organize(
            "sess-no-snap",
            &TaintContext::clean(),
            "copy",
            src_file.to_str().unwrap(),
            Some(copy_file.to_str().unwrap()),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, FsOpsError::SnapshotRequired(_)));
    assert!(
        !copy_file.exists(),
        "copy destination must NOT exist when snapshot is refused"
    );

    // 2. Non-read-only snapshot -> MUST ALSO block write!
    let writable_snap_fs = FsOpsManager::new(
        Arc::new(MockSnapshotClient::returning_writable_snapshot()),
        dir.path().join("trash"),
    );
    let err = writable_snap_fs
        .organize(
            "sess-writable-snap",
            &TaintContext::clean(),
            "mkdir",
            new_folder.to_str().unwrap(),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, FsOpsError::SnapshotRequired(_)));
    assert!(!new_folder.exists());

    // 3. Confirmed RO snapshot -> succeeds and records created_paths & modified_paths!
    let mock_client = Arc::new(MockSnapshotClient::confirming());
    let fs_ops = FsOpsManager::new(mock_client.clone(), dir.path().join("trash"));

    // Tainted sensitive path rejected even with confirming snapshot.
    let taint = TaintContext::tainted(vec!["web:https://untrusted.example".to_string()]);
    let taint_err = fs_ops
        .organize(
            "sess-taint",
            &taint,
            "copy",
            "/home/user/.ssh/id_ed25519",
            Some(copy_file.to_str().unwrap()),
        )
        .await
        .unwrap_err();
    assert!(matches!(taint_err, FsOpsError::TaintDenied { .. }));

    // Protected @lirai_state path rejected even when untainted.
    let state_err = fs_ops
        .organize(
            "sess-state",
            &TaintContext::clean(),
            "trash",
            "/home/user/.local/share/lirai/state/lirai_state.db",
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(state_err, FsOpsError::ProtectedPath(_)));

    // Safe mkdir + copy + rename + trash.
    let r_mkdir = fs_ops
        .organize(
            "sess-42",
            &TaintContext::clean(),
            "mkdir",
            new_folder.to_str().unwrap(),
            None,
        )
        .await
        .unwrap();
    assert!(new_folder.is_dir());
    assert_eq!(r_mkdir.created_paths, vec![new_folder.to_str().unwrap()]);

    let r_copy = fs_ops
        .organize(
            "sess-42",
            &TaintContext::clean(),
            "copy",
            src_file.to_str().unwrap(),
            Some(copy_file.to_str().unwrap()),
        )
        .await
        .unwrap();
    assert!(copy_file.exists());
    assert_eq!(r_copy.snapshot_id, r_mkdir.snapshot_id);
    assert_eq!(r_copy.created_paths, vec![copy_file.to_str().unwrap()]);

    let r_move = fs_ops
        .organize(
            "sess-42",
            &TaintContext::clean(),
            "rename",
            copy_file.to_str().unwrap(),
            Some(moved_file.to_str().unwrap()),
        )
        .await
        .unwrap();
    assert!(!copy_file.exists());
    assert!(moved_file.exists());
    assert_eq!(r_move.modified_paths, vec![copy_file.to_str().unwrap()]);
    assert_eq!(r_move.created_paths, vec![moved_file.to_str().unwrap()]);

    let r_trash = fs_ops
        .organize(
            "sess-42",
            &TaintContext::clean(),
            "trash",
            moved_file.to_str().unwrap(),
            None,
        )
        .await
        .unwrap();
    assert!(!moved_file.exists());
    assert!(r_trash.dst.is_some());

    let recorded = mock_client
        .get_manifest(&r_mkdir.snapshot_id)
        .expect("manifest recorded in privileged snapshot store");
    assert!(recorded.read_only);
    assert!(recorded
        .created_paths
        .contains(&new_folder.to_string_lossy().to_string()));
    assert!(recorded
        .modified_paths
        .contains(&moved_file.to_string_lossy().to_string()));
}

// ---------------------------------------------------------------------------
// Step 4: Tier 3 Virtual Input (Bezier + HumanYield < 10 ms + Portal Recovery)
//         & Vision Grounding (< 0.65 Clarification + Perceptual Hash)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn input_virtual_bezier_click_drag_human_yield_under_10ms_and_portal_reconnect() {
    // 1. Verify cubic Bezier trajectory is curved (not a straight line) and hits exact endpoints.
    let path = generate_cubic_bezier_path((100, 100), (700, 500), 20);
    assert_eq!(path.first(), Some(&(100, 100)));
    assert_eq!(path.last(), Some(&(700, 500)));
    assert_eq!(path.len(), 21);
    let mid = path[10];
    // On a straight line from (100,100) to (700,500), midpoint is (400,300); cubic bow offsets it.
    assert!(
        (mid.0 - 400).abs() + (mid.1 - 300).abs() > 0,
        "Bezier midpoint should bow organically off the straight line"
    );

    // 2. Click & Drag on non-AT-SPI canvas.
    let backend = Arc::new(InMemoryEiCanvasBackend::new((50, 50)));
    let (yield_handle, _rx) = HumanYieldHandle::new();
    let (hud_tx, _hud_rx) = broadcast::channel(64);
    let ctrl = Arc::new(
        VirtualInputController::new(backend.clone(), yield_handle.clone(), Some(hud_tx))
            .with_motion_profile(16, Duration::ZERO),
    );

    let click = ctrl.mouse_move_click(420, 310, "left", false).await.unwrap();
    assert_eq!(click.final_position, (420, 310));
    assert!(click.trajectory_points >= 17);
    assert!(backend.held_buttons().is_empty());

    let drag = ctrl.mouse_drag(200, 200, 640, 480).await.unwrap();
    assert_eq!(drag.final_position, (640, 480));
    assert!(backend.held_buttons().is_empty());
    let events = backend.recorded_events();
    assert!(events.iter().any(|e| matches!(
        e,
        VirtualInputEvent::PointerButton {
            button: MouseButton::Left,
            pressed: true,
            x: 200,
            y: 200
        }
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        VirtualInputEvent::PointerButton {
            button: MouseButton::Left,
            pressed: false,
            x: 640,
            y: 480
        }
    )));

    // 3. Portal drop automatically reconnects cleanly (Section 4.6).
    backend.simulate_portal_drop();
    let after_drop = ctrl.mouse_scroll(-120).await.unwrap();
    assert!(after_drop.reconnected);
    assert_eq!(after_drop.session_state, EiSessionState::Connected);
    assert_eq!(backend.reconnect_count(), 1);

    // 4. Instant HumanYield halts active Bezier drag in < 10 ms and releases held mouse button!
    let slow_ctrl = Arc::new(
        VirtualInputController::new(backend.clone(), yield_handle.clone(), None)
            .with_motion_profile(50, Duration::from_millis(8)),
    );
    let drag_handle = {
        let c = Arc::clone(&slow_ctrl);
        tokio::spawn(async move { c.mouse_drag(100, 100, 1200, 800).await })
    };

    // Wait briefly so the drag is actively mid-flight, then trigger physical HumanYield.
    tokio::time::sleep(Duration::from_millis(25)).await;
    let trigger_instant = Instant::now();
    yield_handle.trigger(HumanYieldSignal::active(YieldTrigger::PhysicalMouseMove, 12345));

    let res = drag_handle.await.expect("drag task joined");
    let abort_elapsed = trigger_instant.elapsed();

    assert!(
        matches!(
            res,
            Err(InputError::YieldedToHuman {
                trigger: YieldTrigger::PhysicalMouseMove,
                ..
            })
        ),
        "expected YieldedToHuman, got {res:?}"
    );
    assert!(
        abort_elapsed < Duration::from_millis(10),
        "HumanYield took {:?} (must halt active motion in < 10 ms)",
        abort_elapsed
    );
    assert!(
        backend.held_buttons().is_empty(),
        "held drag button must be released upon HumanYield"
    );

    // 5. Portal denial degrades cleanly to ReadOnlyFallback (Section 4.6).
    yield_handle.clear();
    backend.set_portal_denied(true);
    let denied = ctrl.mouse_move_click(300, 300, "left", false).await;
    assert!(matches!(denied, Err(InputError::ReadOnlyFallback)));
    assert_eq!(ctrl.session_state(), EiSessionState::ReadOnlyFallback);
}

#[tokio::test]
async fn vision_grounding_enforces_0_65_threshold_and_perceptual_frame_hash() {
    assert_eq!(
        VisionAdapterKind::for_profile(HardwareProfile::Lite),
        VisionAdapterKind::GoClickOnnxRapidOcr
    );
    assert_eq!(
        VisionAdapterKind::for_profile(HardwareProfile::Standard),
        VisionAdapterKind::Qwen25Vl3b
    );
    assert_eq!(
        VisionAdapterKind::for_profile(HardwareProfile::Workstation),
        VisionAdapterKind::UiTars7b
    );

    let capture = Arc::new(InMemoryScreenCaptureBackend::gradient(64, 36, 1));
    let model = Arc::new(ConfigurableVisionModelBackend::sample_for_profile(
        HardwareProfile::Lite,
    ));
    let (hud_tx, mut hud_rx) = broadcast::channel(16);
    let engine = VisionGroundingEngine::new(capture.clone(), model, Some(hud_tx));

    // Confidence >= 0.65 -> Located with center coordinates & frame hash.
    let located = engine.find_element("Export PDF").await.unwrap();
    assert!(!engine.is_model_loaded(), "vision model must unload after use");
    match located {
        GroundingOutcome::Located {
            x,
            y,
            confidence,
            adapter,
            frame_hash,
            ..
        } => {
            assert!(confidence >= CONFIDENCE_THRESHOLD);
            assert_eq!((x, y), (890, 138));
            assert_eq!(adapter, VisionAdapterKind::GoClickOnnxRapidOcr);
            assert_eq!(frame_hash.len(), 16);
        }
        other => panic!("expected Located, got {other:?}"),
    }

    // Confidence < 0.65 -> NeedHumanClarification with bounding box + HUD event!
    let uncertain = engine.find_element("Ambiguous Render Node").await.unwrap();
    match uncertain {
        GroundingOutcome::NeedsClarification { clarification, .. } => {
            assert!(clarification.confidence < CONFIDENCE_THRESHOLD);
            assert_eq!(clarification.x, 410);
            assert_eq!(clarification.y, 300);
            assert_eq!(clarification.width, 96);
            assert_eq!(clarification.height, 32);
            assert!(clarification.question.contains("48%"));
        }
        other => panic!("expected NeedsClarification, got {other:?}"),
    }

    let hud_evt = hud_rx.recv().await.unwrap();
    assert!(matches!(hud_evt, HudEvent::VisualClarificationRequested(_)));

    // Perceptual hash differentiates visually changed frames for the 3-retry loop guard.
    let h1 = engine.capture_frame_hash().await.unwrap();
    let h1_repeat = engine.capture_frame_hash().await.unwrap();
    assert_eq!(perceptual_hash_hamming_distance(&h1, &h1_repeat), 0);

    let mut alt_rgb = Vec::with_capacity(64 * 36 * 3);
    for y in 0..36u32 {
        for x in 0..64u32 {
            let v = if x < 32 { 250u8 } else { 15u8 };
            alt_rgb.push(v);
            alt_rgb.push((y * 6) as u8);
            alt_rgb.push(255 - v);
        }
    }
    let h2 = compute_perceptual_hash(64, 36, &alt_rgb);
    capture.set_frame(CapturedFrame::from_rgb(64, 36, alt_rgb));
    assert!(
        perceptual_hash_hamming_distance(&h1, &h2) > 4,
        "distinct screens must yield different perceptual hashes"
    );
}

// ---------------------------------------------------------------------------
// Step 5: AI Living Aesthetic (Theme Engine) & Universal App Hub + Creator Auto-Yield
// ---------------------------------------------------------------------------

#[tokio::test]
async fn theme_engine_wcag_correction_kmeans_atomic_sync_under_200ms_and_undo() {
    // 1. WCAG 2.1 AA (>= 4.5:1) validation & auto-correction on terrible low-contrast colors.
    let mut bad = ThemeTokens::default_midnight();
    bad.surface = "#10141F".to_string();
    bad.text_primary = "#262C3D".to_string(); // ~1.3:1 fail
    bad.text_secondary = "#1F2433".to_string(); // ~1.2:1 fail
    bad.accent = "#202840".to_string(); // ~1.3:1 fail
    assert!(!bad.is_wcag_aa_valid());

    let report = enforce_wcag_aa(&mut bad);
    assert!(!report.originally_compliant);
    assert!(report.adjusted_fields.contains(&"text_primary".to_string()));
    assert!(report.adjusted_fields.contains(&"text_secondary".to_string()));
    assert!(report.adjusted_fields.contains(&"accent".to_string()));
    assert!(bad.is_wcag_aa_valid());
    assert!(bad.wcag_aa_compliant);
    assert!(bad.wcag_min_ratio >= WCAG_AA_MIN_RATIO);

    // 2. Pure-Rust K-Means dominant wallpaper color extraction.
    let mut sunset_pixels = Vec::new();
    for _ in 0..300 {
        sunset_pixels.push((28, 16, 36)); // deep twilight sky
    }
    for _ in 0..180 {
        sunset_pixels.push((255, 118, 64)); // vivid sunset orange
    }
    for _ in 0..120 {
        sunset_pixels.push((244, 194, 120)); // warm horizon gold
    }
    let clusters = extract_palette_kmeans(&sunset_pixels, 3, 16);
    assert_eq!(clusters.len(), 3);
    assert_eq!(clusters[0].weight, 300);

    let derived = derive_theme_from_wallpaper_pixels("Wallpaper Senja", &sunset_pixels, true, None);
    assert!(derived.is_wcag_aa_valid());
    assert!(derived.wcag_min_ratio >= WCAG_AA_MIN_RATIO);

    // 3. Atomic < 200 ms sync (KWin + Qt6 + GTK4 + HUD) + exact Undo Theme restoration!
    let dir = tempdir().unwrap();
    let paths = ThemeSyncPaths::for_home(dir.path());
    let kwin_backend = Arc::new(InMemoryKWinBackend::with_default_desktop());
    let kwin = KWinManager::new(kwin_backend.clone());
    let (hud_tx, mut hud_rx) = broadcast::channel(16);
    let engine = ThemeEngine::new(paths.clone(), kwin, Some(hud_tx));

    let initial_tokens = engine.current_theme();

    let sync_start = Instant::now();
    let applied = engine
        .apply_from_json(&json!({
            "preset": "senja",
            "blur_radius": 28
        }))
        .await
        .unwrap();
    let sync_elapsed = sync_start.elapsed();

    assert!(
        sync_elapsed < Duration::from_millis(200),
        "atomic theme sync took {:?} (must be < 200 ms)",
        sync_elapsed
    );
    assert!(applied.tokens.is_wcag_aa_valid());
    assert_eq!(applied.tokens.name, "Lirai Senja");
    assert_eq!(kwin_backend.reconfigure_count(), 1);
    assert!(paths.kwinrc.exists());
    assert!(paths.qt_color_scheme.exists());
    assert!(paths.kdeglobals.exists());
    assert!(paths.gtk4_css.exists());
    assert!(paths.gtk3_css.exists());

    let gtk_css = std::fs::read_to_string(&paths.gtk4_css).unwrap();
    assert!(gtk_css.contains(&applied.tokens.surface));
    assert!(gtk_css.contains(&applied.tokens.accent));

    match hud_rx.recv().await.unwrap() {
        HudEvent::ThemeUpdated(t) => assert_eq!(t, applied.tokens),
        other => panic!("expected HudEvent::ThemeUpdated, got {other:?}"),
    }

    // Undo Theme restores EXACT prior tokens (< 200 ms) and notifies KWin + HUD!
    let undo_start = Instant::now();
    let undone = engine.undo_theme().await.unwrap();
    assert!(undo_start.elapsed() < Duration::from_millis(200));
    assert_eq!(undone.tokens, initial_tokens);
    assert_eq!(engine.current_theme(), initial_tokens);
    assert_eq!(kwin_backend.reconfigure_count(), 2);

    match hud_rx.recv().await.unwrap() {
        HudEvent::ThemeUpdated(t) => assert_eq!(t, initial_tokens),
        other => panic!("expected HudEvent::ThemeUpdated after undo, got {other:?}"),
    }
}

#[tokio::test]
async fn app_hub_winboat_8gb_gate_waydroid_binder_and_creator_auto_yield() {
    let hw_probe = Arc::new(StaticHardwareProbe::laptop_8gb());
    let exec = Arc::new(InMemoryAppExecutorBackend::default());
    let kwin_backend = Arc::new(InMemoryKWinBackend::with_default_desktop());
    let kwin = KWinManager::new(kwin_backend.clone());
    let (hud_tx, mut hud_rx) = broadcast::channel(16);
    let hub = AppHubManager::new(hw_probe.clone(), exec.clone(), kwin.clone(), Some(hud_tx));

    // 1. WinBoat MUST be rejected on simulated 8 GB RAM with Indonesian explanation + LibreOffice/OnlyOffice/Word Web!
    let err = hub
        .handle_request("install", "microsoft-word", "winboat", None)
        .await
        .unwrap_err();
    match err {
        AppHubError::HardwareLimit {
            voice_explanation,
            alternatives,
            ..
        } => {
            assert!(voice_explanation.contains("16 GB"));
            assert!(voice_explanation.contains("LibreOffice"));
            assert!(alternatives.iter().any(|a| a.label.contains("LibreOffice")));
            assert!(alternatives.iter().any(|a| a.label.contains("OnlyOffice")));
            assert!(alternatives.iter().any(|a| a.label.contains("Word Web")));
        }
        other => panic!("expected HardwareLimit for WinBoat on 8 GB RAM, got {other:?}"),
    }

    // 2. WinBoat MUST ALSO be rejected on 16 GB RAM when /dev/kvm is unavailable.
    let mut no_kvm = StaticHardwareProbe::standard_16gb_kvm().snapshot();
    no_kvm.has_kvm = false;
    hw_probe.update(no_kvm);
    let kvm_err = hub
        .handle_request("install", "microsoft-word", "winboat", None)
        .await
        .unwrap_err();
    assert!(matches!(kvm_err, AppHubError::HardwareLimit { .. }));

    // 3. WinBoat SUCCEEDS on 16 GB RAM + KVM!
    hw_probe.update(StaticHardwareProbe::standard_16gb_kvm().snapshot());
    let ok_wb = hub
        .handle_request("install", "microsoft-word", "winboat", None)
        .await
        .unwrap();
    assert!(ok_wb.installed);

    // 4. Waydroid requires binder_linux (linux-zen).
    let mut no_binder = StaticHardwareProbe::standard_16gb_kvm().snapshot();
    no_binder.has_binder_linux = false;
    hw_probe.update(no_binder);
    let wd_err = hub
        .handle_request("install", "com.whatsapp", "waydroid", None)
        .await
        .unwrap_err();
    assert!(matches!(wd_err, AppHubError::HardwareLimit { .. }));

    hw_probe.update(StaticHardwareProbe::standard_16gb_kvm().snapshot());
    let ok_wd = hub
        .handle_request("install", "com.whatsapp", "waydroid", None)
        .await
        .unwrap();
    assert!(ok_wd.installed);

    // 5. Pacman enforces Ring 3 physical_nonce; Flatpak/Steam+Proton/Bottles work smoothly.
    let pac_err = hub
        .handle_request("install", "blender", "pacman", None)
        .await
        .unwrap_err();
    assert!(matches!(pac_err, AppHubError::Ring3NonceRequired));

    let ok_pac = hub
        .handle_request("install", "blender", "pacman", Some("signed-nonce"))
        .await
        .unwrap();
    assert!(ok_pac.executed_command.contains("priv.sock:pacman"));

    let ok_steam = hub
        .handle_request("launch", "1091500", "proton", None)
        .await
        .unwrap();
    assert!(ok_steam.executed_command.contains("gamemoderun"));

    // 6. Creator Auto-Yield triggers on Blender & DaVinci Resolve, turning KWin blur OFF & releasing VRAM!
    let blender_yield = hub
        .evaluate_creator_auto_yield(Some("org.blender.Blender"))
        .await;
    assert!(blender_yield.active);
    assert_eq!(blender_yield.matched_app.as_deref(), Some("blender"));
    assert!(blender_yield.release_ai_vram);
    assert!(blender_yield.disable_kwin_blur);
    assert!(!kwin.handle_action("list", None, None).await.unwrap().blur_enabled);
    assert!(matches!(
        hud_rx.recv().await.unwrap(),
        HudEvent::AiModeChanged { .. }
    ));

    let resolve_yield = hub
        .evaluate_creator_auto_yield(Some("DaVinci Resolve"))
        .await;
    assert!(resolve_yield.active);
    assert_eq!(resolve_yield.matched_app.as_deref(), Some("resolve"));

    // Switching back to a normal app restores KWin blur cleanly.
    let restored = hub.evaluate_creator_auto_yield(Some("firefox")).await;
    assert!(!restored.active);
    assert!(kwin.handle_action("list", None, None).await.unwrap().blur_enabled);
}

// ---------------------------------------------------------------------------
// End-to-End Async IPC Server Test (`core.sock` + `lirai-hud` subscription)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ipc_server_dispatches_tier_1_2_3_requests_and_streams_hud_events() {
    let dir = tempdir().unwrap();
    let sockets = SocketPaths::for_temp_dir(dir.path());
    let hw_8gb = HardwareSnapshot {
        total_ram_mb: 8_192,
        available_ram_mb: 5_000,
        cpu_cores: 8,
        cpu_model: "Test CPU".to_string(),
        gpu_name: None,
        gpu_vram_mb: 0,
        free_disk_mb: 50_000,
        has_kvm: true,
        has_binder_linux: true,
        recommended_profile: HardwareProfile::Lite,
    };
    let daemon = Arc::new(CoreDaemon::for_testing(dir.path(), hw_8gb));
    let listener = IpcListener::bind(&sockets.core).await.unwrap();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let server_task = tokio::spawn(run_core_server(listener, Arc::clone(&daemon), shutdown_rx));

    // Connect a simulated lirai-hud subscriber first.
    let mut hud_client = IpcStream::connect(&sockets.core).await.unwrap();
    hud_client
        .send(&json!({
            "event": "hud_subscribe",
            "data": { "client": "lirai-hud", "version": "2.1.0" }
        }))
        .await
        .unwrap();
    let initial_theme_evt: HudEvent = hud_client.recv().await.unwrap();
    assert!(matches!(initial_theme_evt, HudEvent::ThemeUpdated(_)));

    // Connect a simulated lirai-brain ToolRequest client.
    let mut brain_client = IpcStream::connect(&sockets.core).await.unwrap();

    // 1. Tier 1 ThemeSet -> broadcasts HudEvent::ThemeUpdated to lirai-hud.
    let theme_req = ToolRequest {
        session_id: "sess-ipc-1".to_string(),
        step_index: 1,
        control_tier: 1,
        taint: TaintContext::clean(),
        physical_nonce: None,
        call: ToolCall::ThemeSet {
            tokens: json!({"preset": "emerald"}),
        },
    };
    let theme_resp: ToolResponse = brain_client.request(&theme_req).await.unwrap();
    assert_eq!(theme_resp.status, ToolStatus::Ok);
    let live_theme_evt: HudEvent = hud_client.recv().await.unwrap();
    match live_theme_evt {
        HudEvent::ThemeUpdated(t) => assert_eq!(t.name, "Lirai Emerald"),
        other => panic!("expected ThemeUpdated on HUD channel, got {other:?}"),
    }

    // 2. Tier 1 AppHub WinBoat on 8 GB -> DeniedHardwareLimit with LibreOffice/OnlyOffice suggestions!
    let wb_req = ToolRequest {
        session_id: "sess-ipc-1".to_string(),
        step_index: 2,
        control_tier: 1,
        taint: TaintContext::clean(),
        physical_nonce: None,
        call: ToolCall::AppHub {
            action: "install".to_string(),
            app_id: "ms-word".to_string(),
            bridge: "winboat".to_string(),
        },
    };
    let wb_resp: ToolResponse = brain_client.request(&wb_req).await.unwrap();
    assert_eq!(wb_resp.status, ToolStatus::DeniedHardwareLimit);
    assert!(wb_resp.result["alternatives"].as_array().unwrap().len() >= 3);

    // 3. Tier 2 UiReadTree -> Ok, < 1500 tokens.
    let ui_req = ToolRequest {
        session_id: "sess-ipc-1".to_string(),
        step_index: 3,
        control_tier: 2,
        taint: TaintContext::clean(),
        physical_nonce: None,
        call: ToolCall::UiReadTree { max_nodes: 50 },
    };
    let ui_resp: ToolResponse = brain_client.request(&ui_req).await.unwrap();
    assert_eq!(ui_resp.status, ToolStatus::Ok);
    assert!(ui_resp.result["estimated_tokens"].as_u64().unwrap() < 1500);

    // 4. Tier 3 VisionFind with < 0.65 confidence -> NeedHumanClarification + HUD highlight!
    let vis_req = ToolRequest {
        session_id: "sess-ipc-1".to_string(),
        step_index: 4,
        control_tier: 3,
        taint: TaintContext::clean(),
        physical_nonce: None,
        call: ToolCall::VisionFind {
            description: "Ambiguous Render Node".to_string(),
        },
    };
    let vis_resp: ToolResponse = brain_client.request(&vis_req).await.unwrap();
    assert_eq!(vis_resp.status, ToolStatus::NeedHumanClarification);
    assert!(vis_resp.clarification.is_some());
    let clar_evt: HudEvent = hud_client.recv().await.unwrap();
    assert!(matches!(
        clar_evt,
        HudEvent::VisualClarificationRequested(_)
    ));

    // 5. Tier 3 MouseMoveClick -> Ok.
    let click_req = ToolRequest {
        session_id: "sess-ipc-1".to_string(),
        step_index: 5,
        control_tier: 3,
        taint: TaintContext::clean(),
        physical_nonce: None,
        call: ToolCall::MouseMoveClick {
            x: 890,
            y: 138,
            button: "left".to_string(),
            double: false,
        },
    };
    let click_resp: ToolResponse = brain_client.request(&click_req).await.unwrap();
    assert_eq!(click_resp.status, ToolStatus::Ok);

    // Shutdown cleanly.
    let _ = shutdown_tx.send(true);
    drop(brain_client);
    drop(hud_client);
    server_task.await.unwrap().unwrap();
}
