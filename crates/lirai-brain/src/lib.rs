//! `lirai-brain` — Cognitive Daemon & Adaptive Orchestrator for **Lirai OS v2.1** (Step 7).
//!
//! Exposes all 10 core subsystems plus [`BrainServer`], the cross-platform async IPC daemon
//! bound on `$XDG_RUNTIME_DIR/lirai/brain.sock` (`SocketPaths::resolve().brain`).

pub mod cognitive_loader;
pub mod db;
pub mod grammar;
pub mod indexer;
pub mod model_manager;
pub mod orchestrator;
pub mod profiler;
pub mod reflex_slm;
pub mod strategy_router;
pub mod vram_manager;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lirai_proto::{AiModeState, HudEvent, IpcError, IpcListener, IpcStream, TaintContext};
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::cognitive_loader::{CognitiveConfig, CognitiveLoader};
use crate::db::StateDb;
use crate::indexer::{OnnxEmbeddingAdapter, SemanticIndexer};
use crate::model_manager::{
    CatalogSearchFilter, FirstBootChoice, ModelManager, ServiceController, SystemdUserController,
};
use crate::orchestrator::Orchestrator;
use crate::profiler::{default_models_dir, HardwareProfiler};
use crate::strategy_router::StrategyRouter;
use crate::vram_manager::{ProcessLauncher, RealProcessLauncher, VramManager};

/// Shared runtime state held by [`BrainServer`] across all concurrent IPC client connections.
pub struct BrainRuntime {
    pub db: StateDb,
    pub cognitive: CognitiveLoader,
    pub profiler: HardwareProfiler,
    pub model_manager: ModelManager,
    pub vram_manager: VramManager,
    pub router: Arc<StrategyRouter>,
    pub indexer: SemanticIndexer,
    pub orchestrator: Option<Arc<Orchestrator>>,
}

impl BrainRuntime {
    /// Constructs a production [`BrainRuntime`] using explicit paths & pluggable controllers.
    pub fn build(
        db: StateDb,
        cognitive: CognitiveLoader,
        profiler: HardwareProfiler,
        models_dir: PathBuf,
        service_ctrl: Arc<dyn ServiceController>,
        process_launcher: Arc<dyn ProcessLauncher>,
        orchestrator: Option<Arc<Orchestrator>>,
    ) -> Self {
        let profile = profiler.recommended_profile();
        let model_manager = ModelManager::new(
            db.clone(),
            profiler.clone(),
            models_dir.clone(),
            service_ctrl,
        );
        let vram_manager = VramManager::new(profile, models_dir.clone(), process_launcher);
        let router = Arc::new(StrategyRouter::new());
        let embedder = Arc::new(OnnxEmbeddingAdapter::for_profile(profile, &models_dir));
        let indexer = SemanticIndexer::new(db.clone(), embedder);

        Self {
            db,
            cognitive,
            profiler,
            model_manager,
            vram_manager,
            router,
            indexer,
            orchestrator,
        }
    }

    /// Builds a default production runtime resolving standard Lirai OS directories.
    pub fn build_default() -> anyhow::Result<Self> {
        let db = StateDb::open_default()?;
        let cognitive_cfg = CognitiveConfig::default();
        let cognitive = match CognitiveLoader::load(cognitive_cfg.clone()) {
            Ok(loader) => loader,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "falling back to local workspace system-cognition policy template"
                );
                let fallback_cfg = CognitiveConfig {
                    system_policy_path: PathBuf::from("system-cognition/etc/AGENT_SYSTEM.md"),
                    user_cognition_dir: PathBuf::from("system-cognition/default-home"),
                    strict_immutable_check: false,
                    max_active_skills: cognitive_cfg.max_active_skills,
                };
                CognitiveLoader::load(fallback_cfg)?
            }
        };

        let profiler = HardwareProfiler::scan_system();
        let models_dir = default_models_dir();
        let service_ctrl = Arc::new(SystemdUserController::new(db.is_ai_enabled()?));
        let launcher = Arc::new(RealProcessLauncher::default());
        Ok(Self::build(
            db,
            cognitive,
            profiler,
            models_dir,
            service_ctrl,
            launcher,
            None,
        ))
    }

    /// Dispatches one JSON IPC frame (supporting Studio UI `{"op": ...}` and HUD `{"event": ...}`).
    pub async fn handle_frame(&self, frame: Value) -> Value {
        if let Some(op) = frame.get("op").and_then(|v| v.as_str()) {
            return self.handle_op(op, &frame).await;
        }
        if let Some(event) = frame.get("event").and_then(|v| v.as_str()) {
            return self.handle_event(event, &frame).await;
        }
        json!({
            "ok": false,
            "error": "Unrecognized brain IPC frame (expected 'op' or 'event')"
        })
    }

    async fn handle_op(&self, op: &str, frame: &Value) -> Value {
        match op {
            "ping" => json!({
                "ok": true,
                "daemon": "lirai-brain",
                "ai_enabled": self.db.is_ai_enabled().unwrap_or(true),
            }),

            "hardware_profile" => json!({
                "ok": true,
                "snapshot": self.profiler.snapshot(),
                "recommended_pack": self.profiler.recommended_pack(),
            }),

            "get_ai_mode" => {
                let ai_enabled = self.model_manager.is_ai_enabled().unwrap_or(true);
                let state = self
                    .model_manager
                    .ai_mode_state()
                    .unwrap_or(AiModeState::Enabled);
                let active_model = self.model_manager.active_model_id().ok().flatten();
                json!({
                    "ok": true,
                    "ai_enabled": ai_enabled,
                    "state": state,
                    "active_model_id": active_model,
                    "vram": self.vram_manager.status().ok(),
                })
            }

            "brain:toggle_ai" => {
                let enabled = frame
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                if !enabled {
                    let _ = self.vram_manager.disable_for_pure_os();
                }
                match self.model_manager.toggle_ai(enabled) {
                    Ok(state) => json!({
                        "ok": true,
                        "ai_enabled": enabled,
                        "state": state,
                    }),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                }
            }

            "first_boot_choice" => {
                let choice_val = frame.get("choice_payload").cloned().unwrap_or_else(|| frame.clone());
                match serde_json::from_value::<FirstBootChoice>(choice_val) {
                    Ok(choice) => match self.model_manager.apply_first_boot_choice(choice) {
                        Ok(outcome) => {
                            if !outcome.ai_enabled {
                                let _ = self.vram_manager.disable_for_pure_os();
                            }
                            json!({ "ok": true, "outcome": outcome })
                        }
                        Err(e) => json!({ "ok": false, "error": e.to_string() }),
                    },
                    Err(e) => json!({ "ok": false, "error": format!("Invalid first_boot_choice: {e}") }),
                }
            }

            "models:search_hf" => {
                let query = frame.get("query").and_then(|v| v.as_str()).unwrap_or("");
                let filter = frame
                    .get("filter")
                    .and_then(|v| serde_json::from_value::<CatalogSearchFilter>(v.clone()).ok())
                    .unwrap_or_default();
                match self.model_manager.search_catalog(query, &filter) {
                    Ok(models) => json!({ "ok": true, "models": models }),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                }
            }

            "models:import_local" => {
                let path_s = frame.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let expected_sha = frame.get("expected_sha256").and_then(|v| v.as_str());
                match self
                    .model_manager
                    .import_local_gguf(Path::new(path_s), expected_sha, false)
                {
                    Ok(item) => json!({ "ok": true, "model": item }),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                }
            }

            "models:download_action" => {
                let model_id = frame.get("model_id").and_then(|v| v.as_str()).unwrap_or("");
                let action = frame.get("action").and_then(|v| v.as_str()).unwrap_or("");
                let res = match action {
                    "start" => self.model_manager.start_download(model_id),
                    "pause" => self.model_manager.pause_download(model_id),
                    "resume" => self.model_manager.resume_download(model_id),
                    "verify" => self.model_manager.finalize_and_verify_download(model_id, None),
                    _ => {
                        return json!({
                            "ok": false,
                            "error": format!("Unsupported download action '{action}'")
                        });
                    }
                };
                match res {
                    Ok(state) => json!({ "ok": true, "download": state }),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                }
            }

            "reload_cognition" => match self.cognitive.reload_cognition() {
                Ok(snap) => json!({
                    "ok": true,
                    "loaded_at": snap.loaded_at,
                    "skills_count": snap.skills.len(),
                    "agent_system_read_only": snap.agent_system_read_only,
                }),
                Err(e) => json!({ "ok": false, "error": e.to_string() }),
            },

            "list_app_ui_skills" => match self.db.list_app_ui_skills() {
                Ok(skills) => json!({ "ok": true, "skills": skills }),
                Err(e) => json!({ "ok": false, "error": e.to_string() }),
            },

            "save_skill" => {
                let app_class = frame
                    .get("app_class")
                    .and_then(|v| v.as_str())
                    .unwrap_or("desktop");
                let task_signature = frame
                    .get("task_signature")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unnamed_task");
                let steps_json = frame
                    .get("verified_steps_json")
                    .and_then(|v| v.as_str())
                    .unwrap_or("[]");
                match self
                    .db
                    .upsert_app_ui_skill(app_class, task_signature, steps_json)
                {
                    Ok(skill) => json!({ "ok": true, "skill": skill }),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                }
            }

            "semantic_search" => {
                let query = frame.get("query").and_then(|v| v.as_str()).unwrap_or("");
                let limit = frame.get("limit").and_then(|v| v.as_u64()).unwrap_or(5) as u32;
                match self.indexer.search(query, limit) {
                    Ok(hits) => json!({ "ok": true, "hits": hits }),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                }
            }

            "vram_sleep" => match self.vram_manager.enter_sleep() {
                Ok(status) => json!({ "ok": true, "vram": status }),
                Err(e) => json!({ "ok": false, "error": e.to_string() }),
            },

            "creator_yield" => {
                let app = frame.get("app_class").and_then(|v| v.as_str()).unwrap_or("");
                match self.vram_manager.on_active_app_changed(app) {
                    Ok(status) => json!({ "ok": true, "vram": status }),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                }
            }

            other => json!({
                "ok": false,
                "error": format!("Unknown brain op '{other}'")
            }),
        }
    }

    async fn handle_event(&self, event: &str, frame: &Value) -> Value {
        let data = frame.get("data").unwrap_or(frame);
        match event {
            "hud_subscribe" => {
                let state = self
                    .model_manager
                    .ai_mode_state()
                    .unwrap_or(AiModeState::Enabled);
                let active_model = self.model_manager.active_model_id().ok().flatten();
                serde_json::to_value(HudEvent::AiModeChanged {
                    state,
                    active_model,
                })
                .unwrap_or_else(|_| json!({"ok": true}))
            }

            "ai_mode_changed" => {
                let raw_state = data
                    .get("state")
                    .and_then(|v| v.as_str())
                    .unwrap_or("enabled");
                let enabled = raw_state != "disabled_pure_os";
                if !enabled {
                    let _ = self.vram_manager.disable_for_pure_os();
                }
                match self.model_manager.toggle_ai(enabled) {
                    Ok(state) => serde_json::to_value(HudEvent::AiModeChanged {
                        state,
                        active_model: self.model_manager.active_model_id().ok().flatten(),
                    })
                    .unwrap_or_else(|_| json!({"ok": true})),
                    Err(e) => json!({ "ok": false, "error": e.to_string() }),
                }
            }

            "text_intent" | "stt_final" => {
                let text = data.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let input_mode = if event == "stt_final" { "voice" } else { "text" };
                let ai_enabled = self.db.is_ai_enabled().unwrap_or(true);
                if !ai_enabled {
                    return json!({
                        "ok": false,
                        "status": "disabled_pure_os",
                        "message": "AI dimatikan (Pure OS Mode). Klik [Aktifkan AI] untuk menyalakan."
                    });
                }

                if let Some(ref orch) = self.orchestrator {
                    match orch
                        .run_session(text, input_mode, TaintContext::clean(), None, None)
                        .await
                    {
                        Ok(outcome) => json!({ "ok": true, "outcome": outcome }),
                        Err(e) => json!({ "ok": false, "error": e.to_string() }),
                    }
                } else {
                    let route = self
                        .router
                        .route(ai_enabled, text, &TaintContext::clean(), false);
                    json!({ "ok": true, "route": route })
                }
            }

            "session_control" | "human_yield" | "ring3_prompt_resolved"
            | "security_profile_changed" => {
                json!({ "ok": true, "ack_event": event })
            }

            other => json!({
                "ok": false,
                "error": format!("Unsupported brain event '{other}'")
            }),
        }
    }
}

/// Async IPC server listening on `SocketPaths::resolve().brain` (`$XDG_RUNTIME_DIR/lirai/brain.sock`).
pub struct BrainServer {
    listener: IpcListener,
    runtime: Arc<BrainRuntime>,
}

impl BrainServer {
    /// Binds the brain IPC listener at `socket_path`.
    pub async fn bind(
        socket_path: impl AsRef<Path>,
        runtime: Arc<BrainRuntime>,
    ) -> Result<Self, IpcError> {
        let listener = IpcListener::bind(socket_path).await?;
        Ok(Self { listener, runtime })
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        self.listener.path()
    }

    /// Runs the accept loop until `shutdown_rx` signals `true`.
    pub async fn serve(self, mut shutdown_rx: watch::Receiver<bool>) -> Result<(), IpcError> {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                accept_res = self.listener.accept() => {
                    match accept_res {
                        Ok(stream) => {
                            let rt = Arc::clone(&self.runtime);
                            tokio::spawn(async move {
                                handle_client_connection(stream, rt).await;
                            });
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "brain IPC accept error");
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

async fn handle_client_connection(mut stream: IpcStream, runtime: Arc<BrainRuntime>) {
    loop {
        match stream.recv_opt::<Value>().await {
            Ok(Some(req)) => {
                let resp = runtime.handle_frame(req).await;
                if let Err(err) = stream.send(&resp).await {
                    tracing::debug!(error = %err, "failed sending brain IPC reply");
                    break;
                }
            }
            Ok(None) => break,
            Err(err) => {
                tracing::debug!(error = %err, "brain IPC client read error");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vram_manager::MockProcessLauncher;
    use lirai_proto::{HardwareProfile, HardwareSnapshot, SocketPaths};
    use tempfile::tempdir;

    #[tokio::test]
    async fn brain_ipc_server_roundtrip_hardware_toggle_and_cognition_reload() {
        let dir = tempdir().expect("tempdir");
        let sockets = SocketPaths::for_temp_dir(dir.path());
        let db = StateDb::open(dir.path().join("state").join("lirai_state.db")).expect("db");

        let sys_file = dir.path().join("AGENT_SYSTEM.md");
        let user_dir = dir.path().join("brain");
        std::fs::create_dir_all(user_dir.join("skills").join("creative-studio")).unwrap();
        std::fs::write(&sys_file, "# IMMUTABLE\n1. Tier 1 -> 2 -> 3\n").unwrap();
        std::fs::write(user_dir.join("SOUL.md"), "# SOUL\nRingkas.\n").unwrap();

        let cognitive = CognitiveLoader::load(CognitiveConfig {
            system_policy_path: sys_file,
            user_cognition_dir: user_dir,
            strict_immutable_check: false,
            max_active_skills: 2,
        })
        .expect("cognitive");

        let profiler = HardwareProfiler::from_snapshot(HardwareSnapshot {
            total_ram_mb: 8_192,
            available_ram_mb: 6_144,
            cpu_cores: 8,
            cpu_model: "Test Laptop".to_string(),
            gpu_name: None,
            gpu_vram_mb: 0,
            free_disk_mb: 100_000,
            has_kvm: false,
            has_binder_linux: true,
            recommended_profile: HardwareProfile::Lite,
        });

        let runtime = Arc::new(BrainRuntime::build(
            db,
            cognitive,
            profiler,
            dir.path().join("models"),
            Arc::new(SystemdUserController::new(true)),
            Arc::new(MockProcessLauncher::new()),
            None,
        ));

        let server = BrainServer::bind(&sockets.brain, runtime)
            .await
            .expect("bind brain.sock");
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let srv_task = tokio::spawn(async move { server.serve(shutdown_rx).await });

        let mut client = IpcStream::connect(&sockets.brain)
            .await
            .expect("connect brain.sock");

        // 1. Hardware profile query
        let hw: Value = client
            .request(&json!({ "op": "hardware_profile" }))
            .await
            .expect("hw query");
        assert_eq!(hw["ok"], true);
        assert_eq!(hw["recommended_pack"]["profile"], "lite");

        // 2. Toggle AI Off (Pure OS Mode) and confirm text_intent short-circuits
        let off: Value = client
            .request(&json!({ "op": "brain:toggle_ai", "enabled": false }))
            .await
            .expect("toggle off");
        assert_eq!(off["ok"], true);
        assert_eq!(off["state"], "disabled_pure_os");

        let blocked: Value = client
            .request(&json!({
                "event": "text_intent",
                "data": { "text": "Buka LibreOffice" }
            }))
            .await
            .expect("intent while off");
        assert_eq!(blocked["ok"], false);
        assert_eq!(blocked["status"], "disabled_pure_os");

        // 3. Reload cognition
        let rel: Value = client
            .request(&json!({ "op": "reload_cognition" }))
            .await
            .expect("reload");
        assert_eq!(rel["ok"], true);

        let _ = shutdown_tx.send(true);
        let _ = srv_task.await;
    }
}
