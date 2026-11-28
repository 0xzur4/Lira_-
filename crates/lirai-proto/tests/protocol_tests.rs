use std::path::Path;

use lirai_proto::{
    wcag_contrast_ratio, AiModeState, BtrfsSnapshotManifest, HardwareCompatBadge, HardwareProfile,
    HardwareSnapshot, HudEvent, HumanYieldSignal, LiveActionStep, LiveActionStepStatus,
    PhysicalNonce, PrivilegedRequest, PrivilegedResponse, Ring3PermissionPrompt, RingLevel,
    SecLabMode, SecLabScope, SecurityEvent, SecuritySeverity, SessionControlAction, SocketPaths,
    TaintContext, ThemeTokens, ToolCall, ToolRequest, ToolResponse, ToolStatus,
    VisualClarification, VoiceEvent, YieldTrigger, DEFAULT_NONCE_TTL_MS, DEFAULT_PRIVILEGED_SOCKET,
};
use serde_json::{json, Value};

#[test]
fn tool_call_all_18_variants_exact_serde_roundtrip() {
    let variants: Vec<(&str, ToolCall)> = vec![
        (
            "WmAction",
            ToolCall::WmAction {
                action: "tile".into(),
                target_window: Some("firefox".into()),
                layout: Some("left_half".into()),
            },
        ),
        (
            "SysControl",
            ToolCall::SysControl {
                subsystem: "audio_volume".into(),
                value: json!({ "percent": 65, "muted": false }),
            },
        ),
        (
            "FsSemanticSearch",
            ToolCall::FsSemanticSearch {
                query: "laporan keuangan Q3".into(),
                limit: 10,
            },
        ),
        (
            "FsOrganize",
            ToolCall::FsOrganize {
                op: "move".into(),
                src: "/home/user/Downloads/a.pdf".into(),
                dst: Some("/home/user/Documents/a.pdf".into()),
            },
        ),
        (
            "ThemeSet",
            ToolCall::ThemeSet {
                tokens: serde_json::to_value(ThemeTokens::default_midnight()).unwrap(),
            },
        ),
        ("ThemeUndo", ToolCall::ThemeUndo),
        (
            "AppHub",
            ToolCall::AppHub {
                action: "install".into(),
                app_id: "org.libreoffice.LibreOffice".into(),
                bridge: "flatpak".into(),
            },
        ),
        (
            "OsUndoSession",
            ToolCall::OsUndoSession {
                session_id: "sess-42".into(),
            },
        ),
        (
            "SecLabControl",
            ToolCall::SecLabControl {
                action: "start".into(),
                mode: "seclab_standard".into(),
                scope_path: Some("/etc/lirai/seclab_scope.json".into()),
            },
        ),
        ("UiReadTree", ToolCall::UiReadTree { max_nodes: 256 }),
        (
            "UiActNode",
            ToolCall::UiActNode {
                node_id: 17,
                action: "click".into(),
                text: Some("Export PDF".into()),
            },
        ),
        (
            "VisionFind",
            ToolCall::VisionFind {
                description: "tombol Export PDF di kanan atas".into(),
            },
        ),
        (
            "MouseMoveClick",
            ToolCall::MouseMoveClick {
                x: 1240,
                y: 88,
                button: "left".into(),
                double: false,
            },
        ),
        (
            "MouseDrag",
            ToolCall::MouseDrag {
                from_x: 100,
                from_y: 200,
                to_x: 500,
                to_y: 450,
            },
        ),
        ("MouseScroll", ToolCall::MouseScroll { delta_y: -120 }),
        (
            "KeyTypeOrCombo",
            ToolCall::KeyTypeOrCombo {
                text: None,
                keys: Some(vec!["Ctrl".into(), "S".into()]),
            },
        ),
        (
            "FsPermanentDelete",
            ToolCall::FsPermanentDelete {
                paths: vec!["/home/user/tmp/old.iso".into()],
            },
        ),
        (
            "SysExecPrivileged",
            ToolCall::SysExecPrivileged {
                command: "pacman".into(),
                args: vec!["-S".into(), "--noconfirm".into(), "blender".into()],
            },
        ),
    ];

    assert_eq!(variants.len(), 18, "Section 4.2 specifies exactly 18 ToolCall variants");

    for (expected_tag, call) in variants {
        assert_eq!(call.tool_name(), expected_tag);

        let serialized = serde_json::to_string(&call).unwrap();
        let raw: Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(
            raw.get("tool").and_then(Value::as_str),
            Some(expected_tag),
            "expected #[serde(tag = \"tool\", content = \"args\")] tag for {expected_tag}"
        );

        if expected_tag == "ThemeUndo" {
            assert!(raw.get("args").is_none());
        } else {
            assert!(
                raw.get("args").is_some(),
                "expected \"args\" object for struct variant {expected_tag}"
            );
        }

        let decoded: ToolCall = serde_json::from_str(&serialized).unwrap();
        assert_eq!(decoded, call);

        let req = ToolRequest {
            session_id: "sess-100".into(),
            step_index: 1,
            control_tier: call.default_control_tier(),
            taint: TaintContext::clean(),
            physical_nonce: None,
            call: call.clone(),
        };
        let req_json = serde_json::to_string(&req).unwrap();
        let req_back: ToolRequest = serde_json::from_str(&req_json).unwrap();
        assert_eq!(req_back, req);
    }
}

#[test]
fn ring_level_classification_and_tool_response() {
    assert_eq!(RingLevel::Ring1ReadOnly.as_u8(), 1);
    assert_eq!(RingLevel::Ring2MutatingSafe.as_u8(), 2);
    assert_eq!(RingLevel::Ring3PrivilegedCrit.as_u8(), 3);
    assert!(!RingLevel::Ring1ReadOnly.requires_btrfs_snapshot());
    assert!(RingLevel::Ring2MutatingSafe.requires_btrfs_snapshot());
    assert!(RingLevel::Ring3PrivilegedCrit.requires_physical_nonce());

    assert_eq!(
        ToolCall::UiReadTree { max_nodes: 128 }.required_ring(),
        RingLevel::Ring1ReadOnly
    );
    assert_eq!(
        ToolCall::FsOrganize {
            op: "rename".into(),
            src: "/home/u/a".into(),
            dst: Some("/home/u/b".into()),
        }
        .required_ring(),
        RingLevel::Ring2MutatingSafe
    );
    assert_eq!(
        ToolCall::FsPermanentDelete {
            paths: vec!["/tmp/x".into()]
        }
        .required_ring(),
        RingLevel::Ring3PrivilegedCrit
    );
    assert_eq!(
        ToolCall::SecLabControl {
            action: "start".into(),
            mode: "seclab_netaudit".into(),
            scope_path: None,
        }
        .required_ring(),
        RingLevel::Ring3PrivilegedCrit
    );

    let resp = ToolResponse {
        session_id: "sess-42".into(),
        step_index: 3,
        status: ToolStatus::NeedHumanClarification,
        ring_level: RingLevel::Ring2MutatingSafe,
        latency_ms: 48,
        result: json!({ "confidence": 0.52 }),
        error_message: None,
        clarification: Some(VisualClarification {
            x: 640,
            y: 300,
            width: 140,
            height: 44,
            confidence: 0.52,
            question: "Apakah tombol ini yang ingin Anda klik?".into(),
        }),
    };
    let encoded = serde_json::to_string(&resp).unwrap();
    let decoded: ToolResponse = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, resp);
}

#[test]
fn theme_tokens_wcag_aa_validation() {
    let bw = wcag_contrast_ratio("#FFFFFF", "#000000").unwrap();
    assert!((bw - 21.0).abs() < 0.01);

    let midnight = ThemeTokens::default_midnight();
    assert!(midnight.wcag_aa_compliant);
    assert!(midnight.is_wcag_aa_valid());
    assert!(midnight.wcag_min_ratio >= 4.5);
    assert!(midnight.wcag_primary_ratio >= 10.0);

    let mut bad_theme = midnight.clone();
    bad_theme.text_primary = "#1A1E2B".into();
    assert!(!bad_theme.recompute_wcag());
    assert!(!bad_theme.wcag_aa_compliant);
    assert!(!bad_theme.is_wcag_aa_valid());

    let serialized = serde_json::to_string(&midnight).unwrap();
    let decoded: ThemeTokens = serde_json::from_str(&serialized).unwrap();
    assert_eq!(decoded, midnight);
}

#[test]
fn voice_events_human_yield_and_hud_events_roundtrip() {
    let voice_events = vec![
        VoiceEvent::Wake {
            keyword: "Hey Lirai".into(),
            confidence: 0.96,
            timestamp_ms: 1_700_000_000_000,
        },
        VoiceEvent::Interrupt {
            reason: "user_speech_detected".into(),
            barge_in_latency_ms: 18,
            timestamp_ms: 1_700_000_001_000,
        },
        VoiceEvent::SttPartial {
            session_id: "sess-1".into(),
            text: "Ubah tema".into(),
            language: "id-ID".into(),
            audio_level: 0.72,
        },
        VoiceEvent::SttFinal {
            session_id: "sess-1".into(),
            text: "Ubah tema senja".into(),
            language: "id-ID".into(),
            duration_ms: 820,
        },
        VoiceEvent::SpeakChunk {
            session_id: "sess-1".into(),
            chunk_index: 0,
            text: "Siap, tema senja sedang diterapkan.".into(),
            language: "id-ID".into(),
            is_final: true,
        },
        VoiceEvent::AudioFiller {
            session_id: "sess-1".into(),
            phrase: "Sebentar, saya analisis dulu...".into(),
            language: "id-ID".into(),
            latency_budget_ms: 150,
        },
        VoiceEvent::MicHotplug {
            device_name: "USB Condenser Mic".into(),
            connected: false,
            fallback_to_text: true,
        },
    ];

    for ev in &voice_events {
        let s = serde_json::to_string(ev).unwrap();
        let back: VoiceEvent = serde_json::from_str(&s).unwrap();
        assert_eq!(&back, ev);
    }

    let yield_sig = HumanYieldSignal::active(YieldTrigger::PhysicalMouseMove, 1_700_000_002_000);
    let y_json = serde_json::to_string(&yield_sig).unwrap();
    assert_eq!(serde_json::from_str::<HumanYieldSignal>(&y_json).unwrap(), yield_sig);

    let secret = b"lirai-privileged-test-hmac-secret";
    let nonce = PhysicalNonce::issue(
        "req-9",
        "sess-42",
        "9f8e7d6c5b4a",
        10_000,
        DEFAULT_NONCE_TTL_MS,
        secret,
    );
    assert!(nonce.verify(secret, 10_000));
    assert!(nonce.verify(secret, 40_000));
    assert!(!nonce.verify(secret, 40_001), "nonce must expire after 30s TTL");
    assert!(!nonce.verify(b"wrong-secret", 15_000));

    let mut tampered = nonce.clone();
    tampered.session_id = "sess-evil".into();
    assert!(!tampered.verify(secret, 15_000));

    let hud_events = vec![
        HudEvent::AiModeChanged {
            state: AiModeState::DisabledPureOs,
            active_model: None,
        },
        HudEvent::SecurityProfileChanged {
            mode: SecLabMode::SecLabStandard,
        },
        HudEvent::RamTelemetry {
            used_mb: 410,
            total_mb: 8192,
        },
        HudEvent::VoiceUpdate(voice_events[0].clone()),
        HudEvent::ActionStepUpdated(LiveActionStep {
            session_id: "sess-42".into(),
            step_index: 0,
            control_tier: 1,
            ring_level: RingLevel::Ring2MutatingSafe,
            tool_name: "ThemeSet".into(),
            label: "Tier 1: Tema Senja (WCAG 7.4:1)".into(),
            status: LiveActionStepStatus::Completed,
            latency_ms: Some(110),
        }),
        HudEvent::ThemeUpdated(ThemeTokens::default_midnight()),
        HudEvent::CursorAuraUpdate {
            active: true,
            x: 960,
            y: 540,
            label: Some("Klik Export PDF".into()),
        },
        HudEvent::Ring3PromptRequested(Ring3PermissionPrompt {
            request_id: "req-9".into(),
            session_id: "sess-42".into(),
            title: "Konfirmasi Hapus Permanen".into(),
            description: "Hapus 1 berkas secara permanen".into(),
            tool_call: ToolCall::FsPermanentDelete {
                paths: vec!["/home/user/tmp/old.iso".into()],
            },
            affected_paths: vec!["/home/user/tmp/old.iso".into()],
            taint: TaintContext::tainted(vec!["web:https://example.invalid".into()]),
            ttl_seconds: 30,
            issued_at_ms: 10_000,
        }),
        HudEvent::Ring3PromptResolved {
            request_id: "req-9".into(),
            approved: true,
            physical_nonce: Some(nonce),
        },
        HudEvent::SentinelAlert(SecurityEvent {
            id: "sec-1".into(),
            severity: SecuritySeverity::High,
            source: "taint.rs".into(),
            description: "Blocked ~/.ssh read during tainted session".into(),
            action_taken: "denied_taint".into(),
            created_at: "2026-11-27T06:00:00Z".into(),
        }),
        HudEvent::HumanYield(yield_sig),
        HudEvent::SessionControl {
            session_id: "sess-42".into(),
            action: SessionControlAction::HumanTakeover,
        },
    ];

    for ev in &hud_events {
        let s = serde_json::to_string(ev).unwrap();
        let back: HudEvent = serde_json::from_str(&s).unwrap();
        assert_eq!(&back, ev);
    }
}

#[test]
fn hardware_profiles_badges_and_security_wire_contracts() {
    assert_eq!(HardwareProfile::from_specs(8_192, 0), HardwareProfile::Lite);
    assert!(!HardwareProfile::Lite.allows_speculative_draft());
    assert_eq!(HardwareProfile::from_specs(16_384, 6_144), HardwareProfile::Standard);
    assert!(HardwareProfile::Standard.allows_speculative_draft());
    assert_eq!(
        HardwareProfile::from_specs(32_768, 24_576),
        HardwareProfile::Workstation
    );

    assert_eq!(
        HardwareCompatBadge::evaluate(2_500, 8_192, 0),
        HardwareCompatBadge::Smooth
    );
    assert_eq!(
        HardwareCompatBadge::evaluate(9_500, 8_192, 0),
        HardwareCompatBadge::TooHeavy
    );
    assert_eq!(
        HardwareCompatBadge::evaluate(9_500, 16_384, 6_144),
        HardwareCompatBadge::MmapStreaming
    );

    let lite_hw = HardwareSnapshot {
        total_ram_mb: 8_192,
        available_ram_mb: 5_200,
        cpu_cores: 8,
        cpu_model: "Ryzen 5 5500U".into(),
        gpu_name: None,
        gpu_vram_mb: 0,
        free_disk_mb: 120_000,
        has_kvm: true,
        has_binder_linux: true,
        recommended_profile: HardwareProfile::Lite,
    };
    assert!(!lite_hw.supports_winboat());
    assert!(lite_hw.supports_waydroid());

    // Exact SQLite/HUD wire strings for SecLabMode
    assert_eq!(serde_json::to_string(&SecLabMode::Daily).unwrap(), "\"daily\"");
    assert_eq!(
        serde_json::to_string(&SecLabMode::SecLabStandard).unwrap(),
        "\"seclab_standard\""
    );
    assert_eq!(
        serde_json::to_string(&SecLabMode::SecLabNetAudit).unwrap(),
        "\"seclab_netaudit\""
    );
    assert!(SecLabMode::SecLabNetAudit.requires_ring3_confirmation());
    assert!(!SecLabMode::SecLabStandard.requires_ring3_confirmation());

    let manifest = BtrfsSnapshotManifest {
        id: "tx_42".into(),
        session_id: "sess-42".into(),
        subvolume_source: "@home".into(),
        snapshot_path: "/.lirai_snapshots/tx_42".into(),
        created_paths: vec!["/home/user/new.txt".into()],
        modified_paths: vec!["/home/user/doc.md".into()],
        created_at: "2026-11-27T06:00:00Z".into(),
        is_reverted: false,
        read_only: true,
    };

    let priv_req = PrivilegedRequest::SecLabSwitchMode {
        mode: SecLabMode::SecLabStandard,
        scope: Some(SecLabScope::default()),
        physical_nonce: None,
    };
    let priv_req_s = serde_json::to_string(&priv_req).unwrap();
    assert_eq!(
        serde_json::from_str::<PrivilegedRequest>(&priv_req_s).unwrap(),
        priv_req
    );

    let priv_resp = PrivilegedResponse::SnapshotCreated(manifest);
    let priv_resp_s = serde_json::to_string(&priv_resp).unwrap();
    assert_eq!(
        serde_json::from_str::<PrivilegedResponse>(&priv_resp_s).unwrap(),
        priv_resp
    );
}

#[test]
fn socket_paths_resolution_matches_privilege_separation() {
    let resolved = SocketPaths::from_env_values(Some("/run/user/1000"), None);
    assert_eq!(resolved.privileged, Path::new(DEFAULT_PRIVILEGED_SOCKET));
    assert_eq!(resolved.core, Path::new("/run/user/1000/lirai/core.sock"));
    assert_eq!(resolved.voice, Path::new("/run/user/1000/lirai/voice.sock"));
    assert_eq!(resolved.brain, Path::new("/run/user/1000/lirai/brain.sock"));

    let overridden =
        SocketPaths::from_env_values(Some("/tmp/xdg"), Some("/tmp/custom-priv.sock"));
    assert_eq!(overridden.privileged, Path::new("/tmp/custom-priv.sock"));
    assert_eq!(overridden.core, Path::new("/tmp/xdg/lirai/core.sock"));

    let fallback = SocketPaths::from_env_values(None, None);
    assert_eq!(fallback.privileged, Path::new(DEFAULT_PRIVILEGED_SOCKET));
    assert!(fallback.brain.ends_with(Path::new("lirai/brain.sock")));
}
