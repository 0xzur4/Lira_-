//! Multi-Step Adaptive Orchestrator: **Observe -> Think -> Act -> Verify** (Sections 4.4, 4.6, Step 7).
//!
//! Enforces every Lirai OS safety & adaptability invariant:
//! 1. **Tier 1 -> Tier 2 -> Tier 3 Escalation:** Always starts at the lowest deterministic tier.
//! 2. **`TaintContext` Propagation:** Tracks untrusted sources (`web:`, `pdf:`, `ocr:`, `usb:`)
//!    across every [`ToolRequest`] and persists `is_tainted = 1` in `action_sessions`.
//! 3. **Ring 2 BTRFS RO Snapshot Enforcement:** Automatically acquires a read-only BTRFS snapshot
//!    via `lirai-privileged` BEFORE executing the first Ring 2/3 mutating step in a session.
//! 4. **Ring 3 `physical_nonce` Enforcement:** Halts execution and requests a physical human click
//!    nonce via [`HudEvent::Ring3PromptRequested`] whenever a Ring 3 action lacks a valid nonce.
//! 5. **Co-Driving Clarification (`confidence < 0.65`):** Pauses and highlights candidate area
//!    with [`HudEvent::VisualClarificationRequested`] + voice prompt instead of blind clicking.
//! 6. **3-Retry Visual Hash Loop Guard:** If Tier 3 screen visual hash remains identical across
//!    3 consecutive attempts, immediately stops, turns off Cursor Aura, and hands off to Co-Driving.
//! 7. **Skill Memory (`app_ui_skills`):** Records verified multi-step workflows into SQLite so
//!    repeated cross-app tasks run faster and more reliably.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use lirai_proto::{
    BtrfsSnapshotManifest, HudEvent, LiveActionStep, LiveActionStepStatus, PhysicalNonce,
    Ring3PermissionPrompt, RingLevel, SecLabMode, TaintContext, ToolCall, ToolRequest,
    ToolResponse, ToolStatus, VisualClarification, VoiceEvent,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::mpsc;

use crate::cognitive_loader::{CognitiveError, CognitiveLoader};
use crate::db::{ActionSessionRecord, ActionStepRecord, AppUiSkillRecord, DbError, StateDb};
use crate::grammar::ThinkingMode;
use crate::strategy_router::{now_unix_ms, BrainPath, RouteDecision, StrategyRouter};

/// Minimum Tier 3 visual grounding confidence required for autonomous clicking (Section 4.4 / Step 4).
pub const MIN_AUTONOMOUS_CONFIDENCE: f32 = 0.65;

/// Maximum consecutive identical Tier 3 visual hashes before triggering Co-Driving Loop Guard (Section 4.6).
pub const MAX_IDENTICAL_VISUAL_HASH_RETRIES: u32 = 3;

/// Hard upper bound on loop iterations per orchestrated session to prevent runaway cycles.
pub const DEFAULT_MAX_STEPS_PER_SESSION: u32 = 16;

/// Boxed future helper (avoids needing external `async-trait` crate).
pub type BoxOrchFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Errors returned by [`Orchestrator`].
#[derive(Debug, Error)]
pub enum OrchestratorError {
    #[error("Database error: {0}")]
    Db(#[from] DbError),
    #[error("Cognitive loader error: {0}")]
    Cognitive(#[from] CognitiveError),
    #[error("Observation failed: {0}")]
    Observe(String),
    #[error("Planner failed: {0}")]
    Planner(String),
    #[error("Privileged daemon error: {0}")]
    Privileged(String),
    #[error("Core tool execution error: {0}")]
    Core(String),
}

/// Environment observation gathered at the start of every Observe -> Think -> Act -> Verify cycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopObservation {
    pub active_app_class: String,
    pub active_window_title: String,
    /// Perceptual/content hash of the current screen used by the 3-retry Tier 3 loop guard.
    pub screen_hash: String,
    pub security_profile: SecLabMode,
    /// Optional untrusted data provenance discovered while observing (e.g. `"web:https://..."`).
    pub observed_taint_source: Option<String>,
    /// True if human moved the physical mouse or pressed ESC (`Instant Human Yield`).
    pub human_yielded: bool,
}

/// Output of one Think step inside the orchestrator loop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PlannedAction {
    /// Speak and execute a [`ToolCall`] at the requested tier (1, 2, or 3).
    ExecuteTool {
        speech: String,
        call: ToolCall,
        /// Optional explicit tier override; defaults to `call.default_control_tier()`.
        control_tier: Option<u8>,
        /// Optional human-supplied physical nonce for Ring 3 steps.
        physical_nonce: Option<String>,
    },
    /// Workflow complete — deliver final spoken confirmation to user.
    Finish { speech: String },
}

/// Context passed into [`StepPlanner::plan_next_step`].
#[derive(Debug, Clone)]
pub struct PlanContext {
    pub session_id: String,
    pub user_intent: String,
    pub system_prompt: String,
    pub brain_path: BrainPath,
    pub thinking_mode: ThinkingMode,
    pub step_index: u32,
    pub observation: DesktopObservation,
    pub taint: TaintContext,
    pub prior_steps: Vec<ExecutedStepSummary>,
    pub recalled_skills: Vec<AppUiSkillRecord>,
}

/// Summary of an already-executed step passed back into Think & stored in Skill Memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecutedStepSummary {
    pub step_index: u32,
    pub app_class: String,
    pub control_tier: u8,
    pub tool_name: String,
    pub call: ToolCall,
    pub status: ToolStatus,
    pub result: serde_json::Value,
    pub latency_ms: u64,
}

/// Pluggable Think planner (backed by [`crate::reflex_slm::ReflexSlmEngine`] or deterministic test scripts).
pub trait StepPlanner: Send + Sync {
    fn plan_next_step<'a>(
        &'a self,
        ctx: &'a PlanContext,
    ) -> BoxOrchFuture<'a, Result<PlannedAction, String>>;
}

/// Pluggable desktop observer & Tier 1/2/3 tool executor (`lirai-core` over `core.sock`).
pub trait CoreExecutor: Send + Sync {
    fn observe<'a>(&'a self) -> BoxOrchFuture<'a, Result<DesktopObservation, String>>;
    fn execute_tool<'a>(
        &'a self,
        request: ToolRequest,
    ) -> BoxOrchFuture<'a, Result<ToolResponse, String>>;
}

/// Pluggable privileged security & BTRFS snapshot gateway (`lirai-privileged` over `priv.sock`).
pub trait PrivilegedGateway: Send + Sync {
    fn authorize_tool<'a>(
        &'a self,
        request: &'a ToolRequest,
        signed_nonce: Option<&'a PhysicalNonce>,
    ) -> BoxOrchFuture<'a, Result<(RingLevel, bool), (ToolStatus, String)>>;

    fn create_ro_snapshot<'a>(
        &'a self,
        session_id: &'a str,
        subvolume_source: &'a str,
    ) -> BoxOrchFuture<'a, Result<BtrfsSnapshotManifest, String>>;
}

/// Final outcome of an orchestrated session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SessionOutcome {
    /// Pure OS Mode (`ai_enabled == false`): zero inference, zero tool calls.
    DisabledPureOs,
    /// All steps succeeded and verified cleanly.
    Completed {
        session_id: String,
        final_speech: String,
        steps: Vec<ExecutedStepSummary>,
        snapshot_id: Option<String>,
        saved_skill_id: Option<String>,
        is_tainted: bool,
    },
    /// Paused for Co-Driving human clarification (`confidence < 0.65`).
    PausedForClarification {
        session_id: String,
        clarification: VisualClarification,
        steps: Vec<ExecutedStepSummary>,
    },
    /// Paused by 3-retry identical visual screen hash loop guard (Section 4.6).
    PausedLoopGuard {
        session_id: String,
        consecutive_unchanged: u32,
        screen_hash: String,
        steps: Vec<ExecutedStepSummary>,
    },
    /// Paused awaiting genuine human physical click `physical_nonce` in `lirai-hud` (Ring 3).
    PausedForRing3Approval {
        session_id: String,
        prompt: Ring3PermissionPrompt,
        steps: Vec<ExecutedStepSummary>,
    },
    /// Paused due to `Instant Human Yield` (mouse movement / ESC).
    YieldedToHuman {
        session_id: String,
        steps: Vec<ExecutedStepSummary>,
    },
    /// Denied by security guardrails (Taint / Scope / Policy).
    Denied {
        session_id: String,
        status: ToolStatus,
        reason: String,
        steps: Vec<ExecutedStepSummary>,
    },
}

/// Default local policy gateway mirroring `lirai-privileged` authorization semantics for
/// standalone/test usage when `priv.sock` is mocked or embedded.
#[derive(Debug, Default)]
pub struct LocalPolicyGateway;

impl PrivilegedGateway for LocalPolicyGateway {
    fn authorize_tool<'a>(
        &'a self,
        request: &'a ToolRequest,
        signed_nonce: Option<&'a PhysicalNonce>,
    ) -> BoxOrchFuture<'a, Result<(RingLevel, bool), (ToolStatus, String)>> {
        Box::pin(async move {
            let ring = request.call.required_ring();

            // Taint guard: deny sensitive paths when session is tainted
            if request.taint.is_tainted {
                let args_s = serde_json::to_string(&request.call).unwrap_or_default();
                if args_s.contains(".ssh")
                    || args_s.contains(".gnupg")
                    || args_s.contains("/etc/shadow")
                    || args_s.contains("keyrings")
                {
                    return Err((
                        ToolStatus::DeniedTaint,
                        "Blocked sensitive path access while session is TAINTED".to_string(),
                    ));
                }
            }

            if ring.requires_physical_nonce() {
                let has_nonce = request
                    .physical_nonce
                    .as_deref()
                    .is_some_and(|n| !n.trim().is_empty())
                    || signed_nonce.is_some();
                if !has_nonce {
                    return Err((
                        ToolStatus::DeniedRing3NonceRequired,
                        "Ring 3 critical action requires physical_nonce from lirai-hud".to_string(),
                    ));
                }
            }

            Ok((ring, ring.requires_btrfs_snapshot()))
        })
    }

    fn create_ro_snapshot<'a>(
        &'a self,
        session_id: &'a str,
        subvolume_source: &'a str,
    ) -> BoxOrchFuture<'a, Result<BtrfsSnapshotManifest, String>> {
        Box::pin(async move {
            let snap_id = format!("tx_{}", uuid::Uuid::new_v4().simple());
            Ok(BtrfsSnapshotManifest {
                id: snap_id.clone(),
                session_id: session_id.to_string(),
                subvolume_source: subvolume_source.to_string(),
                snapshot_path: format!("/.lirai_snapshots/{snap_id}"),
                created_paths: Vec::new(),
                modified_paths: Vec::new(),
                created_at: Utc::now().to_rfc3339(),
                is_reverted: false,
                read_only: true,
            })
        })
    }
}

/// Full Observe -> Think -> Act -> Verify adaptive orchestrator.
pub struct Orchestrator {
    db: StateDb,
    cognitive: CognitiveLoader,
    router: Arc<StrategyRouter>,
    planner: Arc<dyn StepPlanner>,
    core: Arc<dyn CoreExecutor>,
    privileged: Arc<dyn PrivilegedGateway>,
    max_steps: u32,
}

impl Orchestrator {
    #[must_use]
    pub fn new(
        db: StateDb,
        cognitive: CognitiveLoader,
        router: Arc<StrategyRouter>,
        planner: Arc<dyn StepPlanner>,
        core: Arc<dyn CoreExecutor>,
        privileged: Arc<dyn PrivilegedGateway>,
    ) -> Self {
        Self {
            db,
            cognitive,
            router,
            planner,
            core,
            privileged,
            max_steps: DEFAULT_MAX_STEPS_PER_SESSION,
        }
    }

    #[must_use]
    pub fn with_max_steps(mut self, max_steps: u32) -> Self {
        self.max_steps = max_steps.max(1);
        self
    }

    /// Runs a complete Observe -> Think -> Act -> Verify session for `user_intent`.
    pub async fn run_session(
        &self,
        user_intent: &str,
        input_mode: &str,
        initial_taint: TaintContext,
        hud_tx: Option<mpsc::Sender<HudEvent>>,
        voice_tx: Option<mpsc::Sender<VoiceEvent>>,
    ) -> Result<SessionOutcome, OrchestratorError> {
        let ai_enabled = self.db.is_ai_enabled()?;
        let route = self.router.route(ai_enabled, user_intent, &initial_taint, false);

        let (brain_path, thinking_mode) = match route {
            RouteDecision::DisabledPureOs { .. } => {
                return Ok(SessionOutcome::DisabledPureOs);
            }
            RouteDecision::Local {
                path,
                thinking_mode,
                ..
            } => (path, thinking_mode),
            RouteDecision::LanOffload { thinking_mode, .. } => {
                (BrainPath::LanOffload, thinking_mode)
            }
            RouteDecision::Cloud { thinking_mode, .. } => (BrainPath::Cloud, thinking_mode),
        };

        let session_id = format!("sess-{}", uuid::Uuid::new_v4().simple());
        let mut taint = initial_taint;

        // Initial observation determines active security profile & app context
        let mut obs = self
            .core
            .observe()
            .await
            .map_err(OrchestratorError::Observe)?;
        if let Some(ref src) = obs.observed_taint_source {
            taint.mark_tainted(src.clone());
        }

        let created_at = Utc::now().to_rfc3339();
        self.db.create_session(&ActionSessionRecord {
            id: session_id.clone(),
            user_intent: user_intent.to_string(),
            input_mode: input_mode.to_string(),
            brain_path: brain_path.as_db_str().to_string(),
            security_profile: obs.security_profile.as_str().to_string(),
            is_tainted: taint.is_tainted,
            snapshot_id: None,
            status: "running".to_string(),
            created_at,
            finished_at: None,
        })?;

        let mut active_snapshot_id: Option<String> = None;
        let mut executed_steps: Vec<ExecutedStepSummary> = Vec::new();
        let mut consecutive_unchanged_visual_hash: u32 = 0;
        let mut touched_apps: Vec<String> = Vec::new();

        for step_index in 0..self.max_steps {
            // ---------------------------------------------------------------
            // 1. OBSERVE
            // ---------------------------------------------------------------
            if step_index > 0 {
                obs = self
                    .core
                    .observe()
                    .await
                    .map_err(OrchestratorError::Observe)?;
                if let Some(ref src) = obs.observed_taint_source {
                    taint.mark_tainted(src.clone());
                }
            }

            if obs.human_yielded {
                self.finish_session(&session_id, "yielded", taint.is_tainted, active_snapshot_id.as_deref())?;
                return Ok(SessionOutcome::YieldedToHuman {
                    session_id,
                    steps: executed_steps,
                });
            }

            if !obs.active_app_class.is_empty() && !touched_apps.contains(&obs.active_app_class) {
                touched_apps.push(obs.active_app_class.clone());
            }

            let assembled = self
                .cognitive
                .build_system_prompt(Some(&obs.active_app_class))?;
            let recalled_skills = self.db.find_app_ui_skills(&obs.active_app_class)?;

            // ---------------------------------------------------------------
            // 2. THINK
            // ---------------------------------------------------------------
            let plan_ctx = PlanContext {
                session_id: session_id.clone(),
                user_intent: user_intent.to_string(),
                system_prompt: assembled.prompt,
                brain_path,
                thinking_mode,
                step_index,
                observation: obs.clone(),
                taint: taint.clone(),
                prior_steps: executed_steps.clone(),
                recalled_skills,
            };

            let planned = self
                .planner
                .plan_next_step(&plan_ctx)
                .await
                .map_err(OrchestratorError::Planner)?;

            let (speech, call, control_tier, physical_nonce) = match planned {
                PlannedAction::Finish { speech } => {
                    if !speech.is_empty() {
                        send_voice(
                            &voice_tx,
                            VoiceEvent::SpeakChunk {
                                session_id: session_id.clone(),
                                chunk_index: step_index,
                                text: speech.clone(),
                                language: "id".to_string(),
                                is_final: true,
                            },
                        )
                        .await;
                    }

                    // Record verified multi-step workflow into Skill Memory (`app_ui_skills`)!
                    let saved_skill_id = self.maybe_save_skill_memory(
                        user_intent,
                        &touched_apps,
                        &executed_steps,
                    )?;

                    self.finish_session(
                        &session_id,
                        "completed",
                        taint.is_tainted,
                        active_snapshot_id.as_deref(),
                    )?;

                    return Ok(SessionOutcome::Completed {
                        session_id,
                        final_speech: speech,
                        steps: executed_steps,
                        snapshot_id: active_snapshot_id,
                        saved_skill_id,
                        is_tainted: taint.is_tainted,
                    });
                }
                PlannedAction::ExecuteTool {
                    speech,
                    call,
                    control_tier,
                    physical_nonce,
                } => {
                    let tier = control_tier.unwrap_or_else(|| call.default_control_tier());
                    (speech, call, tier, physical_nonce)
                }
            };

            if !speech.is_empty() {
                send_voice(
                    &voice_tx,
                    VoiceEvent::SpeakChunk {
                        session_id: session_id.clone(),
                        chunk_index: step_index,
                        text: speech,
                        language: "id".to_string(),
                        is_final: false,
                    },
                )
                .await;
            }

            // ---------------------------------------------------------------
            // 3. ACT (Authorize Ring 1-3 + Taint + Ring 2 RO Snapshot + Execute)
            // ---------------------------------------------------------------
            let tool_name = call.tool_name().to_string();
            let args_json = serde_json::to_string(&call).unwrap_or_else(|_| "{}".to_string());
            let request = ToolRequest {
                session_id: session_id.clone(),
                step_index,
                control_tier,
                taint: taint.clone(),
                physical_nonce,
                call: call.clone(),
            };

            let (ring_level, requires_snapshot) =
                match self.privileged.authorize_tool(&request, None).await {
                    Ok(auth) => auth,
                    Err((ToolStatus::DeniedRing3NonceRequired, reason)) => {
                        let prompt = Ring3PermissionPrompt {
                            request_id: format!("req-{}", uuid::Uuid::new_v4().simple()),
                            session_id: session_id.clone(),
                            title: format!("Konfirmasi Aksi Ring 3: {tool_name}"),
                            description: reason,
                            tool_call: call.clone(),
                            affected_paths: extract_affected_paths(&call),
                            taint: taint.clone(),
                            ttl_seconds: 30,
                            issued_at_ms: now_unix_ms(),
                        };
                        self.record_step(
                            &session_id,
                            step_index,
                            control_tier,
                            &tool_name,
                            RingLevel::Ring3PrivilegedCrit,
                            &args_json,
                            None,
                            "denied_ring3_nonce_required",
                            0,
                        )?;
                        send_hud(&hud_tx, HudEvent::Ring3PromptRequested(prompt.clone())).await;
                        self.finish_session(
                            &session_id,
                            "paused_ring3_approval",
                            taint.is_tainted,
                            active_snapshot_id.as_deref(),
                        )?;
                        return Ok(SessionOutcome::PausedForRing3Approval {
                            session_id,
                            prompt,
                            steps: executed_steps,
                        });
                    }
                    Err((status, reason)) => {
                        self.record_step(
                            &session_id,
                            step_index,
                            control_tier,
                            &tool_name,
                            call.required_ring(),
                            &args_json,
                            None,
                            "denied",
                            0,
                        )?;
                        self.finish_session(
                            &session_id,
                            "denied",
                            taint.is_tainted,
                            active_snapshot_id.as_deref(),
                        )?;
                        return Ok(SessionOutcome::Denied {
                            session_id,
                            status,
                            reason,
                            steps: executed_steps,
                        });
                    }
                };

            // Ring 2/3 mutating safety: MUST obtain RO BTRFS snapshot before first write!
            if requires_snapshot && active_snapshot_id.is_none() {
                let snap_started = Instant::now();
                let manifest = self
                    .privileged
                    .create_ro_snapshot(&session_id, "@home")
                    .await
                    .map_err(OrchestratorError::Privileged)?;
                let snap_ms = snap_started.elapsed().as_millis() as u64;
                self.db.insert_snapshot(&manifest)?;
                active_snapshot_id = Some(manifest.id.clone());
                self.db.update_session_status(
                    &session_id,
                    "running",
                    taint.is_tainted,
                    active_snapshot_id.as_deref(),
                    None,
                )?;
                send_hud(
                    &hud_tx,
                    HudEvent::ActionStepUpdated(LiveActionStep {
                        session_id: session_id.clone(),
                        step_index: 0,
                        control_tier: 1,
                        ring_level: RingLevel::Ring2MutatingSafe,
                        tool_name: "btrfs_ro_snapshot".to_string(),
                        label: format!("BTRFS RO Snapshot {}", manifest.id),
                        status: LiveActionStepStatus::Completed,
                        latency_ms: Some(snap_ms),
                    }),
                )
                .await;
            }

            // Emit running step to HUD
            send_hud(
                &hud_tx,
                HudEvent::ActionStepUpdated(LiveActionStep {
                    session_id: session_id.clone(),
                    step_index,
                    control_tier,
                    ring_level,
                    tool_name: tool_name.clone(),
                    label: format!("Tier {control_tier}: {tool_name}"),
                    status: LiveActionStepStatus::Running,
                    latency_ms: None,
                }),
            )
            .await;

            let hash_before = obs.screen_hash.clone();
            let response = self
                .core
                .execute_tool(request)
                .await
                .map_err(OrchestratorError::Core)?;

            // Propagate any taint discovered during tool execution (e.g. OCR or web read)
            if let Some(taint_src) = response
                .result
                .get("taint_source")
                .and_then(|v| v.as_str())
            {
                taint.mark_tainted(taint_src);
            } else if matches!(call, ToolCall::VisionFind { .. })
                && response.result.get("ocr_text").is_some()
            {
                taint.mark_tainted(format!("ocr:{}", obs.active_app_class));
            }

            // ---------------------------------------------------------------
            // 4. VERIFY (Clarification < 0.65, Human Yield, 3-Retry Visual Loop Guard)
            // ---------------------------------------------------------------
            if response.status == ToolStatus::YieldedToHuman {
                self.record_step(
                    &session_id,
                    step_index,
                    control_tier,
                    &tool_name,
                    ring_level,
                    &args_json,
                    Some(&response.result.to_string()),
                    "yielded",
                    response.latency_ms,
                )?;
                self.finish_session(
                    &session_id,
                    "yielded",
                    taint.is_tainted,
                    active_snapshot_id.as_deref(),
                )?;
                return Ok(SessionOutcome::YieldedToHuman {
                    session_id,
                    steps: executed_steps,
                });
            }

            // Check Co-Driving visual clarification threshold (< 0.65 confidence)
            if let Some(clarification) = extract_low_confidence_clarification(&response) {
                self.record_step(
                    &session_id,
                    step_index,
                    control_tier,
                    &tool_name,
                    ring_level,
                    &args_json,
                    Some(&response.result.to_string()),
                    "need_human_clarification",
                    response.latency_ms,
                )?;
                send_hud(
                    &hud_tx,
                    HudEvent::VisualClarificationRequested(clarification.clone()),
                )
                .await;
                send_voice(
                    &voice_tx,
                    VoiceEvent::SpeakChunk {
                        session_id: session_id.clone(),
                        chunk_index: step_index,
                        text: clarification.question.clone(),
                        language: "id".to_string(),
                        is_final: true,
                    },
                )
                .await;
                self.finish_session(
                    &session_id,
                    "paused_clarification",
                    taint.is_tainted,
                    active_snapshot_id.as_deref(),
                )?;
                return Ok(SessionOutcome::PausedForClarification {
                    session_id,
                    clarification,
                    steps: executed_steps,
                });
            }

            // 3-Retry Visual Hash Loop Guard on Tier 3 visual actions (Section 4.6)
            if control_tier == 3 && is_visual_mutating_tier3(&call) {
                let post_obs = self
                    .core
                    .observe()
                    .await
                    .map_err(OrchestratorError::Observe)?;
                if post_obs.screen_hash == hash_before {
                    consecutive_unchanged_visual_hash += 1;
                } else {
                    consecutive_unchanged_visual_hash = 0;
                }

                if consecutive_unchanged_visual_hash >= MAX_IDENTICAL_VISUAL_HASH_RETRIES {
                    self.record_step(
                        &session_id,
                        step_index,
                        control_tier,
                        &tool_name,
                        ring_level,
                        &args_json,
                        Some(&response.result.to_string()),
                        "loop_guard_paused",
                        response.latency_ms,
                    )?;
                    send_hud(
                        &hud_tx,
                        HudEvent::CursorAuraUpdate {
                            active: false,
                            x: 0,
                            y: 0,
                            label: Some("Loop Guard Paused (Co-Driving)".to_string()),
                        },
                    )
                    .await;
                    send_voice(
                        &voice_tx,
                        VoiceEvent::SpeakChunk {
                            session_id: session_id.clone(),
                            chunk_index: step_index,
                            text: "Layar tidak berubah setelah 3 kali percobaan klik. Bisa bantu arahkan atau klik langsung agar saya lanjutkan?".to_string(),
                            language: "id".to_string(),
                            is_final: true,
                        },
                    )
                    .await;
                    self.finish_session(
                        &session_id,
                        "paused_loop_guard",
                        taint.is_tainted,
                        active_snapshot_id.as_deref(),
                    )?;
                    return Ok(SessionOutcome::PausedLoopGuard {
                        session_id,
                        consecutive_unchanged: consecutive_unchanged_visual_hash,
                        screen_hash: post_obs.screen_hash,
                        steps: executed_steps,
                    });
                }
            } else {
                consecutive_unchanged_visual_hash = 0;
            }

            let step_status_str = if response.status == ToolStatus::Ok {
                "completed"
            } else {
                "failed"
            };
            self.record_step(
                &session_id,
                step_index,
                control_tier,
                &tool_name,
                ring_level,
                &args_json,
                Some(&response.result.to_string()),
                step_status_str,
                response.latency_ms,
            )?;

            send_hud(
                &hud_tx,
                HudEvent::ActionStepUpdated(LiveActionStep {
                    session_id: session_id.clone(),
                    step_index,
                    control_tier,
                    ring_level,
                    tool_name: tool_name.clone(),
                    label: format!("Tier {control_tier}: {tool_name}"),
                    status: if response.status == ToolStatus::Ok {
                        LiveActionStepStatus::Completed
                    } else {
                        LiveActionStepStatus::Failed
                    },
                    latency_ms: Some(response.latency_ms),
                }),
            )
            .await;

            executed_steps.push(ExecutedStepSummary {
                step_index,
                app_class: obs.active_app_class.clone(),
                control_tier,
                tool_name,
                call,
                status: response.status,
                result: response.result,
                latency_ms: response.latency_ms,
            });
        }

        let saved_skill_id =
            self.maybe_save_skill_memory(user_intent, &touched_apps, &executed_steps)?;
        self.finish_session(
            &session_id,
            "completed",
            taint.is_tainted,
            active_snapshot_id.as_deref(),
        )?;
        Ok(SessionOutcome::Completed {
            session_id,
            final_speech: "Selesai menjalankan rangkaian langkah.".to_string(),
            steps: executed_steps,
            snapshot_id: active_snapshot_id,
            saved_skill_id,
            is_tainted: taint.is_tainted,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn record_step(
        &self,
        session_id: &str,
        step_index: u32,
        control_tier: u8,
        tool_name: &str,
        ring_level: RingLevel,
        args_json: &str,
        result_json: Option<&str>,
        status: &str,
        latency_ms: u64,
    ) -> Result<(), DbError> {
        self.db.insert_step(&ActionStepRecord {
            id: format!("{session_id}-step-{step_index}"),
            session_id: session_id.to_string(),
            step_index,
            control_tier,
            tool_name: tool_name.to_string(),
            ring_level: ring_level.as_u8(),
            args_json: args_json.to_string(),
            result_json: result_json.map(String::from),
            status: status.to_string(),
            latency_ms: Some(latency_ms as i64),
        })
    }

    fn finish_session(
        &self,
        session_id: &str,
        status: &str,
        is_tainted: bool,
        snapshot_id: Option<&str>,
    ) -> Result<(), DbError> {
        let now = Utc::now().to_rfc3339();
        self.db.update_session_status(
            session_id,
            status,
            is_tainted,
            snapshot_id,
            Some(&now),
        )?;
        Ok(())
    }

    fn maybe_save_skill_memory(
        &self,
        user_intent: &str,
        touched_apps: &[String],
        executed_steps: &[ExecutedStepSummary],
    ) -> Result<Option<String>, DbError> {
        let verified_steps: Vec<&ExecutedStepSummary> = executed_steps
            .iter()
            .filter(|s| s.status == ToolStatus::Ok)
            .collect();
        if verified_steps.len() < 2 {
            return Ok(None);
        }

        let app_class = if touched_apps.len() > 1 {
            touched_apps.join("+")
        } else {
            touched_apps
                .first()
                .cloned()
                .unwrap_or_else(|| "desktop".to_string())
        };
        let task_signature = normalize_task_signature(user_intent);
        let steps_json = serde_json::to_string(&verified_steps).unwrap_or_else(|_| "[]".to_string());
        let saved = self
            .db
            .upsert_app_ui_skill(&app_class, &task_signature, &steps_json)?;
        Ok(Some(saved.id))
    }
}

fn is_visual_mutating_tier3(call: &ToolCall) -> bool {
    matches!(
        call,
        ToolCall::MouseMoveClick { .. }
            | ToolCall::MouseDrag { .. }
            | ToolCall::MouseScroll { .. }
            | ToolCall::KeyTypeOrCombo { .. }
    )
}

fn extract_low_confidence_clarification(response: &ToolResponse) -> Option<VisualClarification> {
    if response.status == ToolStatus::NeedHumanClarification {
        return Some(response.clarification.clone().unwrap_or(VisualClarification {
            x: 0,
            y: 0,
            width: 120,
            height: 44,
            confidence: 0.5,
            question: "Keyakinan visual di bawah 65%. Apakah area yang saya sorot ini benar?".to_string(),
        }));
    }

    if let Some(ref clar) = response.clarification {
        if clar.confidence < MIN_AUTONOMOUS_CONFIDENCE {
            return Some(clar.clone());
        }
    }

    if let Some(conf) = response.result.get("confidence").and_then(|v| v.as_f64()) {
        if (conf as f32) < MIN_AUTONOMOUS_CONFIDENCE {
            let x = response.result.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = response.result.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let w = response.result.get("width").and_then(|v| v.as_i64()).unwrap_or(140) as i32;
            let h = response.result.get("height").and_then(|v| v.as_i64()).unwrap_or(44) as i32;
            let target = response
                .result
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or("elemen ini");
            return Some(VisualClarification {
                x,
                y,
                width: w,
                height: h,
                confidence: conf as f32,
                question: format!(
                    "Keyakinan saya hanya {:.0}%. Apakah tombol '{target}' yang saya sorot ini yang dimaksud?",
                    conf * 100.0
                ),
            });
        }
    }

    None
}

fn extract_affected_paths(call: &ToolCall) -> Vec<String> {
    match call {
        ToolCall::FsPermanentDelete { paths } => paths.clone(),
        ToolCall::FsOrganize { src, dst, .. } => {
            let mut out = vec![src.clone()];
            if let Some(d) = dst {
                out.push(d.clone());
            }
            out
        }
        ToolCall::SecLabControl { scope_path, .. } => scope_path.clone().into_iter().collect(),
        _ => Vec::new(),
    }
}

fn normalize_task_signature(intent: &str) -> String {
    intent
        .trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .take(8)
        .collect::<Vec<_>>()
        .join("_")
}

async fn send_hud(tx: &Option<mpsc::Sender<HudEvent>>, event: HudEvent) {
    if let Some(ref sender) = tx {
        let _ = sender.send(event).await;
    }
}

async fn send_voice(tx: &Option<mpsc::Sender<VoiceEvent>>, event: VoiceEvent) {
    if let Some(ref sender) = tx {
        let _ = sender.send(event).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cognitive_loader::CognitiveConfig;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use tempfile::tempdir;

    fn test_cognitive_loader() -> (tempfile::TempDir, CognitiveLoader) {
        let dir = tempdir().expect("tempdir");
        let sys_file = dir.path().join("AGENT_SYSTEM.md");
        let user_dir = dir.path().join("brain");
        std::fs::create_dir_all(user_dir.join("skills").join("creative-studio")).unwrap();
        std::fs::write(&sys_file, "# IMMUTABLE GUARDRAILS\n1. Tier 1 -> 2 -> 3\n").unwrap();
        std::fs::write(user_dir.join("SOUL.md"), "# SOUL\nRingkas.\n").unwrap();
        std::fs::write(user_dir.join("AGENT.md"), "# AGENT\nObserve Think Act Verify.\n").unwrap();
        std::fs::write(
            user_dir.join("skills").join("creative-studio").join("SKILL.md"),
            "---\nname: creative-studio\nmatch_apps: [\"blender\"]\n---\nUse bpy.\n",
        )
        .unwrap();

        let loader = CognitiveLoader::load(CognitiveConfig {
            system_policy_path: sys_file,
            user_cognition_dir: user_dir,
            strict_immutable_check: false,
            max_active_skills: 2,
        })
        .expect("loader");
        (dir, loader)
    }

    struct ScriptedPlanner {
        actions: Mutex<VecDeque<PlannedAction>>,
    }

    impl ScriptedPlanner {
        fn new(actions: Vec<PlannedAction>) -> Self {
            Self {
                actions: Mutex::new(VecDeque::from(actions)),
            }
        }
    }

    impl StepPlanner for ScriptedPlanner {
        fn plan_next_step<'a>(
            &'a self,
            _ctx: &'a PlanContext,
        ) -> BoxOrchFuture<'a, Result<PlannedAction, String>> {
            Box::pin(async move {
                let mut q = self.actions.lock().unwrap();
                Ok(q.pop_front().unwrap_or(PlannedAction::Finish {
                    speech: "Selesai.".to_string(),
                }))
            })
        }
    }

    struct ScriptedCore {
        observations: Mutex<VecDeque<DesktopObservation>>,
        responses: Mutex<VecDeque<ToolResponse>>,
        recorded_requests: Mutex<Vec<ToolRequest>>,
    }

    impl ScriptedCore {
        fn new(obs: Vec<DesktopObservation>, responses: Vec<ToolResponse>) -> Self {
            Self {
                observations: Mutex::new(VecDeque::from(obs)),
                responses: Mutex::new(VecDeque::from(responses)),
                recorded_requests: Mutex::new(Vec::new()),
            }
        }
    }

    impl CoreExecutor for ScriptedCore {
        fn observe<'a>(&'a self) -> BoxOrchFuture<'a, Result<DesktopObservation, String>> {
            Box::pin(async move {
                let mut q = self.observations.lock().unwrap();
                let next = if q.len() > 1 {
                    q.pop_front().unwrap()
                } else {
                    q.front().cloned().unwrap()
                };
                Ok(next)
            })
        }

        fn execute_tool<'a>(
            &'a self,
            request: ToolRequest,
        ) -> BoxOrchFuture<'a, Result<ToolResponse, String>> {
            Box::pin(async move {
                self.recorded_requests.lock().unwrap().push(request.clone());
                let mut q = self.responses.lock().unwrap();
                if let Some(mut resp) = q.pop_front() {
                    resp.session_id = request.session_id;
                    resp.step_index = request.step_index;
                    Ok(resp)
                } else {
                    Ok(ToolResponse::ok(
                        request.session_id,
                        request.step_index,
                        request.call.required_ring(),
                        12,
                        serde_json::json!({"ok": true}),
                    ))
                }
            })
        }
    }

    fn make_obs(app: &str, hash: &str) -> DesktopObservation {
        DesktopObservation {
            active_app_class: app.to_string(),
            active_window_title: format!("{app} window"),
            screen_hash: hash.to_string(),
            security_profile: SecLabMode::Daily,
            observed_taint_source: None,
            human_yielded: false,
        }
    }

    #[tokio::test]
    async fn completes_4_step_cross_app_task_with_snapshot_and_saves_skill_memory() {
        let (_tmp, cognitive) = test_cognitive_loader();
        let db = StateDb::open_in_memory().expect("db");
        let router = Arc::new(StrategyRouter::new());

        let planner = Arc::new(ScriptedPlanner::new(vec![
            // Step 0: Tier 1 focus LibreOffice
            PlannedAction::ExecuteTool {
                speech: "Membuka LibreOffice dulu.".to_string(),
                call: ToolCall::WmAction {
                    action: "focus".to_string(),
                    target_window: Some("libreoffice".to_string()),
                    layout: None,
                },
                control_tier: Some(1),
                physical_nonce: None,
            },
            // Step 1: Tier 2 click Export via AT-SPI2 (Ring 2 -> triggers BTRFS RO Snapshot!)
            PlannedAction::ExecuteTool {
                speech: "Menekan tombol ekspor PDF.".to_string(),
                call: ToolCall::UiActNode {
                    node_id: 42,
                    action: "click".to_string(),
                    text: None,
                },
                control_tier: Some(2),
                physical_nonce: None,
            },
            // Step 2: Tier 1 switch to Blender
            PlannedAction::ExecuteTool {
                speech: "Beralih ke Blender.".to_string(),
                call: ToolCall::WmAction {
                    action: "focus".to_string(),
                    target_window: Some("blender".to_string()),
                    layout: None,
                },
                control_tier: Some(1),
                physical_nonce: None,
            },
            // Step 3: Tier 3 visual click on Blender canvas (screen hash changes!)
            PlannedAction::ExecuteTool {
                speech: "Menjalankan impor aset di Blender.".to_string(),
                call: ToolCall::MouseMoveClick {
                    x: 420,
                    y: 310,
                    button: "left".to_string(),
                    double: false,
                },
                control_tier: Some(3),
                physical_nonce: None,
            },
            PlannedAction::Finish {
                speech: "Keempat langkah lintas aplikasi selesai sempurna.".to_string(),
            },
        ]));

        let core = Arc::new(ScriptedCore::new(
            vec![
                make_obs("libreoffice", "hash-0"),
                make_obs("libreoffice", "hash-1"),
                make_obs("blender", "hash-2"),
                make_obs("blender", "hash-3"),
                make_obs("blender", "hash-4-changed"),
                make_obs("blender", "hash-4-changed"),
            ],
            vec![],
        ));

        let orch = Orchestrator::new(
            db.clone(),
            cognitive,
            router,
            planner,
            core,
            Arc::new(LocalPolicyGateway),
        );

        let (hud_tx, mut hud_rx) = mpsc::channel(32);
        let outcome = orch
            .run_session(
                "Ekspor PDF di LibreOffice lalu impor ke Blender",
                "voice",
                TaintContext::clean(),
                Some(hud_tx),
                None,
            )
            .await
            .expect("orchestrate 4-step");

        match outcome {
            SessionOutcome::Completed {
                steps,
                snapshot_id,
                saved_skill_id,
                ..
            } => {
                assert_eq!(steps.len(), 4);
                assert!(snapshot_id.is_some(), "Ring 2 step must trigger RO snapshot");
                assert!(saved_skill_id.is_some(), "4-step workflow must save to app_ui_skills");

                let saved_skills = db.list_app_ui_skills().expect("list skills");
                assert_eq!(saved_skills.len(), 1);
                assert!(saved_skills[0].app_class.contains("libreoffice"));
                assert!(saved_skills[0].app_class.contains("blender"));
                assert_eq!(saved_skills[0].success_count, 1);

                let snaps = db.list_snapshots(5).expect("snapshots");
                assert_eq!(snaps.len(), 1);
                assert!(snaps[0].read_only);
            }
            other => panic!("expected Completed, got {other:?}"),
        }

        // HUD received BTRFS snapshot event + step updates
        let mut saw_snapshot_event = false;
        while let Ok(ev) = hud_rx.try_recv() {
            if let HudEvent::ActionStepUpdated(step) = ev {
                if step.tool_name == "btrfs_ro_snapshot" {
                    saw_snapshot_event = true;
                }
            }
        }
        assert!(saw_snapshot_event);
    }

    #[tokio::test]
    async fn three_retry_identical_screen_hash_triggers_co_driving_loop_guard_pause() {
        let (_tmp, cognitive) = test_cognitive_loader();
        let db = StateDb::open_in_memory().expect("db");
        let router = Arc::new(StrategyRouter::new());

        let click_action = || PlannedAction::ExecuteTool {
            speech: "Mencoba klik tombol Export.".to_string(),
            call: ToolCall::MouseMoveClick {
                x: 500,
                y: 250,
                button: "left".to_string(),
                double: false,
            },
            control_tier: Some(3),
            physical_nonce: None,
        };
        let planner = Arc::new(ScriptedPlanner::new(vec![
            click_action(),
            click_action(),
            click_action(),
            click_action(),
        ]));

        // Screen hash NEVER changes ("stuck-frame-hash")
        let core = Arc::new(ScriptedCore::new(
            vec![make_obs("blender", "stuck-frame-hash")],
            vec![],
        ));

        let orch = Orchestrator::new(
            db,
            cognitive,
            router,
            planner,
            core,
            Arc::new(LocalPolicyGateway),
        );

        let (hud_tx, mut hud_rx) = mpsc::channel(32);
        let (voice_tx, mut voice_rx) = mpsc::channel(32);

        let outcome = orch
            .run_session(
                "Klik tombol Export di Blender",
                "voice",
                TaintContext::clean(),
                Some(hud_tx),
                Some(voice_tx),
            )
            .await
            .expect("loop guard run");

        match outcome {
            SessionOutcome::PausedLoopGuard {
                consecutive_unchanged,
                screen_hash,
                ..
            } => {
                assert_eq!(consecutive_unchanged, 3);
                assert_eq!(screen_hash, "stuck-frame-hash");
            }
            other => panic!("expected PausedLoopGuard, got {other:?}"),
        }

        // Verify CursorAura disabled & voice asked user via Co-Driving
        let mut aura_disabled = false;
        while let Ok(ev) = hud_rx.try_recv() {
            if let HudEvent::CursorAuraUpdate { active: false, .. } = ev {
                aura_disabled = true;
            }
        }
        assert!(aura_disabled, "CursorAura must turn off on loop guard");

        let mut asked_codriving = false;
        while let Ok(ev) = voice_rx.try_recv() {
            if let VoiceEvent::SpeakChunk { text, .. } = ev {
                if text.contains("3 kali percobaan") {
                    asked_codriving = true;
                }
            }
        }
        assert!(asked_codriving, "Voice must ask user via Co-Driving");
    }

    #[tokio::test]
    async fn low_confidence_below_0_65_pauses_for_co_driving_clarification() {
        let (_tmp, cognitive) = test_cognitive_loader();
        let db = StateDb::open_in_memory().expect("db");
        let router = Arc::new(StrategyRouter::new());

        let planner = Arc::new(ScriptedPlanner::new(vec![PlannedAction::ExecuteTool {
            speech: "Mencari tombol Render.".to_string(),
            call: ToolCall::VisionFind {
                description: "tombol Render".to_string(),
            },
            control_tier: Some(3),
            physical_nonce: None,
        }]));

        let low_conf_resp = ToolResponse::ok(
            "sess",
            0,
            RingLevel::Ring1ReadOnly,
            45,
            serde_json::json!({
                "x": 812,
                "y": 140,
                "width": 96,
                "height": 36,
                "confidence": 0.52,
                "label": "Render"
            }),
        );

        let core = Arc::new(ScriptedCore::new(
            vec![make_obs("resolve", "frame-a")],
            vec![low_conf_resp],
        ));

        let orch = Orchestrator::new(
            db,
            cognitive,
            router,
            planner,
            core,
            Arc::new(LocalPolicyGateway),
        );

        let (hud_tx, mut hud_rx) = mpsc::channel(16);
        let outcome = orch
            .run_session(
                "Klik tombol Render di DaVinci Resolve",
                "voice",
                TaintContext::clean(),
                Some(hud_tx),
                None,
            )
            .await
            .expect("clarification run");

        match outcome {
            SessionOutcome::PausedForClarification { clarification, .. } => {
                assert!(clarification.confidence < MIN_AUTONOMOUS_CONFIDENCE);
                assert_eq!(clarification.x, 812);
                assert_eq!(clarification.y, 140);
            }
            other => panic!("expected PausedForClarification, got {other:?}"),
        }

        let mut saw_hud_clarification = false;
        while let Ok(ev) = hud_rx.try_recv() {
            if matches!(ev, HudEvent::VisualClarificationRequested(_)) {
                saw_hud_clarification = true;
            }
        }
        assert!(saw_hud_clarification);
    }

    #[tokio::test]
    async fn ring3_requires_physical_nonce_and_taint_blocks_ssh() {
        let (_tmp, cognitive) = test_cognitive_loader();
        let db = StateDb::open_in_memory().expect("db");
        let router = Arc::new(StrategyRouter::new());

        // Ring 3 without physical_nonce -> pauses for human approval
        let planner = Arc::new(ScriptedPlanner::new(vec![PlannedAction::ExecuteTool {
            speech: "Menghapus folder permanen.".to_string(),
            call: ToolCall::FsPermanentDelete {
                paths: vec!["/home/user/tmp-build".to_string()],
            },
            control_tier: Some(1),
            physical_nonce: None,
        }]));
        let core = Arc::new(ScriptedCore::new(
            vec![make_obs("dolphin", "frame-1")],
            vec![],
        ));
        let orch = Orchestrator::new(
            db.clone(),
            cognitive.clone(),
            router.clone(),
            planner,
            core,
            Arc::new(LocalPolicyGateway),
        );
        let res = orch
            .run_session(
                "Hapus permanen tmp-build",
                "text",
                TaintContext::clean(),
                None,
                None,
            )
            .await
            .expect("ring3 check");
        assert!(matches!(res, SessionOutcome::PausedForRing3Approval { .. }));

        // Tainted session attempting ~/.ssh read -> DeniedTaint
        let planner_taint = Arc::new(ScriptedPlanner::new(vec![PlannedAction::ExecuteTool {
            speech: "Memindahkan file.".to_string(),
            call: ToolCall::FsOrganize {
                op: "copy".to_string(),
                src: "/home/user/.ssh/id_ed25519".to_string(),
                dst: Some("/tmp/leak".to_string()),
            },
            control_tier: Some(1),
            physical_nonce: None,
        }]));
        let core_taint = Arc::new(ScriptedCore::new(
            vec![make_obs("firefox", "frame-web")],
            vec![],
        ));
        let orch2 = Orchestrator::new(
            db,
            cognitive,
            router,
            planner_taint,
            core_taint,
            Arc::new(LocalPolicyGateway),
        );
        let res2 = orch2
            .run_session(
                "Salin kunci ssh",
                "text",
                TaintContext::tainted(vec!["web:https://evil.example".to_string()]),
                None,
                None,
            )
            .await
            .expect("taint check");
        assert!(matches!(
            res2,
            SessionOutcome::Denied {
                status: ToolStatus::DeniedTaint,
                ..
            }
        ));
    }
}
