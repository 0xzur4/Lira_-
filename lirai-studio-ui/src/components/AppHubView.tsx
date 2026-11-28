import React, { useCallback, useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  Box,
  CheckCircle2,
  Cpu,
  Download,
  Gamepad2,
  Layers,
  Lock,
  Palette,
  ShieldAlert,
  Smartphone,
  Sparkles,
  Terminal,
  X,
  Zap,
} from "lucide-react";
import { liraiIpc } from "../lib/ipc";
import type {
  AppCatalogItem,
  AppHubState,
  HardwareScanResult,
  ToastNotice,
} from "../types/lirai";

interface AppHubViewProps {
  hardware: HardwareScanResult;
  onNotify: (notice: Omit<ToastNotice, "id">) => void;
}

export const AppHubView: React.FC<AppHubViewProps> = ({
  hardware,
  onNotify,
}) => {
  const [hubState, setHubState] = useState<AppHubState | null>(null);
  const [category, setCategory] = useState("Semua");
  const [installingId, setInstallingId] = useState<string | null>(null);
  const [simulatedCreatorApp, setSimulatedCreatorApp] = useState<string | null>(
    null,
  );

  // Ring 3 Physical Confirmation Modal for pacman / privileged installs
  const [ring3PendingApp, setRing3PendingApp] = useState<AppCatalogItem | null>(
    null,
  );
  // WinBoat Hard Hardware Gate Suggestion Modal
  const [winboatGateMessage, setWinboatGateMessage] = useState<string | null>(
    null,
  );

  const loadCatalog = useCallback(async () => {
    try {
      const state = await liraiIpc.getAppHubCatalog();
      setHubState(state);
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal memuat Universal App Hub",
        detail: String(err),
      });
    }
  }, [onNotify]);

  useEffect(() => {
    void loadCatalog();
  }, [loadCatalog, hardware.ram_gb, hardware.kvm_available]);

  const categories = useMemo(() => {
    if (!hubState) return ["Semua"];
    const unique = Array.from(new Set(hubState.apps.map((a) => a.category)));
    return ["Semua", ...unique];
  }, [hubState]);

  const filteredApps = useMemo(() => {
    if (!hubState) return [];
    if (category === "Semua") return hubState.apps;
    return hubState.apps.filter((a) => a.category === category);
  }, [hubState, category]);

  const executeInstall = async (app: AppCatalogItem, physicalNonce?: string) => {
    setInstallingId(app.id);
    try {
      const result = await liraiIpc.installApp(
        app.id,
        app.bridge,
        physicalNonce,
      );
      if (result.blocked_by_hardware_gate) {
        setWinboatGateMessage(result.message);
        onNotify({
          kind: "warning",
          title: "WinBoat Diblokir Hardware Gate (RAM < 16 GB)",
          detail:
            "Disarankan memakai LibreOffice, OnlyOffice, atau Microsoft Word Web.",
        });
        return;
      }
      await loadCatalog();
      onNotify({
        kind: "success",
        title: "Instalasi Selesai",
        detail: result.message,
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Instalasi Gagal",
        detail: String(err),
      });
    } finally {
      setInstallingId(null);
    }
  };

  const handleInstallClick = (app: AppCatalogItem) => {
    if (app.requires_16gb_kvm && hubState && !hubState.winboat_allowed) {
      void executeInstall(app);
      return;
    }
    if (app.bridge === "pacman" || app.ring_level === 3) {
      setRing3PendingApp(app);
      return;
    }
    void executeInstall(app);
  };

  const handleInstallAlternative = async (altId: string) => {
    if (!hubState) return;
    if (altId === "Microsoft Word Web") {
      setWinboatGateMessage(null);
      onNotify({
        kind: "info",
        title: "Membuka Microsoft Word Web",
        detail: "Pin PWA Word Web ditambahkan ke Floating Glass Dock (0 MB VM).",
      });
      return;
    }
    const target = hubState.apps.find((a) => a.id === altId);
    setWinboatGateMessage(null);
    if (target) {
      await executeInstall(target);
    }
  };

  const getBridgeBadgeColor = (bridge: string) => {
    switch (bridge) {
      case "flatpak":
        return "bg-sky-500/15 text-sky-200 border-sky-400/35";
      case "pacman":
        return "bg-indigo-500/15 text-indigo-200 border-indigo-400/35";
      case "proton":
        return "bg-purple-500/15 text-purple-200 border-purple-400/35";
      case "bottles":
        return "bg-amber-500/15 text-amber-200 border-amber-400/35";
      case "winboat":
        return "bg-rose-500/15 text-rose-200 border-rose-400/35";
      case "waydroid":
        return "bg-emerald-500/15 text-emerald-200 border-emerald-400/35";
      default:
        return "bg-slate-800 text-slate-300 border-slate-700";
    }
  };

  if (!hubState) {
    return (
      <div className="glass-card p-10 text-center text-sm text-slate-400">
        Memuat Universal App Hub...
      </div>
    );
  }

  return (
    <div className="space-y-5 pb-8">
      {/* Top Bridges Strip */}
      <div className="glass-card p-5 space-y-4">
        <div className="flex flex-col md:flex-row md:items-center justify-between gap-2">
          <div>
            <h1 className="text-xl font-semibold text-white flex items-center gap-2">
              <Box className="w-5 h-5 text-sky-400" />
              Universal App Hub
            </h1>
            <p className="text-xs text-slate-300 mt-0.5">
              Satu katalog terpadu untuk Flatpak, Arch pacman (Ring 3), Steam +
              Proton + GameMode, Bottles, WinBoat, dan Waydroid Android.
            </p>
          </div>
          <span className="badge-pill bg-slate-800/90 text-slate-200 border-slate-700 self-start">
            <Cpu className="w-3.5 h-3.5 text-sky-400" />
            Host: {hardware.ram_gb} GB RAM •{" "}
            {hardware.kvm_available ? "/dev/kvm ✓" : "/dev/kvm ✗"} •{" "}
            {hardware.binder_linux_available
              ? "linux-zen binder ✓"
              : "no binder"}
          </span>
        </div>

        <div className="grid grid-cols-2 md:grid-cols-3 xl:grid-cols-6 gap-2.5">
          {hubState.bridges.map((b) => (
            <div
              key={b.bridge_name}
              className="rounded-xl bg-slate-950/65 border border-slate-800/90 p-3 space-y-1.5"
            >
              <div className="flex items-center justify-between gap-1">
                <span className="text-xs font-semibold text-white truncate">
                  {b.display_name.split(" ")[0]}
                </span>
                <span
                  className={`h-2 w-2 rounded-full ${
                    b.is_installed ? "bg-emerald-400" : "bg-slate-600"
                  }`}
                />
              </div>
              <div className="text-[11px] text-sky-200/90 truncate">
                {b.badge_text}
              </div>
              <div className="text-[10px] text-slate-400 truncate">
                {b.storage_note}
              </div>
            </div>
          ))}
        </div>
      </div>

      {/* Hardware Gates & Runtime Status Row: WinBoat Gate + Waydroid linux-zen + Creator Auto-Yield */}
      <div className="grid grid-cols-1 xl:grid-cols-3 gap-4">
        {/* WinBoat Hard Gate Card */}
        <div
          className={`glass-card p-4 space-y-2.5 ${
            hubState.winboat_allowed
              ? "border-emerald-500/35"
              : "border-amber-500/45 bg-amber-950/15"
          }`}
        >
          <div className="flex items-center justify-between">
            <span className="text-xs font-semibold text-white flex items-center gap-1.5">
              {hubState.winboat_allowed ? (
                <CheckCircle2 className="w-4 h-4 text-emerald-400" />
              ) : (
                <Lock className="w-4 h-4 text-amber-400" />
              )}
              WinBoat Hardware Gate
            </span>
            <span
              className={`badge-pill ${
                hubState.winboat_allowed
                  ? "bg-emerald-500/15 text-emerald-200 border-emerald-400/35"
                  : "bg-amber-500/20 text-amber-200 border-amber-400/40"
              }`}
            >
              {hubState.winboat_allowed
                ? "16 GB + KVM Siap"
                : "Terkunci (< 16 GB RAM)"}
            </span>
          </div>

          {hubState.winboat_allowed ? (
            <p className="text-xs text-slate-300 leading-relaxed">
              Perangkat memenuhi syarat mutlak{" "}
              <strong className="text-emerald-300">
                RAM ≥ 16 GB ({hardware.ram_gb} GB) + /dev/kvm aktif
              </strong>
              . Microsoft Word/Excel via WinBoat (+25–40 GB) dapat dipasang
              secara on-demand.
            </p>
          ) : (
            <div className="space-y-2">
              <p className="text-xs text-amber-100/90 leading-relaxed">
                {hubState.winboat_block_reason}
              </p>
              <div className="flex flex-wrap gap-1.5">
                <button
                  onClick={() =>
                    handleInstallAlternative("org.libreoffice.LibreOffice")
                  }
                  className="px-2.5 py-1 rounded-lg bg-emerald-500/20 border border-emerald-400/40 text-[11px] font-medium text-emerald-200 hover:bg-emerald-500/30"
                >
                  Pakai LibreOffice
                </button>
                <button
                  onClick={() =>
                    handleInstallAlternative("org.onlyoffice.desktopeditors")
                  }
                  className="px-2.5 py-1 rounded-lg bg-sky-500/20 border border-sky-400/40 text-[11px] font-medium text-sky-200 hover:bg-sky-500/30"
                >
                  1-Klik OnlyOffice
                </button>
              </div>
            </div>
          )}
        </div>

        {/* Waydroid + linux-zen binder_linux Card */}
        <div className="glass-card p-4 space-y-2.5 border-emerald-500/30">
          <div className="flex items-center justify-between">
            <span className="text-xs font-semibold text-white flex items-center gap-1.5">
              <Smartphone className="w-4 h-4 text-emerald-400" />
              Waydroid Android Runtime
            </span>
            <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/35">
              linux-zen • binder_linux ✓
            </span>
          </div>
          <p className="text-xs text-slate-300 leading-relaxed">
            Kernel{" "}
            <code className="text-emerald-300 font-mono">
              {hardware.kernel_release}
            </code>{" "}
            membawa modul <code className="text-sky-300">binder_linux</code>{" "}
            bawaan tanpa kompilasi DKMS tambahan. Modul Android dipasang
            on-demand (+1,5 GB).
          </p>
          <div className="text-[11px] text-slate-400">
            Jendela Android tampil mulus di KDE KWin Minimal Wayland dengan
            akselerasi GPU langsung.
          </div>
        </div>

        {/* Creator Auto-Yield Status Card */}
        <div className="glass-card p-4 space-y-2.5 border-indigo-500/35">
          <div className="flex items-center justify-between">
            <span className="text-xs font-semibold text-white flex items-center gap-1.5">
              <Palette className="w-4 h-4 text-indigo-400" />
              Creator Auto-Yield Engine
            </span>
            <span
              className={`badge-pill ${
                simulatedCreatorApp
                  ? "bg-amber-500/20 text-amber-200 border-amber-400/40"
                  : "bg-indigo-500/15 text-indigo-200 border-indigo-400/35"
              }`}
            >
              {simulatedCreatorApp
                ? `YIELDING: ${simulatedCreatorApp}`
                : "Siaga Otomatis"}
            </span>
          </div>
          <p className="text-xs text-slate-300 leading-relaxed">
            Saat <strong>DaVinci Resolve, Blender, Krita, GIMP</strong>, atau{" "}
            <strong>Steam GameMode</strong> terbuka,{" "}
            <code className="text-indigo-300">vram_manager.rs</code> melepas
            VRAM AI & mematikan blur KWin otomatis.
          </p>
          <div className="flex flex-wrap items-center gap-1.5">
            {["DaVinci Resolve", "Blender", "Krita"].map((appName) => {
              const active = simulatedCreatorApp === appName;
              return (
                <button
                  key={appName}
                  onClick={() => {
                    const next = active ? null : appName;
                    setSimulatedCreatorApp(next);
                    onNotify({
                      kind: "info",
                      title: next
                        ? `Creator Auto-Yield Aktif (${next})`
                        : "Creator Auto-Yield Kembali Siaga",
                      detail: next
                        ? "VRAM AI dilepas & KWin blur dinonaktifkan untuk performa render 100%."
                        : "Blur KWin & model AI siap dimuat kembali saat dipanggil.",
                    });
                  }}
                  className={`px-2 py-1 rounded-lg text-[11px] border transition-all ${
                    active
                      ? "bg-amber-500/25 border-amber-400/50 text-amber-100"
                      : "bg-slate-900/80 border-slate-700 text-slate-300 hover:border-indigo-400/50"
                  }`}
                >
                  {active ? `● ${appName} (VRAM Yield)` : `Uji ${appName}`}
                </button>
              );
            })}
          </div>
        </div>
      </div>

      {/* Category Filter Tabs */}
      <div className="flex flex-wrap items-center gap-2">
        {categories.map((cat) => (
          <button
            key={cat}
            onClick={() => setCategory(cat)}
            className={`px-3.5 py-1.5 rounded-xl text-xs font-medium border transition-all ${
              category === cat
                ? "bg-sky-500/20 border-sky-400/50 text-sky-100"
                : "bg-slate-900/60 border-slate-800 text-slate-400 hover:text-slate-200 hover:border-slate-700"
            }`}
          >
            {cat}
          </button>
        ))}
      </div>

      {/* App Catalog Grid */}
      <div className="grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4">
        {filteredApps.map((app) => {
          const blockedWinboat =
            app.requires_16gb_kvm && !hubState.winboat_allowed;
          return (
            <div
              key={app.id}
              className={`glass-card p-5 flex flex-col justify-between ${
                blockedWinboat ? "border-amber-500/40" : ""
              }`}
            >
              <div>
                <div className="flex items-center justify-between gap-2 mb-2.5">
                  <span
                    className={`badge-pill uppercase ${getBridgeBadgeColor(app.bridge)}`}
                  >
                    {app.bridge === "proton" ? (
                      <Gamepad2 className="w-3 h-3" />
                    ) : app.bridge === "pacman" ? (
                      <Terminal className="w-3 h-3" />
                    ) : (
                      <Layers className="w-3 h-3" />
                    )}
                    {app.bridge}
                  </span>

                  <div className="flex items-center gap-1.5">
                    {app.ring_level === 3 && (
                      <span className="badge-pill bg-rose-500/15 text-rose-200 border-rose-400/35">
                        Ring 3
                      </span>
                    )}
                    <span className="text-[11px] font-mono text-slate-400">
                      {app.size_label}
                    </span>
                  </div>
                </div>

                <h3 className="text-base font-semibold text-white">
                  {app.name}
                </h3>
                <p className="text-xs text-slate-300 mt-1.5 leading-relaxed">
                  {app.description}
                </p>

                {/* Feature Tags */}
                <div className="flex flex-wrap gap-1.5 mt-3">
                  {app.creator_auto_yield && (
                    <span className="text-[10px] px-2 py-0.5 rounded-md bg-indigo-500/15 text-indigo-200 border border-indigo-400/25 inline-flex items-center gap-1">
                      <Zap className="w-3 h-3" />
                      Creator Auto-Yield
                    </span>
                  )}
                  {app.requires_binder_linux && (
                    <span className="text-[10px] px-2 py-0.5 rounded-md bg-emerald-500/15 text-emerald-200 border border-emerald-400/25">
                      linux-zen binder_linux ✓
                    </span>
                  )}
                  {app.requires_16gb_kvm && (
                    <span
                      className={`text-[10px] px-2 py-0.5 rounded-md border ${
                        blockedWinboat
                          ? "bg-amber-500/20 text-amber-200 border-amber-400/40"
                          : "bg-emerald-500/15 text-emerald-200 border-emerald-400/25"
                      }`}
                    >
                      Syarat: 16 GB RAM + /dev/kvm
                    </span>
                  )}
                </div>
              </div>

              <div className="mt-4 pt-3.5 border-t border-slate-800/80 flex items-center justify-between gap-2">
                <span className="text-[11px] font-mono text-slate-500 truncate">
                  {app.id}
                </span>
                {app.is_installed ? (
                  <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/35 shrink-0">
                    <CheckCircle2 className="w-3.5 h-3.5" />
                    Terpasang
                  </span>
                ) : blockedWinboat ? (
                  <button
                    onClick={() => handleInstallClick(app)}
                    className="btn-secondary py-1.5 px-3 text-xs border-amber-400/45 text-amber-200 shrink-0"
                  >
                    <AlertTriangle className="w-3.5 h-3.5" />
                    Lihat Gate 16 GB
                  </button>
                ) : (
                  <button
                    onClick={() => handleInstallClick(app)}
                    disabled={installingId === app.id}
                    className="btn-primary py-1.5 px-3.5 text-xs shrink-0"
                  >
                    <Download className="w-3.5 h-3.5" />
                    {installingId === app.id ? "Memasang..." : "Instal 1-Klik"}
                  </button>
                )}
              </div>
            </div>
          );
        })}
      </div>

      {/* Ring 3 Physical Confirmation Modal */}
      {ring3PendingApp && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/75 backdrop-blur-sm p-4">
          <div className="glass-panel rounded-2xl w-full max-w-md p-6 space-y-4 border-rose-500/45">
            <div className="flex items-start justify-between gap-3">
              <div className="flex items-start gap-3">
                <div className="p-2.5 rounded-xl bg-rose-500/20 text-rose-300">
                  <ShieldAlert className="w-5 h-5" />
                </div>
                <div>
                  <h3 className="text-base font-semibold text-white">
                    Konfirmasi Fisik Ring 3 (Privileged Install)
                  </h3>
                  <p className="text-xs text-slate-300 mt-1">
                    Pemasangan <strong>{ring3PendingApp.name}</strong> melalui{" "}
                    <code className="text-sky-300">
                      {ring3PendingApp.bridge}
                    </code>{" "}
                    dieksekusi oleh{" "}
                    <code className="text-rose-300">lirai-privileged</code>{" "}
                    setelah snapshot BTRFS RO dibuat.
                  </p>
                </div>
              </div>
              <button
                onClick={() => setRing3PendingApp(null)}
                className="text-slate-400 hover:text-white"
              >
                <X className="w-5 h-5" />
              </button>
            </div>

            <div className="rounded-xl bg-slate-950/75 border border-slate-800 p-3 text-xs space-y-1 font-mono text-slate-300">
              <div>socket: /run/lirai-sys/priv.sock</div>
              <div>app_id: {ring3PendingApp.id}</div>
              <div>bridge: {ring3PendingApp.bridge} (Ring 3)</div>
            </div>

            <div className="flex justify-end gap-2">
              <button
                onClick={() => setRing3PendingApp(null)}
                className="btn-secondary text-xs"
              >
                Tolak
              </button>
              <button
                onClick={() => {
                  const target = ring3PendingApp;
                  setRing3PendingApp(null);
                  void executeInstall(
                    target,
                    `nonce_human_click_${Date.now().toString(16)}`,
                  );
                }}
                className="btn-primary text-xs"
              >
                <Sparkles className="w-3.5 h-3.5" />
                Klik Fisik Setujui & Terbitkan Nonce
              </button>
            </div>
          </div>
        </div>
      )}

      {/* WinBoat 8GB Block & Alternative Suggestion Modal */}
      {winboatGateMessage && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/75 backdrop-blur-sm p-4">
          <div className="glass-panel rounded-2xl w-full max-w-lg p-6 space-y-4 border-amber-400/50">
            <div className="flex items-start justify-between gap-3">
              <div className="flex items-start gap-3">
                <div className="p-2.5 rounded-xl bg-amber-500/20 text-amber-300">
                  <AlertTriangle className="w-5 h-5" />
                </div>
                <div>
                  <h3 className="text-base font-semibold text-white">
                    WinBoat Diblokir Otomatis (Hardware Gate 16 GB + /dev/kvm)
                  </h3>
                  <p className="text-xs text-slate-300 mt-1.5 leading-relaxed">
                    {winboatGateMessage}
                  </p>
                </div>
              </div>
              <button
                onClick={() => setWinboatGateMessage(null)}
                className="text-slate-400 hover:text-white"
              >
                <X className="w-5 h-5" />
              </button>
            </div>

            <div className="rounded-xl bg-slate-950/70 border border-slate-800 p-3.5 space-y-2">
              <div className="text-xs font-medium text-emerald-300">
                Alternatif 1-Klik Ringan untuk Laptop {hardware.ram_gb} GB:
              </div>
              <div className="grid grid-cols-1 sm:grid-cols-3 gap-2">
                <button
                  onClick={() =>
                    handleInstallAlternative("org.libreoffice.LibreOffice")
                  }
                  className="btn-emerald text-xs py-2"
                >
                  LibreOffice
                </button>
                <button
                  onClick={() =>
                    handleInstallAlternative("org.onlyoffice.desktopeditors")
                  }
                  className="btn-primary text-xs py-2"
                >
                  OnlyOffice
                </button>
                <button
                  onClick={() => handleInstallAlternative("Microsoft Word Web")}
                  className="btn-secondary text-xs py-2"
                >
                  Word Web PWA
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
