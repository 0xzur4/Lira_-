import React, { useCallback, useEffect, useState } from "react";
import {
  AlertTriangle,
  Box,
  Brain,
  CheckCircle2,
  Cpu,
  Globe,
  HardDrive,
  History,
  Info,
  Power,
  Shield,
  Sliders,
  Sparkles,
  Wand2,
  X,
} from "lucide-react";
import { AppHubView } from "./components/AppHubView";
import { CognitionEditor } from "./components/CognitionEditor";
import { FirstBootWizard } from "./components/FirstBootWizard";
import { ModelBrowserView } from "./components/ModelBrowserView";
import { SecLabScopeView } from "./components/SecLabScopeView";
import { UndoHistoryView } from "./components/UndoHistoryView";
import { liraiIpc } from "./lib/ipc";
import type {
  AiModeInfo,
  HardwarePresetId,
  HardwareScanResult,
  StudioTabId,
  ToastNotice,
} from "./types/lirai";

const NAV_ITEMS: Array<{
  id: StudioTabId;
  label: string;
  sublabel: string;
  icon: React.ComponentType<{ className?: string }>;
}> = [
  {
    id: "first-boot",
    label: "First-Boot Wizard",
    sublabel: "Scan Spek & 3 Pilihan",
    icon: Wand2,
  },
  {
    id: "models",
    label: "Model Browser",
    sublabel: "HF GGUF & Import Lokal",
    icon: Sliders,
  },
  {
    id: "apps",
    label: "Universal App Hub",
    sublabel: "Flatpak • WinBoat • Waydroid",
    icon: Box,
  },
  {
    id: "undo",
    label: "Undo & Tema",
    sublabel: "BTRFS RO & WCAG Theme",
    icon: History,
  },
  {
    id: "cognition",
    label: "Editor Kognisi",
    sublabel: "SOUL • AGENT • SKILL.md",
    icon: Brain,
  },
  {
    id: "seclab",
    label: "Lirai SecLab",
    sublabel: "Scope Guard & nftables",
    icon: Shield,
  },
];

export function App() {
  const [activeTab, setActiveTab] = useState<StudioTabId>("first-boot");
  const [hardware, setHardware] = useState<HardwareScanResult | null>(null);
  const [aiMode, setAiMode] = useState<AiModeInfo | null>(null);
  const [activeTimezone, setActiveTimezone] = useState<string>("Asia/Jakarta");
  const [isLiveIso, setIsLiveIso] = useState<boolean>(false);
  const [securityProfile, setSecurityProfile] = useState<string>("daily");
  const [openImportModal, setOpenImportModal] = useState(false);
  const [hardwarePreset, setHardwarePreset] =
    useState<HardwarePresetId>("lite_8gb");
  const [toasts, setToasts] = useState<ToastNotice[]>([]);

  const isTauri = liraiIpc.isTauri();

  const pushToast = useCallback((notice: Omit<ToastNotice, "id">) => {
    const id = `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
    setToasts((prev) => [...prev.slice(-3), { ...notice, id }]);
    window.setTimeout(() => {
      setToasts((prev) => prev.filter((t) => t.id !== id));
    }, 5200);
  }, []);

  const refreshHardware = useCallback(async () => {
    const hw = await liraiIpc.scanHardware();
    setHardware(hw);
  }, []);

  useEffect(() => {
    let mounted = true;
    (async () => {
      try {
        const [initialTab, hw, mode, sec, sysInfo] = await Promise.all([
          liraiIpc.getInitialTab(),
          liraiIpc.scanHardware(),
          liraiIpc.getAiMode(),
          liraiIpc.getSecLabState(),
          liraiIpc.getSystemInfo(),
        ]);
        if (!mounted) return;
        setActiveTab(initialTab);
        setHardware(hw);
        setAiMode(mode);
        setSecurityProfile(sec.active_profile);
        setActiveTimezone(sysInfo.timezone);
        setIsLiveIso(sysInfo.is_live_iso);
      } catch (err) {
        pushToast({
          kind: "error",
          title: "Gagal inisialisasi Lirai Studio",
          detail: String(err),
        });
      }
    })();
    return () => {
      mounted = false;
    };
  }, [pushToast]);

  const handleNavigate = useCallback(
    (tab: StudioTabId, options?: { openImportModal?: boolean }) => {
      setActiveTab(tab);
      if (options?.openImportModal) {
        setOpenImportModal(true);
      }
    },
    [],
  );

  const handleQuickEnableAi = async () => {
    try {
      const next = await liraiIpc.setAiEnabled(true);
      setAiMode(next);
      pushToast({
        kind: "success",
        title: "AI OS Diaktifkan",
        detail: "lirai-brain & lirai-voice kembali berjalan.",
      });
    } catch (err) {
      pushToast({
        kind: "error",
        title: "Gagal mengaktifkan AI",
        detail: String(err),
      });
    }
  };

  const handleSimulatedHardwareSwitch = async (preset: HardwarePresetId) => {
    setHardwarePreset(preset);
    const hw = await liraiIpc.setSimulatedHardwarePreset(preset);
    const mode = await liraiIpc.getAiMode();
    setHardware(hw);
    setAiMode(mode);
    pushToast({
      kind: "info",
      title: `Simulasi Hardware: ${hw.ram_gb} GB RAM (${hw.recommended_profile.toUpperCase()})`,
      detail:
        hw.ram_gb < 16
          ? "Mode Lite aktif — WinBoat otomatis dikunci & lencana 🟢/🟡/🔴 disesuaikan."
          : "WinBoat 16 GB + KVM terbuka & lencana kecocokan model diperbarui.",
    });
  };

  if (!hardware || !aiMode) {
    return (
      <div className="h-full w-full flex items-center justify-center text-slate-300 text-sm">
        <div className="glass-card px-6 py-4 flex items-center gap-3">
          <Sparkles className="w-5 h-5 text-sky-400 animate-pulse" />
          Memuat Lirai Studio UI v2.1...
        </div>
      </div>
    );
  }

  return (
    <div className="h-full w-full flex overflow-hidden text-slate-100">
      {/* Left Glassmorphic Navigation Sidebar */}
      <aside className="w-64 shrink-0 glass-panel border-r border-slate-800/80 flex flex-col justify-between p-4">
        <div className="space-y-5 overflow-y-auto">
          {/* Brand Header */}
          <div className="flex items-center gap-3 px-1">
            <div className="h-10 w-10 rounded-2xl bg-gradient-to-br from-sky-400 via-indigo-500 to-emerald-400 p-[1px] shadow-glow">
              <div className="h-full w-full rounded-2xl bg-slate-950/90 flex items-center justify-center">
                <Sparkles className="w-5 h-5 text-sky-300" />
              </div>
            </div>
            <div>
              <div className="text-sm font-bold tracking-tight text-white">
                Lirai Studio
              </div>
              <div className="text-[11px] text-slate-400">
                Lirai OS v2.1 • On-Demand
              </div>
            </div>
          </div>

          {/* 6 Required Views Navigation */}
          <nav className="space-y-1.5" aria-label="Navigasi Lirai Studio">
            {NAV_ITEMS.map((item) => {
              const Icon = item.icon;
              const isActive = activeTab === item.id;
              return (
                <button
                  key={item.id}
                  onClick={() => setActiveTab(item.id)}
                  className={`w-full flex items-center gap-3 px-3 py-2.5 rounded-xl text-left transition-all border ${
                    isActive
                      ? "bg-gradient-to-r from-sky-500/20 to-indigo-500/15 border-sky-400/45 text-white shadow-glow"
                      : "bg-transparent border-transparent text-slate-300 hover:bg-slate-800/50 hover:text-white"
                  }`}
                >
                  <Icon
                    className={`w-4 h-4 shrink-0 ${
                      isActive ? "text-sky-300" : "text-slate-400"
                    }`}
                  />
                  <div className="min-w-0">
                    <div className="text-xs font-semibold truncate">
                      {item.label}
                    </div>
                    <div className="text-[10px] text-slate-400 truncate">
                      {item.sublabel}
                    </div>
                  </div>
                </button>
              );
            })}
          </nav>
        </div>

        {/* Bottom 0 MB Idle Guarantee & Runtime Telemetry Card */}
        <div className="space-y-2.5 pt-3 border-t border-slate-800/80">
          {!isTauri && (
            <div className="rounded-xl bg-slate-950/75 border border-slate-800 p-2.5 space-y-1.5">
              <div className="text-[10px] uppercase tracking-wider text-slate-400 font-semibold flex items-center gap-1">
                <Cpu className="w-3 h-3 text-sky-400" />
                Preview Hardware Sim
              </div>
              <div className="grid grid-cols-3 gap-1">
                {(
                  [
                    { id: "lite_8gb", label: "8G Lite" },
                    { id: "standard_16gb", label: "16G Std" },
                    { id: "workstation_32gb", label: "32G RTX" },
                  ] as const
                ).map((p) => (
                  <button
                    key={p.id}
                    onClick={() => handleSimulatedHardwareSwitch(p.id)}
                    className={`py-1 rounded-lg text-[10px] font-medium border transition-all ${
                      hardwarePreset === p.id
                        ? "bg-sky-500/25 border-sky-400/50 text-white"
                        : "bg-slate-900 border-slate-800 text-slate-400 hover:text-slate-200"
                    }`}
                  >
                    {p.label}
                  </button>
                ))}
              </div>
            </div>
          )}

          <div className="rounded-xl bg-emerald-950/25 border border-emerald-500/25 p-3 text-[11px] space-y-1">
            <div className="flex items-center justify-between">
              <span className="font-semibold text-emerald-200">
                0 MB RAM Idle
              </span>
              <span className="font-mono text-[10px] text-emerald-300">
                app.exit(0)
              </span>
            </div>
            <p className="text-slate-400 leading-snug text-[10px]">
              Tutup jendela Studio untuk mengakhiri proses WebView sepenuhnya
              (tanpa tray resident).
            </p>
          </div>
        </div>
      </aside>

      {/* Main Content Area */}
      <div className="flex-1 flex flex-col min-w-0 overflow-hidden">
        {/* Top Telemetry Bar */}
        <header className="h-14 shrink-0 glass-panel border-b border-slate-800/80 px-6 flex items-center justify-between gap-4">
          <div className="flex items-center gap-3 min-w-0 text-xs">
            <span className="badge-pill bg-slate-800/90 text-slate-200 border-slate-700 font-mono">
              RAM {hardware.ram_gb}G • VRAM {hardware.vram_gb}G •{" "}
              {hardware.recommended_profile.toUpperCase()}
            </span>
            <button
              onClick={() => setActiveTab("first-boot")}
              className="badge-pill bg-slate-800/80 text-sky-200 border-slate-700/80 hover:border-sky-400/50 hidden sm:inline-flex font-mono cursor-pointer"
              title="Ubah Zona Waktu di First-Boot Wizard"
            >
              <Globe className="w-3 h-3 text-sky-400" />
              {activeTimezone}
            </button>
            <span
              className={`badge-pill hidden md:inline-flex ${
                securityProfile === "seclab_netaudit"
                  ? "bg-rose-500/20 text-rose-200 border-rose-400/40"
                  : securityProfile === "seclab_standard"
                    ? "bg-sky-500/20 text-sky-200 border-sky-400/40"
                    : "bg-emerald-500/15 text-emerald-200 border-emerald-400/35"
              }`}
            >
              <Shield className="w-3 h-3" />
              {securityProfile === "daily"
                ? "Daily Shield"
                : securityProfile === "seclab_standard"
                  ? "SecLab Standard"
                  : "SecLab NetAudit"}
            </span>
          </div>

          <div className="flex items-center gap-2.5 shrink-0">
            {isLiveIso && (
              <button
                onClick={async () => {
                  try {
                    const msg = await liraiIpc.launchCalamares();
                    pushToast({
                      kind: "success",
                      title: "Calamares Installer Diluncurkan",
                      detail: msg,
                    });
                  } catch (err) {
                    pushToast({
                      kind: "error",
                      title: "Gagal membuka Calamares",
                      detail: String(err),
                    });
                  }
                }}
                className="badge-pill bg-emerald-500/20 text-emerald-200 border-emerald-400/45 hover:bg-emerald-500/30 py-1 px-2.5 cursor-pointer hidden xl:inline-flex"
              >
                <HardDrive className="w-3 h-3" />
                Instal ke Disk
              </button>
            )}
            {aiMode.ai_enabled ? (
              <button
                onClick={() => setActiveTab("models")}
                className="badge-pill bg-sky-500/15 text-sky-200 border-sky-400/35 hover:bg-sky-500/25 cursor-pointer py-1 px-3"
              >
                <span className="h-2 w-2 rounded-full bg-emerald-400" />
                <span className="truncate max-w-[200px]">
                  Otak: {aiMode.active_model_name}
                </span>
              </button>
            ) : (
              <div className="flex items-center gap-2">
                <span className="text-[11px] text-emerald-300 hidden sm:inline">
                  Pure OS Mode (≤ 450 MB RAM)
                </span>
                <button
                  onClick={handleQuickEnableAi}
                  className="inline-flex items-center gap-1.5 rounded-xl bg-slate-800/90 border border-slate-600/80 px-3 py-1 text-xs font-medium text-white hover:border-sky-400/60 hover:bg-slate-700/90 transition-all"
                >
                  <Power className="w-3.5 h-3.5 text-sky-300" />
                  [Aktifkan AI]
                </button>
              </div>
            )}
          </div>
        </header>

        {/* Scrollable View Body */}
        <main className="flex-1 overflow-y-auto px-6 pt-5">
          {activeTab === "first-boot" && (
            <FirstBootWizard
              hardware={hardware}
              aiMode={aiMode}
              activeTimezone={activeTimezone}
              isLiveIso={isLiveIso}
              onTimezoneApplied={setActiveTimezone}
              onHardwareRefresh={refreshHardware}
              onAiModeChange={setAiMode}
              onNavigate={handleNavigate}
              onNotify={pushToast}
            />
          )}

          {activeTab === "models" && (
            <ModelBrowserView
              hardware={hardware}
              aiMode={aiMode}
              openImportModalInitially={openImportModal}
              onClearInitialModal={() => setOpenImportModal(false)}
              onAiModeChange={setAiMode}
              onNotify={pushToast}
            />
          )}

          {activeTab === "apps" && (
            <AppHubView hardware={hardware} onNotify={pushToast} />
          )}

          {activeTab === "undo" && <UndoHistoryView onNotify={pushToast} />}

          {activeTab === "cognition" && <CognitionEditor onNotify={pushToast} />}

          {activeTab === "seclab" && (
            <SecLabScopeView
              onNotify={pushToast}
              onProfileChange={setSecurityProfile}
            />
          )}
        </main>
      </div>

      {/* Toast Notification Stack */}
      <div className="fixed bottom-4 right-4 z-50 flex flex-col gap-2 w-80 max-w-[calc(100vw-2rem)] pointer-events-none">
        {toasts.map((toast) => (
          <div
            key={toast.id}
            className={`pointer-events-auto glass-panel rounded-xl p-3.5 border flex items-start gap-2.5 shadow-xl ${
              toast.kind === "success"
                ? "border-emerald-400/45"
                : toast.kind === "error"
                  ? "border-rose-400/50"
                  : toast.kind === "warning"
                    ? "border-amber-400/45"
                    : "border-sky-400/45"
            }`}
          >
            {toast.kind === "success" ? (
              <CheckCircle2 className="w-4 h-4 text-emerald-400 shrink-0 mt-0.5" />
            ) : toast.kind === "error" || toast.kind === "warning" ? (
              <AlertTriangle
                className={`w-4 h-4 shrink-0 mt-0.5 ${
                  toast.kind === "error" ? "text-rose-400" : "text-amber-400"
                }`}
              />
            ) : (
              <Info className="w-4 h-4 text-sky-400 shrink-0 mt-0.5" />
            )}
            <div className="flex-1 min-w-0">
              <div className="text-xs font-semibold text-white">
                {toast.title}
              </div>
              {toast.detail && (
                <div className="text-[11px] text-slate-300 mt-0.5 leading-snug break-words">
                  {toast.detail}
                </div>
              )}
            </div>
            <button
              onClick={() =>
                setToasts((prev) => prev.filter((t) => t.id !== toast.id))
              }
              className="text-slate-400 hover:text-white shrink-0"
            >
              <X className="w-3.5 h-3.5" />
            </button>
          </div>
        ))}
      </div>
    </div>
  );
}

export default App;
