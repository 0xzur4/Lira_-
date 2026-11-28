export type StudioTabId =
  | "first-boot"
  | "models"
  | "apps"
  | "undo"
  | "cognition"
  | "seclab";

export type HardwarePresetId = "lite_8gb" | "standard_16gb" | "workstation_32gb";

export type CompatBadgeKind = "smooth" | "mmap_streaming" | "too_heavy";

export interface RecommendedPack {
  profile_key: "lite" | "standard" | "workstation" | string;
  profile_label: string;
  primary_model_id: string;
  primary_model_name: string;
  draft_model_name: string | null;
  vision_model_name: string;
  voice_stack: string;
  embedding_model: string;
  total_download_gb: number;
  active_ram_estimate_gb: number;
  expected_voice_latency_ms: string;
  llama_args_preview: string;
  notes: string;
}

export interface HardwareScanResult {
  ram_gb: number;
  cpu_model: string;
  cpu_cores: number;
  gpu_name: string;
  vram_gb: number;
  ssd_free_gb: number;
  storage_type: string;
  kvm_available: boolean;
  binder_linux_available: boolean;
  kernel_release: string;
  recommended_profile: "lite" | "standard" | "workstation" | string;
  recommended_pack: RecommendedPack;
}

export interface AiModulesConfig {
  llm: boolean;
  voice: boolean;
  vision: boolean;
  cloud_lan_offload: boolean;
  offload_endpoint: string;
}

export interface AiModeInfo {
  ai_enabled: boolean;
  state: "enabled" | "disabled_pure_os" | "sleeping" | string;
  active_model_id: string | null;
  active_model_name: string;
  brain_service_status: string;
  voice_service_status: string;
  estimated_ram_mb: number;
  ram_budget_label: string;
  modules: AiModulesConfig;
}

export interface ModelCatalogEntry {
  id: string;
  name: string;
  repo: string;
  quant: string;
  size_gb: number;
  min_ram_gb: number;
  recommended_vram_gb: number;
  languages: string[];
  tool_calling: boolean;
  dual_think_grammar: boolean;
  runtime: string;
  role: "llm" | "draft" | "vision" | "voice" | string;
  compat_badge: CompatBadgeKind | string;
  compat_label: string;
  compat_detail: string;
  est_tokens_per_sec: string;
  sha256: string;
  is_local_import: boolean;
  is_installed: boolean;
  local_path: string | null;
  description: string;
}

export type DownloadActionKind = "start" | "pause" | "resume" | "cancel" | "tick";

export interface DownloadStatus {
  model_id: string;
  status:
    | "idle"
    | "downloading"
    | "paused"
    | "verifying_sha256"
    | "verified"
    | "error"
    | string;
  progress_percent: number;
  downloaded_mb: number;
  total_mb: number;
  speed_mbps: number;
  sha256_expected: string;
  sha256_verified: boolean;
  message: string;
}

export interface AppBridgeStatus {
  bridge_name: string;
  display_name: string;
  is_installed: boolean;
  is_running: boolean;
  badge_text: string;
  storage_note: string;
}

export interface AppCatalogItem {
  id: string;
  name: string;
  category: string;
  bridge: string;
  ring_level: number;
  size_label: string;
  description: string;
  is_installed: boolean;
  requires_16gb_kvm: boolean;
  requires_binder_linux: boolean;
  creator_auto_yield: boolean;
  alternatives: string[];
}

export interface CreatorYieldStatus {
  enabled: boolean;
  active_app: string | null;
  vram_released: boolean;
  kwin_blur_suspended: boolean;
  watched_apps: string[];
}

export interface AppHubState {
  bridges: AppBridgeStatus[];
  apps: AppCatalogItem[];
  winboat_allowed: boolean;
  winboat_block_reason: string | null;
  waydroid_kernel_ready: boolean;
  creator_yield: CreatorYieldStatus;
}

export interface InstallAppResult {
  ok: boolean;
  app_id: string;
  bridge: string;
  blocked_by_hardware_gate: boolean;
  suggested_alternatives: string[];
  message: string;
}

export interface UndoSessionEntry {
  id: string;
  session_id: string;
  user_intent: string;
  brain_path: string;
  subvolume_source: "@home" | "@" | string;
  snapshot_path: string;
  created_paths: string[];
  modified_paths: string[];
  created_at: string;
  is_reverted: boolean;
  snapshot_read_only: boolean;
  state_subvolume_immune: boolean;
}

export interface UndoActionResult {
  ok: boolean;
  session_id: string;
  restored_files_count: number;
  deleted_created_count: number;
  latency_ms: number;
  state_subvolume_preserved: boolean;
  message: string;
}

export interface ThemeTokensPreview {
  surface: string;
  accent: string;
  accent_soft: string;
  text_primary: string;
  text_secondary: string;
  blur_px: number;
  wallpaper_label: string;
}

export interface ThemeHistoryEntry {
  id: string;
  name: string;
  wcag_min_ratio: number;
  applied_at: string;
  is_active: boolean;
  tokens: ThemeTokensPreview;
}

export interface ThemeUndoResult {
  ok: boolean;
  active_theme_id: string;
  active_theme_name: string;
  sync_latency_ms: number;
  message: string;
}

export interface CognitionFileEntry {
  id: string;
  name: string;
  path: string;
  category: "system_immutable" | "user_core" | "sparse_skill" | string;
  read_only: boolean;
  owner_label: string;
  permissions: string;
  match_apps: string[];
  content: string;
  last_modified: string;
}

export interface CognitionWorkspace {
  files: CognitionFileEntry[];
  sparse_loading_enabled: boolean;
  active_skill_limit: number;
  last_reload_at: string;
}

export interface SaveCognitionResult {
  ok: boolean;
  path: string;
  reloaded_brain: boolean;
  message: string;
}

export interface AppUiSkillEntry {
  id: string;
  app_class: string;
  task_signature: string;
  verified_steps_json: string;
  success_count: number;
  updated_at: string;
}

export interface ScopeTargetEntry {
  cidr: string;
  label: string;
  enabled: boolean;
}

export type SecurityProfileId = "daily" | "seclab_standard" | "seclab_netaudit";

export interface SecLabState {
  active_profile: SecurityProfileId | string;
  scope_path: string;
  cgroup_id: string;
  container_mode: string;
  lab_aware_sentinel: boolean;
  scope_entries: ScopeTargetEntry[];
  generated_nftables: string;
  last_reset_at: string;
}

export interface SecLabResetResult {
  ok: boolean;
  latency_ms: number;
  subvolume: string;
  reset_at: string;
  message: string;
}

export interface SecurityEventEntry {
  id: string;
  severity: "info" | "warning" | "high" | "critical" | string;
  source: string;
  description: string;
  action_taken: string;
  created_at: string;
}

export interface TimezoneUpdateResult {
  ok: boolean;
  timezone: string;
  applied_via: string;
  message: string;
}

export interface SystemInfo {
  timezone: string;
  is_live_iso: boolean;
}

export interface ToastNotice {
  id: string;
  kind: "success" | "info" | "warning" | "error";
  title: string;
  detail?: string;
}
