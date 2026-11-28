import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Brain,
  CheckCircle2,
  Cloud,
  Cpu,
  Download,
  Eye,
  Filter,
  FolderOpen,
  HardDriveDownload,
  Mic,
  Pause,
  Play,
  Power,
  Search,
  ShieldAlert,
  ShieldCheck,
  Sparkles,
  Upload,
  X,
} from "lucide-react";
import { liraiIpc } from "../lib/ipc";
import type {
  AiModeInfo,
  AiModulesConfig,
  DownloadStatus,
  HardwareScanResult,
  ModelCatalogEntry,
  ToastNotice,
} from "../types/lirai";

interface ModelBrowserViewProps {
  hardware: HardwareScanResult;
  aiMode: AiModeInfo;
  openImportModalInitially?: boolean;
  onClearInitialModal?: () => void;
  onAiModeChange: (mode: AiModeInfo) => void;
  onNotify: (notice: Omit<ToastNotice, "id">) => void;
}

export const ModelBrowserView: React.FC<ModelBrowserViewProps> = ({
  hardware,
  aiMode,
  openImportModalInitially,
  onClearInitialModal,
  onAiModeChange,
  onNotify,
}) => {
  const [query, setQuery] = useState("");
  const [sizeFilter, setSizeFilter] = useState("all");
  const [languageFilter, setLanguageFilter] = useState("all");
  const [toolCallingOnly, setToolCallingOnly] = useState(false);
  const [compatFilter, setCompatFilter] = useState("all");
  const [models, setModels] = useState<ModelCatalogEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [downloads, setDownloads] = useState<Record<string, DownloadStatus>>(
    {},
  );
  const [togglingAi, setTogglingAi] = useState(false);

  // Import Local GGUF Modal state
  const [showImportModal, setShowImportModal] = useState(false);
  const [importPath, setImportPath] = useState(
    "/run/media/user/USB-AI/Qwen3-4B-Instruct-Q4_K_M.gguf",
  );
  const [importSizeGb, setImportSizeGb] = useState<number>(2.5);
  const [importing, setImporting] = useState(false);

  // Expert override confirmation for 🔴 Too Heavy models
  const [overrideTarget, setOverrideTarget] =
    useState<ModelCatalogEntry | null>(null);
  const [overrideConfirmed, setOverrideConfirmed] = useState(false);

  // Modular offload endpoint draft
  const [offloadUrl, setOffloadUrl] = useState(
    aiMode.modules.offload_endpoint,
  );
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    setOffloadUrl(aiMode.modules.offload_endpoint);
  }, [aiMode.modules.offload_endpoint]);

  useEffect(() => {
    if (openImportModalInitially) {
      setShowImportModal(true);
      onClearInitialModal?.();
    }
  }, [openImportModalInitially, onClearInitialModal]);

  const fetchModels = useCallback(async () => {
    setLoading(true);
    try {
      const res = await liraiIpc.searchHfModels({
        query,
        sizeFilter,
        languageFilter,
        toolCallingOnly,
      });
      setModels(res);
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal memuat katalog model",
        detail: String(err),
      });
    } finally {
      setLoading(false);
    }
  }, [query, sizeFilter, languageFilter, toolCallingOnly, onNotify]);

  useEffect(() => {
    void fetchModels();
  }, [fetchModels, hardware.ram_gb, hardware.vram_gb]);

  // Tick active downloads smoothly
  useEffect(() => {
    const activeIds = Object.values(downloads)
      .filter(
        (d) => d.status === "downloading" || d.status === "verifying_sha256",
      )
      .map((d) => d.model_id);
    if (activeIds.length === 0) return;

    const timer = window.setTimeout(async () => {
      for (const id of activeIds) {
        try {
          const next = await liraiIpc.downloadModelAction(id, "tick");
          setDownloads((prev) => ({ ...prev, [id]: next }));
          if (next.status === "verified") {
            await fetchModels();
            onNotify({
              kind: "success",
              title: "Model Terverifikasi SHA-256",
              detail: `${id} selesai diunduh dan lolos pemeriksaan integritas.`,
            });
          }
        } catch {
          // ignore individual tick error
        }
      }
    }, 650);

    return () => window.clearTimeout(timer);
  }, [downloads, fetchModels, onNotify]);

  const filteredModels = useMemo(() => {
    if (compatFilter === "all") return models;
    return models.filter((m) => m.compat_badge === compatFilter);
  }, [models, compatFilter]);

  const handleToggleMasterAi = async () => {
    setTogglingAi(true);
    try {
      const next = await liraiIpc.setAiEnabled(!aiMode.ai_enabled);
      onAiModeChange(next);
      onNotify({
        kind: next.ai_enabled ? "success" : "info",
        title: next.ai_enabled
          ? "AI OS Diaktifkan"
          : "AI Dimatikan (Pure OS Mode)",
        detail: next.ram_budget_label,
      });
    } finally {
      setTogglingAi(false);
    }
  };

  const handleToggleModule = async (
    key: keyof Pick<
      AiModulesConfig,
      "llm" | "voice" | "vision" | "cloud_lan_offload"
    >,
  ) => {
    const nextModules: AiModulesConfig = {
      ...aiMode.modules,
      [key]: !aiMode.modules[key],
      offload_endpoint: offloadUrl,
    };
    const updated = await liraiIpc.updateAiModules(nextModules);
    onAiModeChange(updated);
    onNotify({
      kind: "info",
      title: "Komponen Modular Diperbarui",
      detail: `Modul ${key.toUpperCase()} kini ${nextModules[key] ? "Aktif" : "Nonaktif"}.`,
    });
  };

  const handleSaveOffloadEndpoint = async () => {
    const updated = await liraiIpc.updateAiModules({
      ...aiMode.modules,
      offload_endpoint: offloadUrl,
    });
    onAiModeChange(updated);
    onNotify({
      kind: "success",
      title: "Endpoint Offload Tersimpan",
      detail: offloadUrl,
    });
  };

  const handleDownloadAction = async (
    modelId: string,
    action: "start" | "pause" | "resume" | "cancel",
  ) => {
    try {
      const status = await liraiIpc.downloadModelAction(modelId, action);
      setDownloads((prev) => {
        if (action === "cancel") {
          const copy = { ...prev };
          delete copy[modelId];
          return copy;
        }
        return { ...prev, [modelId]: status };
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal mengontrol unduhan",
        detail: String(err),
      });
    }
  };

  const handleActivateModel = async (
    model: ModelCatalogEntry,
    forceOverride = false,
  ) => {
    if (model.compat_badge === "too_heavy" && !forceOverride) {
      setOverrideTarget(model);
      setOverrideConfirmed(false);
      return;
    }
    try {
      const next = await liraiIpc.selectActiveModel(model.id, forceOverride);
      onAiModeChange(next);
      setOverrideTarget(null);
      onNotify({
        kind: "success",
        title: "Model Aktif Diganti",
        detail: `${model.name} kini dimuat di lirai-brain.`,
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal mengaktifkan model",
        detail: String(err),
      });
    }
  };

  const handleImportSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setImporting(true);
    try {
      const imported = await liraiIpc.importLocalGguf(importPath, importSizeGb);
      await fetchModels();
      setShowImportModal(false);
      onNotify({
        kind: "success",
        title: "GGUF Lokal Berhasil Diimpor",
        detail: `${imported.name} (${imported.size_gb} GB) — ${imported.compat_label}.`,
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Import GGUF Gagal",
        detail: String(err),
      });
    } finally {
      setImporting(false);
    }
  };

  const handleFilePickerChange = (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    setImportPath(`/run/media/user/DISK/${file.name}`);
    if (file.size > 0) {
      setImportSizeGb(
        Math.max(0.2, Math.round((file.size / 1024 ** 3) * 100) / 100),
      );
    }
  };

  const renderCompatBadge = (model: ModelCatalogEntry) => {
    if (model.compat_badge === "smooth") {
      return (
        <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/40">
          🟢 Lancar di RAM/VRAM Anda
        </span>
      );
    }
    if (model.compat_badge === "mmap_streaming") {
      return (
        <span className="badge-pill bg-amber-500/15 text-amber-200 border-amber-400/40">
          🟡 Jalan via SSD Streaming (--mmap)
        </span>
      );
    }
    return (
      <span className="badge-pill bg-rose-500/15 text-rose-200 border-rose-400/40">
        🔴 Terlalu Berat untuk Perangkat Ini
      </span>
    );
  };

  return (
    <div className="space-y-5 pb-8">
      {/* Master AI On/Off + Modular Component Toggles */}
      <div className="grid grid-cols-1 xl:grid-cols-12 gap-4">
        {/* Master AI Switch */}
        <div className="xl:col-span-5 glass-card p-5 flex flex-col justify-between">
          <div className="flex items-start justify-between gap-3">
            <div>
              <div className="text-xs text-slate-400 uppercase tracking-wider font-medium">
                Master Saklar AI Sistem
              </div>
              <h2 className="text-lg font-semibold text-white mt-0.5 flex items-center gap-2">
                {aiMode.ai_enabled ? (
                  <>
                    <span className="h-2.5 w-2.5 rounded-full bg-emerald-400 shadow-glow-emerald" />
                    AI OS Aktif
                  </>
                ) : (
                  <>
                    <span className="h-2.5 w-2.5 rounded-full bg-slate-500" />
                    Pure OS Mode (AI Off)
                  </>
                )}
              </h2>
              <p className="text-xs text-slate-400 mt-1">
                {aiMode.ram_budget_label}
              </p>
            </div>
            <button
              onClick={handleToggleMasterAi}
              disabled={togglingAi}
              className={
                aiMode.ai_enabled
                  ? "btn-danger py-2 px-3.5 text-xs shrink-0"
                  : "btn-emerald py-2 px-3.5 text-xs shrink-0"
              }
            >
              <Power className="w-3.5 h-3.5" />
              {aiMode.ai_enabled ? "Matikan AI" : "Aktifkan AI"}
            </button>
          </div>

          <div className="grid grid-cols-2 gap-2.5 mt-4 text-xs">
            <div className="rounded-xl bg-slate-950/60 border border-slate-800 p-2.5">
              <div className="text-slate-400 text-[11px]">
                lirai-brain.service
              </div>
              <div
                className={`font-mono mt-0.5 ${aiMode.ai_enabled ? "text-emerald-300" : "text-slate-400"}`}
              >
                {aiMode.brain_service_status}
              </div>
            </div>
            <div className="rounded-xl bg-slate-950/60 border border-slate-800 p-2.5">
              <div className="text-slate-400 text-[11px]">
                lirai-voice.service
              </div>
              <div
                className={`font-mono mt-0.5 ${aiMode.ai_enabled && aiMode.modules.voice ? "text-emerald-300" : "text-slate-400"}`}
              >
                {aiMode.voice_service_status}
              </div>
            </div>
          </div>
        </div>

        {/* Modular Toggles (LLM / Voice / Vision / Cloud or LAN Offload) */}
        <div className="xl:col-span-7 glass-card p-5 space-y-3.5">
          <div className="flex items-center justify-between">
            <div>
              <div className="text-xs text-slate-400 uppercase tracking-wider font-medium">
                Komponen AI Modular
              </div>
              <p className="text-xs text-slate-300 mt-0.5">
                Nyalakan hanya modul yang dibutuhkan (misal LLM teks saja tanpa
                Suara, atau Cloud/LAN Offload tanpa model lokal).
              </p>
            </div>
          </div>

          <div className="grid grid-cols-2 md:grid-cols-4 gap-2.5">
            {(
              [
                {
                  key: "llm",
                  label: "LLM Lokal",
                  sub: "llama.cpp / bitnet",
                  icon: Brain,
                },
                {
                  key: "voice",
                  label: "Suara Full-Duplex",
                  sub: "PipeWire + Sherpa",
                  icon: Mic,
                },
                {
                  key: "vision",
                  label: "Visual Tier 3",
                  sub: "On-Demand Grounding",
                  icon: Eye,
                },
                {
                  key: "cloud_lan_offload",
                  label: "Cloud / LAN Offload",
                  sub: "lirai-lan-worker",
                  icon: Cloud,
                },
              ] as const
            ).map((mod) => {
              const Icon = mod.icon;
              const active = aiMode.modules[mod.key];
              return (
                <button
                  key={mod.key}
                  onClick={() => handleToggleModule(mod.key)}
                  className={`rounded-xl p-3 text-left border transition-all ${
                    active
                      ? "bg-sky-500/15 border-sky-400/50 text-white"
                      : "bg-slate-950/55 border-slate-800 text-slate-400 hover:border-slate-700"
                  }`}
                >
                  <div className="flex items-center justify-between">
                    <Icon
                      className={`w-4 h-4 ${active ? "text-sky-300" : "text-slate-500"}`}
                    />
                    <span
                      className={`text-[10px] font-semibold px-1.5 py-0.5 rounded ${
                        active
                          ? "bg-emerald-500/20 text-emerald-300"
                          : "bg-slate-800 text-slate-500"
                      }`}
                    >
                      {active ? "ON" : "OFF"}
                    </span>
                  </div>
                  <div className="text-xs font-medium mt-2">{mod.label}</div>
                  <div className="text-[10px] text-slate-400 truncate">
                    {mod.sub}
                  </div>
                </button>
              );
            })}
          </div>

          {aiMode.modules.cloud_lan_offload && (
            <div className="flex flex-col sm:flex-row items-stretch sm:items-center gap-2 pt-1">
              <input
                type="text"
                value={offloadUrl}
                onChange={(e) => setOffloadUrl(e.target.value)}
                placeholder="mdns://lirai-lan-worker.local:11436 atau https://api..."
                className="glass-input flex-1 font-mono text-xs"
              />
              <button
                onClick={handleSaveOffloadEndpoint}
                className="btn-secondary text-xs py-2 shrink-0"
              >
                Simpan Endpoint Offload
              </button>
            </div>
          )}
        </div>
      </div>

      {/* Search, Filters & Import Local GGUF Bar */}
      <div className="glass-card p-4 space-y-3">
        <div className="flex flex-col lg:flex-row items-stretch lg:items-center gap-3">
          <div className="relative flex-1">
            <Search className="w-4 h-4 text-slate-400 absolute left-3.5 top-1/2 -translate-y-1/2" />
            <input
              type="text"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Cari model GGUF di Hugging Face (misal: Qwen3, BitNet, UI-TARS, 1.58-bit)..."
              className="glass-input w-full pl-10"
            />
          </div>
          <button
            onClick={() => setShowImportModal(true)}
            className="btn-primary shrink-0"
          >
            <FolderOpen className="w-4 h-4" />
            Import .gguf Lokal dari Disk / USB
          </button>
        </div>

        <div className="flex flex-wrap items-center gap-2.5 text-xs">
          <span className="inline-flex items-center gap-1.5 text-slate-400 mr-1">
            <Filter className="w-3.5 h-3.5" />
            Filter:
          </span>

          <select
            value={sizeFilter}
            onChange={(e) => setSizeFilter(e.target.value)}
            className="glass-input py-1.5 px-2.5 text-xs"
            aria-label="Filter ukuran model"
          >
            <option value="all">Semua Ukuran</option>
            <option value="lt2">&lt; 2 GB (Ultra-Hemat)</option>
            <option value="2to5">2 – 5 GB (Mode Lite)</option>
            <option value="5to12">5 – 12 GB (Mode Standard)</option>
            <option value="gt12">&gt; 12 GB (Workstation)</option>
          </select>

          <select
            value={languageFilter}
            onChange={(e) => setLanguageFilter(e.target.value)}
            className="glass-input py-1.5 px-2.5 text-xs"
            aria-label="Filter bahasa model"
          >
            <option value="all">Semua Bahasa</option>
            <option value="Indonesia">Bahasa Indonesia</option>
            <option value="English">English</option>
            <option value="Multilingual">Multilingual</option>
          </select>

          <select
            value={compatFilter}
            onChange={(e) => setCompatFilter(e.target.value)}
            className="glass-input py-1.5 px-2.5 text-xs"
            aria-label="Filter kecocokan hardware"
          >
            <option value="all">Semua Kecocokan Hardware</option>
            <option value="smooth">🟢 Lancar di RAM/VRAM Anda</option>
            <option value="mmap_streaming">🟡 SSD Streaming (--mmap)</option>
            <option value="too_heavy">🔴 Terlalu Berat</option>
          </select>

          <label className="inline-flex items-center gap-2 rounded-xl bg-slate-950/65 border border-slate-700/60 px-3 py-1.5 cursor-pointer select-none">
            <input
              type="checkbox"
              checked={toolCallingOnly}
              onChange={(e) => setToolCallingOnly(e.target.checked)}
              className="rounded border-slate-600 bg-slate-900 text-sky-400 focus:ring-sky-500"
            />
            <span className="text-slate-200">Tool-Calling / GBNF Ready</span>
          </label>

          <div className="ml-auto text-[11px] text-slate-400 flex items-center gap-1.5">
            <Cpu className="w-3.5 h-3.5 text-sky-400" />
            Evaluasi Real-Time:{" "}
            <strong className="text-slate-200">
              {hardware.ram_gb} GB RAM / {hardware.vram_gb} GB VRAM
            </strong>
          </div>
        </div>
      </div>

      {/* Model Catalog List */}
      {loading ? (
        <div className="glass-card p-10 text-center text-sm text-slate-400">
          Memuat katalog Hugging Face GGUF...
        </div>
      ) : filteredModels.length === 0 ? (
        <div className="glass-card p-10 text-center space-y-2">
          <div className="text-slate-200 font-medium">
            Tidak ada model yang cocok dengan filter Anda
          </div>
          <p className="text-xs text-slate-400">
            Coba longgarkan filter atau impor file <code>.gguf</code> lokal dari
            Disk/USB.
          </p>
        </div>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
          {filteredModels.map((model) => {
            const dl = downloads[model.id];
            const isActive =
              aiMode.ai_enabled && aiMode.active_model_id === model.id;
            return (
              <div
                key={model.id}
                className={`glass-card p-5 flex flex-col justify-between ${
                  isActive
                    ? "border-sky-400/60 bg-sky-950/20"
                    : "hover:border-slate-600/70"
                }`}
              >
                <div>
                  <div className="flex flex-wrap items-center justify-between gap-2 mb-2">
                    {renderCompatBadge(model)}
                    <div className="flex items-center gap-1.5">
                      {model.is_local_import && (
                        <span className="badge-pill bg-indigo-500/20 text-indigo-200 border-indigo-400/40">
                          Import Lokal
                        </span>
                      )}
                      {isActive && (
                        <span className="badge-pill bg-sky-500/25 text-sky-100 border-sky-400/50">
                          <Sparkles className="w-3 h-3" />
                          Aktif
                        </span>
                      )}
                    </div>
                  </div>

                  <div className="flex items-start justify-between gap-3">
                    <div>
                      <h3 className="text-base font-semibold text-white">
                        {model.name}
                      </h3>
                      <div className="text-xs font-mono text-slate-400 mt-0.5">
                        {model.repo} • {model.quant}
                      </div>
                    </div>
                    <div className="text-right shrink-0">
                      <div className="text-sm font-semibold text-sky-200">
                        {model.size_gb} GB
                      </div>
                      <div className="text-[11px] text-slate-400">
                        {model.est_tokens_per_sec}
                      </div>
                    </div>
                  </div>

                  <p className="text-xs text-slate-300 mt-2.5 leading-relaxed">
                    {model.description}
                  </p>

                  {/* Hardware Compatibility Detail Note */}
                  <div
                    className={`mt-3 rounded-xl px-3 py-2 text-[11px] border ${
                      model.compat_badge === "smooth"
                        ? "bg-emerald-950/30 border-emerald-500/25 text-emerald-200"
                        : model.compat_badge === "mmap_streaming"
                          ? "bg-amber-950/30 border-amber-500/25 text-amber-200"
                          : "bg-rose-950/30 border-rose-500/25 text-rose-200"
                    }`}
                  >
                    {model.compat_detail}
                  </div>

                  {/* Metadata Chips */}
                  <div className="flex flex-wrap items-center gap-1.5 mt-3 text-[11px]">
                    <span className="px-2 py-0.5 rounded-md bg-slate-800/90 text-slate-300 font-mono">
                      {model.runtime}
                    </span>
                    <span className="px-2 py-0.5 rounded-md bg-slate-800/90 text-slate-300">
                      Min {model.min_ram_gb} GB RAM
                    </span>
                    {model.tool_calling && (
                      <span className="px-2 py-0.5 rounded-md bg-sky-500/15 text-sky-200">
                        Tool-Calling ✓
                      </span>
                    )}
                    {model.dual_think_grammar && (
                      <span className="px-2 py-0.5 rounded-md bg-indigo-500/15 text-indigo-200">
                        Dual /think GBNF
                      </span>
                    )}
                    {model.languages.map((lang) => (
                      <span
                        key={lang}
                        className="px-2 py-0.5 rounded-md bg-slate-800/70 text-slate-400"
                      >
                        {lang}
                      </span>
                    ))}
                  </div>
                </div>

                {/* Download Progress / Activation Actions */}
                <div className="mt-4 pt-3.5 border-t border-slate-800/80 space-y-2.5">
                  {dl && dl.status !== "idle" && (
                    <div className="rounded-xl bg-slate-950/75 border border-slate-800 p-3 space-y-2">
                      <div className="flex items-center justify-between text-xs">
                        <span className="text-sky-200 font-medium">
                          {dl.message}
                        </span>
                        <span className="font-mono text-slate-300">
                          {Math.round(dl.progress_percent)}%
                        </span>
                      </div>
                      <div className="h-1.5 rounded-full bg-slate-800 overflow-hidden">
                        <div
                          className={`h-full transition-all duration-500 ${
                            dl.status === "verified"
                              ? "bg-emerald-400"
                              : dl.status === "paused"
                                ? "bg-amber-400"
                                : "bg-sky-400"
                          }`}
                          style={{ width: `${dl.progress_percent}%` }}
                        />
                      </div>
                      <div className="flex items-center justify-between text-[11px] text-slate-400">
                        <span className="flex items-center gap-1">
                          <ShieldCheck
                            className={`w-3.5 h-3.5 ${dl.sha256_verified ? "text-emerald-400" : "text-slate-500"}`}
                          />
                          SHA-256:{" "}
                          {dl.sha256_verified
                            ? "Terverifikasi"
                            : dl.sha256_expected.slice(0, 14) + "..."}
                        </span>
                        <span>
                          {dl.downloaded_mb}/{dl.total_mb} MB
                        </span>
                      </div>
                    </div>
                  )}

                  <div className="flex items-center justify-between gap-2">
                    <span
                      className="text-[11px] font-mono text-slate-500 truncate"
                      title={model.sha256}
                    >
                      sha256: {model.sha256.slice(0, 16)}…
                    </span>

                    <div className="flex items-center gap-2 shrink-0">
                      {dl && dl.status === "downloading" ? (
                        <>
                          <button
                            onClick={() =>
                              handleDownloadAction(model.id, "pause")
                            }
                            className="btn-secondary py-1.5 px-3 text-xs"
                          >
                            <Pause className="w-3.5 h-3.5" />
                            Pause
                          </button>
                          <button
                            onClick={() =>
                              handleDownloadAction(model.id, "cancel")
                            }
                            className="btn-danger py-1.5 px-2.5 text-xs"
                          >
                            <X className="w-3.5 h-3.5" />
                          </button>
                        </>
                      ) : dl && dl.status === "paused" ? (
                        <>
                          <button
                            onClick={() =>
                              handleDownloadAction(model.id, "resume")
                            }
                            className="btn-primary py-1.5 px-3 text-xs"
                          >
                            <Play className="w-3.5 h-3.5" />
                            Resume
                          </button>
                          <button
                            onClick={() =>
                              handleDownloadAction(model.id, "cancel")
                            }
                            className="btn-danger py-1.5 px-2.5 text-xs"
                          >
                            <X className="w-3.5 h-3.5" />
                          </button>
                        </>
                      ) : model.is_installed ? (
                        <button
                          onClick={() => handleActivateModel(model, false)}
                          disabled={isActive}
                          className={
                            isActive
                              ? "btn-emerald py-1.5 px-3 text-xs"
                              : model.compat_badge === "too_heavy"
                                ? "btn-danger py-1.5 px-3 text-xs"
                                : "btn-primary py-1.5 px-3 text-xs"
                          }
                        >
                          {isActive ? (
                            <>
                              <CheckCircle2 className="w-3.5 h-3.5" />
                              Sedang Dipakai
                            </>
                          ) : model.compat_badge === "too_heavy" ? (
                            <>
                              <AlertTriangle className="w-3.5 h-3.5" />
                              Paksa Aktifkan (Expert)
                            </>
                          ) : (
                            <>
                              <Sparkles className="w-3.5 h-3.5" />
                              Aktifkan Model
                            </>
                          )}
                        </button>
                      ) : (
                        <button
                          onClick={() =>
                            handleDownloadAction(model.id, "start")
                          }
                          className="btn-secondary py-1.5 px-3 text-xs"
                        >
                          <Download className="w-3.5 h-3.5 text-sky-300" />
                          Unduh ({model.size_gb} GB)
                        </button>
                      )}
                    </div>
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      )}

      {/* Local GGUF Import Modal */}
      {showImportModal && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-4">
          <div className="glass-panel rounded-2xl w-full max-w-lg p-6 space-y-4 border-sky-500/35">
            <div className="flex items-start justify-between">
              <div>
                <h3 className="text-lg font-semibold text-white flex items-center gap-2">
                  <HardDriveDownload className="w-5 h-5 text-sky-400" />
                  Import Model .gguf Lokal dari Disk / USB
                </h3>
                <p className="text-xs text-slate-400 mt-1">
                  Cocok jika Anda sudah menyimpan koleksi model GGUF offline.
                  Lirai menghitung SHA-256 & kecocokan RAM/VRAM otomatis.
                </p>
              </div>
              <button
                onClick={() => setShowImportModal(false)}
                className="text-slate-400 hover:text-white"
              >
                <X className="w-5 h-5" />
              </button>
            </div>

            <form onSubmit={handleImportSubmit} className="space-y-4">
              <div>
                <label className="block text-xs font-medium text-slate-300 mb-1.5">
                  Pilih File .gguf atau Masukkan Path Disk/USB
                </label>
                <div className="flex gap-2">
                  <input
                    type="text"
                    value={importPath}
                    onChange={(e) => setImportPath(e.target.value)}
                    placeholder="/run/media/user/USB/model.gguf"
                    className="glass-input flex-1 font-mono text-xs"
                    required
                  />
                  <input
                    ref={fileInputRef}
                    type="file"
                    accept=".gguf"
                    onChange={handleFilePickerChange}
                    className="hidden"
                  />
                  <button
                    type="button"
                    onClick={() => fileInputRef.current?.click()}
                    className="btn-secondary text-xs shrink-0"
                  >
                    <Upload className="w-3.5 h-3.5" />
                    Browse
                  </button>
                </div>
              </div>

              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="block text-xs font-medium text-slate-300 mb-1">
                    Estimasi Ukuran (GB)
                  </label>
                  <input
                    type="number"
                    step="0.1"
                    min="0.2"
                    max="120"
                    value={importSizeGb}
                    onChange={(e) =>
                      setImportSizeGb(Number(e.target.value) || 2.5)
                    }
                    className="glass-input w-full text-xs"
                  />
                </div>
                <div className="flex flex-col justify-end">
                  <div className="text-[11px] text-slate-400 mb-1">
                    Preset Cepat USB:
                  </div>
                  <div className="flex gap-1.5">
                    <button
                      type="button"
                      onClick={() => {
                        setImportPath(
                          "/run/media/user/USB/Qwen3-4B-Q4_K_M.gguf",
                        );
                        setImportSizeGb(2.5);
                      }}
                      className="px-2 py-1 rounded-lg bg-slate-800 hover:bg-slate-700 text-[11px] text-slate-200"
                    >
                      4B (2.5G)
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        setImportPath(
                          "/run/media/user/USB/Mistral-Small-24B-Q4_K_M.gguf",
                        );
                        setImportSizeGb(14.3);
                      }}
                      className="px-2 py-1 rounded-lg bg-slate-800 hover:bg-slate-700 text-[11px] text-slate-200"
                    >
                      24B (14.3G)
                    </button>
                  </div>
                </div>
              </div>

              <div className="flex justify-end gap-2 pt-2">
                <button
                  type="button"
                  onClick={() => setShowImportModal(false)}
                  className="btn-secondary text-xs"
                >
                  Batal
                </button>
                <button
                  type="submit"
                  disabled={importing}
                  className="btn-primary text-xs"
                >
                  <FolderOpen className="w-4 h-4" />
                  {importing ? "Memvalidasi..." : "Impor ke Lirai Models"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* Expert Override Confirmation Modal for 🔴 Too Heavy Models */}
      {overrideTarget && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/75 backdrop-blur-sm p-4">
          <div className="glass-panel rounded-2xl w-full max-w-md p-6 space-y-4 border-rose-500/50">
            <div className="flex items-start gap-3">
              <div className="p-2.5 rounded-xl bg-rose-500/20 text-rose-300 shrink-0">
                <ShieldAlert className="w-5 h-5" />
              </div>
              <div>
                <h3 className="text-base font-semibold text-white">
                  Konfirmasi Expert Override (🔴 Terlalu Berat)
                </h3>
                <p className="text-xs text-slate-300 mt-1 leading-relaxed">
                  <strong>{overrideTarget.name}</strong> ({overrideTarget.size_gb}{" "}
                  GB, min {overrideTarget.min_ram_gb} GB RAM) melebihi kapasitas
                  perangkat Anda ({hardware.ram_gb} GB RAM / {hardware.vram_gb}{" "}
                  GB VRAM). Menjalankannya dapat menyebabkan{" "}
                  <strong>SSD thrashing (1–3 tok/s)</strong> atau{" "}
                  <strong>OOM</strong> (vram_manager.rs akan auto-downgrade bila
                  crash).
                </p>
              </div>
            </div>

            <label className="flex items-start gap-2.5 rounded-xl bg-rose-950/35 border border-rose-500/30 p-3 text-xs text-rose-100 cursor-pointer">
              <input
                type="checkbox"
                checked={overrideConfirmed}
                onChange={(e) => setOverrideConfirmed(e.target.checked)}
                className="mt-0.5 rounded border-rose-400 bg-slate-900 text-rose-500"
              />
              <span>
                Saya pengguna ahli, memahami risiko latensi tinggi / OOM, dan
                tetap ingin memaksa memuat model ini.
              </span>
            </label>

            <div className="flex justify-end gap-2">
              <button
                onClick={() => setOverrideTarget(null)}
                className="btn-secondary text-xs"
              >
                Batalkan
              </button>
              <button
                disabled={!overrideConfirmed}
                onClick={() => handleActivateModel(overrideTarget, true)}
                className="btn-danger text-xs"
              >
                Paksa Aktifkan Model
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
