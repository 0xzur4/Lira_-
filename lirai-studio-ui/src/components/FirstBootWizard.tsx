import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  Check,
  CheckCircle2,
  ChevronDown,
  Clock,
  Cpu,
  Disc3,
  Download,
  FolderOpen,
  Globe,
  HardDrive,
  MemoryStick,
  Pause,
  Play,
  PowerOff,
  RefreshCw,
  Search,
  ShieldCheck,
  Sparkles,
  Terminal,
  X,
  Zap,
} from "lucide-react";
import {
  ALL_TIMEZONE_OPTIONS,
  extractRegionFromTz,
  formatClockForTimezone,
  getZonesForRegion,
  INDONESIA_TIMEZONE_PRESETS,
  TIMEZONE_REGIONS,
  type TimezoneRegion,
} from "../data/timezones";
import { liraiIpc } from "../lib/ipc";
import type {
  AiModeInfo,
  DownloadStatus,
  HardwareScanResult,
  StudioTabId,
  ToastNotice,
} from "../types/lirai";

interface FirstBootWizardProps {
  hardware: HardwareScanResult;
  aiMode: AiModeInfo;
  activeTimezone: string;
  isLiveIso: boolean;
  onTimezoneApplied: (tz: string) => void;
  onHardwareRefresh: () => Promise<void>;
  onAiModeChange: (mode: AiModeInfo) => void;
  onNavigate: (tab: StudioTabId, options?: { openImportModal?: boolean }) => void;
  onNotify: (notice: Omit<ToastNotice, "id">) => void;
}

export const FirstBootWizard: React.FC<FirstBootWizardProps> = ({
  hardware,
  aiMode,
  activeTimezone,
  isLiveIso,
  onTimezoneApplied,
  onHardwareRefresh,
  onAiModeChange,
  onNavigate,
  onNotify,
}) => {
  const [scanning, setScanning] = useState(false);
  const [downloadState, setDownloadState] = useState<DownloadStatus | null>(
    null,
  );
  const [pureOsBusy, setPureOsBusy] = useState(false);
  const [launchingInstaller, setLaunchingInstaller] = useState(false);

  // Graphical Time Zone Picker state
  const [selectedTz, setSelectedTz] = useState<string>(activeTimezone);
  const [selectedRegion, setSelectedRegion] = useState<TimezoneRegion>(() =>
    extractRegionFromTz(activeTimezone),
  );
  const [citySearch, setCitySearch] = useState("");
  const [cityDropdownOpen, setCityDropdownOpen] = useState(false);
  const [applyingTz, setApplyingTz] = useState(false);
  const [nowDate, setNowDate] = useState<Date>(() => new Date());

  const tickTimerRef = useRef<number | null>(null);
  const cityDropdownRef = useRef<HTMLDivElement | null>(null);

  const pack = hardware.recommended_pack;
  const isTauri = liraiIpc.isTauri();

  // Sync local selection when activeTimezone arrives/changes from backend
  useEffect(() => {
    setSelectedTz(activeTimezone);
    setSelectedRegion(extractRegionFromTz(activeTimezone));
  }, [activeTimezone]);

  // Live 1-second clock preview tick
  useEffect(() => {
    const id = window.setInterval(() => setNowDate(new Date()), 1000);
    return () => window.clearInterval(id);
  }, []);

  // Close searchable city dropdown on outside click or Escape
  useEffect(() => {
    if (!cityDropdownOpen) return;
    const handlePointerDown = (e: MouseEvent) => {
      if (
        cityDropdownRef.current &&
        !cityDropdownRef.current.contains(e.target as Node)
      ) {
        setCityDropdownOpen(false);
      }
    };
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setCityDropdownOpen(false);
    };
    window.addEventListener("mousedown", handlePointerDown);
    window.addEventListener("keydown", handleKeyDown);
    return () => {
      window.removeEventListener("mousedown", handlePointerDown);
      window.removeEventListener("keydown", handleKeyDown);
    };
  }, [cityDropdownOpen]);

  // Regions & searchable city list (if search query typed, searches globally across all regions; otherwise shows selected region)
  const visibleZones = useMemo(() => {
    const q = citySearch.trim().toLowerCase();
    if (q) {
      return ALL_TIMEZONE_OPTIONS.filter((z) => z.searchText.includes(q));
    }
    return getZonesForRegion(selectedRegion);
  }, [selectedRegion, citySearch]);

  const selectedZoneMeta = useMemo(() => {
    return (
      ALL_TIMEZONE_OPTIONS.find((z) => z.tz === selectedTz) ?? {
        tz: selectedTz,
        region: extractRegionFromTz(selectedTz),
        cityLabel: selectedTz.split("/").slice(1).join(" / ") || selectedTz,
        searchText: selectedTz.toLowerCase(),
      }
    );
  }, [selectedTz]);

  const previewClock = useMemo(
    () => formatClockForTimezone(nowDate, selectedTz),
    [nowDate, selectedTz],
  );

  const handleRegionChange = (region: TimezoneRegion) => {
    setSelectedRegion(region);
    setCitySearch("");
    const zones = getZonesForRegion(region);
    if (zones.length > 0 && !zones.some((z) => z.tz === selectedTz)) {
      setSelectedTz(zones[0].tz);
    }
  };

  const handleSelectZone = (tz: string) => {
    setSelectedTz(tz);
    setSelectedRegion(extractRegionFromTz(tz));
    setCityDropdownOpen(false);
    setCitySearch("");
  };

  const handleApplyTimezone = async () => {
    setApplyingTz(true);
    try {
      const res = await liraiIpc.setTimezone(selectedTz);
      onTimezoneApplied(res.timezone);
      onNotify({
        kind: "success",
        title: `Zona Waktu Diterapkan: ${res.timezone}`,
        detail: res.message,
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal Menerapkan Zona Waktu",
        detail: String(err),
      });
    } finally {
      setApplyingTz(false);
    }
  };

  const handleLaunchCalamares = async () => {
    setLaunchingInstaller(true);
    try {
      const msg = await liraiIpc.launchCalamares();
      onNotify({
        kind: "success",
        title: "Calamares OS Installer Diluncurkan",
        detail: msg,
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal Meluncurkan Calamares",
        detail: String(err),
      });
    } finally {
      setLaunchingInstaller(false);
    }
  };

  useEffect(() => {
    if (
      downloadState &&
      (downloadState.status === "downloading" ||
        downloadState.status === "verifying_sha256")
    ) {
      tickTimerRef.current = window.setTimeout(async () => {
        try {
          const next = await liraiIpc.downloadModelAction(
            downloadState.model_id,
            "tick",
          );
          setDownloadState(next);
          if (next.status === "verified") {
            const updatedMode = await liraiIpc.selectActiveModel(
              next.model_id,
              false,
            );
            onAiModeChange(updatedMode);
            onNotify({
              kind: "success",
              title: "Paket AI Rekomendasi Aktif!",
              detail: `${pack.primary_model_name} terverifikasi SHA-256 & siap dipakai.`,
            });
          }
        } catch (err) {
          onNotify({
            kind: "error",
            title: "Gagal memperbarui unduhan",
            detail: String(err),
          });
        }
      }, 650);
    }
    return () => {
      if (tickTimerRef.current !== null) {
        window.clearTimeout(tickTimerRef.current);
      }
    };
  }, [downloadState, onAiModeChange, onNotify, pack.primary_model_name]);

  const handleRescan = async () => {
    setScanning(true);
    try {
      await onHardwareRefresh();
      onNotify({
        kind: "info",
        title: "Pemindaian Hardware Selesai",
        detail: `Terdeteksi ${hardware.ram_gb} GB RAM, ${hardware.cpu_cores} Core CPU, ${hardware.vram_gb} GB VRAM.`,
      });
    } finally {
      setScanning(false);
    }
  };

  const handleDownloadAction = async (
    action: "start" | "pause" | "resume" | "cancel",
  ) => {
    try {
      const next = await liraiIpc.downloadModelAction(
        pack.primary_model_id,
        action,
      );
      setDownloadState(action === "cancel" ? null : next);
      if (action === "start") {
        onNotify({
          kind: "info",
          title: "Memulai Unduhan Paket Rekomendasi",
          detail: `${pack.primary_model_name} (${pack.total_download_gb} GB) — mendukung Pause/Resume & SHA-256.`,
        });
      }
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Aksi unduhan gagal",
        detail: String(err),
      });
    }
  };

  const handlePureOsMode = async () => {
    setPureOsBusy(true);
    try {
      const nextMode = await liraiIpc.setAiEnabled(false);
      onAiModeChange(nextMode);
      onNotify({
        kind: "success",
        title: "Pure OS Mode (AI Off) Aktif",
        detail:
          "0 MB unduhan. lirai-brain & lirai-voice dimatikan (RAM idle <= 450 MB). Klik [Aktifkan AI] di TopBar kapan saja.",
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal mengaktifkan Pure OS Mode",
        detail: String(err),
      });
    } finally {
      setPureOsBusy(false);
    }
  };

  const profileBadgeColor =
    pack.profile_key === "workstation"
      ? "bg-indigo-500/20 text-indigo-200 border-indigo-400/40"
      : pack.profile_key === "standard"
        ? "bg-sky-500/20 text-sky-200 border-sky-400/40"
        : "bg-emerald-500/20 text-emerald-200 border-emerald-400/40";

  const tzIsSaved = selectedTz === activeTimezone;

  return (
    <div className="space-y-5 pb-8">
      {/* Live ISO Calamares Installer Banner */}
      {isLiveIso && (
        <div className="glass-card p-5 border-emerald-400/45 bg-gradient-to-r from-emerald-950/35 via-sky-950/30 to-indigo-950/30 relative overflow-hidden">
          <div className="absolute -right-12 -top-12 h-40 w-40 rounded-full bg-emerald-400/15 blur-3xl pointer-events-none" />
          <div className="flex flex-col lg:flex-row lg:items-center justify-between gap-4 relative">
            <div className="flex items-start gap-3.5">
              <div className="p-3 rounded-2xl bg-emerald-500/20 border border-emerald-400/40 text-emerald-300 shrink-0 shadow-glow-emerald">
                <Disc3 className="w-6 h-6" />
              </div>
              <div>
                <div className="flex flex-wrap items-center gap-2 mb-1">
                  <span className="badge-pill bg-emerald-500/20 text-emerald-200 border-emerald-400/45">
                    LIVE ISO MODE
                  </span>
                  {!isTauri && (
                    <span className="badge-pill bg-slate-800/80 text-slate-300 border-slate-700">
                      Preview Live Banner
                    </span>
                  )}
                  <span className="badge-pill bg-sky-500/15 text-sky-200 border-sky-400/35">
                    5 Subvolume BTRFS + LUKS2
                  </span>
                </div>
                <h2 className="text-base font-semibold text-white">
                  Instal Lirai OS v2.1 Permanen ke SSD / Disk Anda
                </h2>
                <p className="text-xs text-slate-300 mt-0.5 max-w-2xl leading-relaxed">
                  Luncurkan installer grafis <strong>Calamares</strong> untuk
                  memasang <code>linux-zen</code>, 5 subvolume BTRFS
                  anti-ransomware, dan peta zona waktu grafis ke disk Anda —
                  atau coba desktop Live ini langsung.
                </p>
              </div>
            </div>

            <button
              onClick={handleLaunchCalamares}
              disabled={launchingInstaller}
              className="btn-primary py-2.5 px-5 shrink-0 self-start lg:self-center shadow-glow"
            >
              <HardDrive className="w-4 h-4" />
              {launchingInstaller
                ? "Membuka Calamares..."
                : "Instal Lirai OS ke Disk (Calamares)"}
            </button>
          </div>
        </div>
      )}

      {/* Graphical Time Zone Picker Card (No Manual Text Typing!) */}
      <div className="glass-card p-5 border-sky-400/35 relative z-20">
        <div className="flex flex-col md:flex-row md:items-center justify-between gap-3 mb-4">
          <div className="flex items-start gap-3">
            <div className="p-2.5 rounded-xl bg-sky-500/15 border border-sky-400/35 text-sky-300 shrink-0">
              <Globe className="w-5 h-5" />
            </div>
            <div>
              <div className="flex flex-wrap items-center gap-2">
                <h2 className="text-base font-semibold text-white">
                  Zona Waktu (Time Zone)
                </h2>
                <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/35 font-mono">
                  Aktif: {activeTimezone}
                </span>
              </div>
              <p className="text-xs text-slate-300 mt-0.5">
                Pilih cepat zona Indonesia atau pilih Region &amp; Kota secara
                visual — tanpa perlu mengetik teks manual.
              </p>
            </div>
          </div>

          {/* Quick 1-click Indonesia Presets */}
          <div className="flex flex-wrap items-center gap-2">
            {INDONESIA_TIMEZONE_PRESETS.map((preset) => {
              const isSelected = selectedTz === preset.tz;
              return (
                <button
                  key={preset.id}
                  type="button"
                  onClick={() => handleSelectZone(preset.tz)}
                  className={`px-3 py-1.5 rounded-xl text-xs font-medium border transition-all inline-flex items-center gap-1.5 ${
                    isSelected
                      ? "bg-sky-500/25 border-sky-400/65 text-white shadow-glow"
                      : "bg-slate-950/65 border-slate-700/70 text-slate-300 hover:border-sky-400/45 hover:text-white"
                  }`}
                >
                  {isSelected && <Check className="w-3.5 h-3.5 text-sky-300" />}
                  <span>{preset.label}</span>
                </button>
              );
            })}
          </div>
        </div>

        {/* Region Dropdown + Searchable City Dropdown + Live Formatted Clock Preview */}
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-4 items-stretch">
          {/* Region Dropdown */}
          <div className="lg:col-span-3 flex flex-col justify-center">
            <label
              htmlFor="lirai-tz-region"
              className="block text-[11px] font-medium text-slate-400 mb-1.5"
            >
              Region (Wilayah)
            </label>
            <div className="relative">
              <select
                id="lirai-tz-region"
                value={selectedRegion}
                onChange={(e) =>
                  handleRegionChange(e.target.value as TimezoneRegion)
                }
                className="glass-input w-full appearance-none pr-9 font-medium text-slate-100 cursor-pointer"
              >
                {TIMEZONE_REGIONS.map((region) => (
                  <option
                    key={region}
                    value={region}
                    className="bg-slate-900 text-slate-100"
                  >
                    {region}
                  </option>
                ))}
              </select>
              <ChevronDown className="w-4 h-4 text-slate-400 pointer-events-none absolute right-3 top-1/2 -translate-y-1/2" />
            </div>
          </div>

          {/* Searchable Visual City/Zone Dropdown */}
          <div
            className="lg:col-span-5 flex flex-col justify-center relative"
            ref={cityDropdownRef}
          >
            <label className="block text-[11px] font-medium text-slate-400 mb-1.5">
              Kota / Zona IANA (Klik untuk Cari &amp; Pilih)
            </label>
            <button
              type="button"
              onClick={() => setCityDropdownOpen((open) => !open)}
              className="glass-input w-full flex items-center justify-between gap-2 text-left cursor-pointer hover:border-sky-400/60"
              aria-expanded={cityDropdownOpen}
              aria-haspopup="listbox"
            >
              <div className="min-w-0 flex items-center gap-2">
                <span className="font-medium text-white truncate">
                  {selectedZoneMeta.cityLabel}
                </span>
                <span className="text-[11px] font-mono text-sky-300/90 truncate">
                  ({selectedTz})
                </span>
              </div>
              <ChevronDown
                className={`w-4 h-4 text-slate-400 shrink-0 transition-transform ${
                  cityDropdownOpen ? "rotate-180 text-sky-300" : ""
                }`}
              />
            </button>

            {cityDropdownOpen && (
              <div className="absolute left-0 right-0 top-full mt-2 z-50 rounded-2xl bg-slate-950/95 backdrop-blur-xl border border-sky-400/40 shadow-2xl overflow-hidden">
                <div className="p-2.5 border-b border-slate-800 relative">
                  <Search className="w-3.5 h-3.5 text-slate-400 absolute left-5 top-1/2 -translate-y-1/2" />
                  <input
                    type="text"
                    value={citySearch}
                    onChange={(e) => setCitySearch(e.target.value)}
                    placeholder="Cari kota di semua wilayah (misal: Jakarta, Tokyo, London)..."
                    autoFocus
                    className="w-full rounded-xl bg-slate-900/90 border border-slate-700/70 pl-8 pr-3 py-1.5 text-xs text-white placeholder-slate-400 focus:outline-none focus:border-sky-400/70"
                  />
                </div>
                <div
                  role="listbox"
                  className="max-h-56 overflow-y-auto divide-y divide-slate-800/60"
                >
                  {visibleZones.length === 0 ? (
                    <div className="px-3.5 py-4 text-xs text-slate-400 text-center">
                      Tidak ada kota yang cocok dengan &quot;{citySearch}&quot;.
                    </div>
                  ) : (
                    visibleZones.map((zone) => {
                      const active = zone.tz === selectedTz;
                      return (
                        <button
                          key={zone.tz}
                          type="button"
                          role="option"
                          aria-selected={active}
                          onClick={() => handleSelectZone(zone.tz)}
                          className={`w-full px-3.5 py-2 text-left text-xs flex items-center justify-between gap-2 transition-colors ${
                            active
                              ? "bg-sky-500/20 text-white"
                              : "text-slate-200 hover:bg-slate-800/80"
                          }`}
                        >
                          <div className="min-w-0">
                            <span className="font-medium">
                              {zone.cityLabel}
                            </span>
                            <span className="ml-2 font-mono text-[11px] text-slate-400">
                              {zone.tz}
                            </span>
                          </div>
                          {active && (
                            <Check className="w-3.5 h-3.5 text-sky-300 shrink-0" />
                          )}
                        </button>
                      );
                    })
                  )}
                </div>
              </div>
            )}
          </div>

          {/* Live Clock Preview + Apply Button */}
          <div className="lg:col-span-4 rounded-xl bg-slate-950/70 border border-slate-800/90 px-4 py-3 flex items-center justify-between gap-3">
            <div className="min-w-0">
              <div className="flex items-center gap-1.5 text-[11px] text-slate-400">
                <Clock className="w-3.5 h-3.5 text-sky-400 shrink-0" />
                <span>Pratinjau Jam ({previewClock.offsetLabel})</span>
              </div>
              <div className="text-xl font-bold font-mono tabular-nums text-white tracking-tight mt-0.5">
                {previewClock.time}
              </div>
              <div className="text-[11px] text-slate-400 truncate">
                {previewClock.date}
              </div>
            </div>

            <button
              type="button"
              onClick={handleApplyTimezone}
              disabled={applyingTz}
              className={
                tzIsSaved
                  ? "btn-emerald py-2 px-3.5 text-xs shrink-0"
                  : "btn-primary py-2 px-3.5 text-xs shrink-0"
              }
            >
              {applyingTz ? (
                "Menerapkan..."
              ) : tzIsSaved ? (
                <>
                  <CheckCircle2 className="w-3.5 h-3.5" />
                  Terapkan Zona Waktu
                </>
              ) : (
                "Terapkan Zona Waktu"
              )}
            </button>
          </div>
        </div>
      </div>

      {/* Hero Header & Live Hardware Scan */}
      <div className="glass-card p-6 relative overflow-hidden">
        <div className="absolute -right-16 -top-16 h-56 w-56 rounded-full bg-sky-500/15 blur-3xl pointer-events-none" />
        <div className="flex flex-col lg:flex-row lg:items-center lg:justify-between gap-4 relative">
          <div>
            <div className="flex flex-wrap items-center gap-2 mb-2">
              <span className="badge-pill bg-sky-500/15 text-sky-200 border-sky-400/35">
                <Sparkles className="w-3.5 h-3.5" />
                First-Boot AI Setup Wizard
              </span>
              <span className="badge-pill bg-slate-800/80 text-slate-300 border-slate-700">
                100% Gratis &amp; Tanpa Paywall
              </span>
              <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/35">
                Model AI Tidak Dipaksa di .ISO
              </span>
            </div>
            <h1 className="text-2xl font-semibold tracking-tight text-white">
              Selamat Datang di Lirai OS v2.1 — Pilih Pengalaman AI Anda
            </h1>
            <p className="text-sm text-slate-300 mt-1.5 max-w-3xl">
              Sistem telah memindai spesifikasi PC Anda secara otomatis. Pilih{" "}
              <strong className="text-white">Rekomendasi Otomatis</strong>,{" "}
              <strong className="text-white">Cari/Import Model Sendiri</strong>,
              atau{" "}
              <strong className="text-white">
                Lanjut Tanpa AI (Pure OS Mode)
              </strong>{" "}
              — seluruh pilihan bebas diubah kapan saja.
            </p>
          </div>
          <button
            onClick={handleRescan}
            disabled={scanning}
            className="btn-secondary shrink-0 self-start lg:self-center"
          >
            <RefreshCw
              className={`w-4 h-4 ${scanning ? "animate-spin" : ""}`}
            />
            {scanning ? "Memindai..." : "Pindai Ulang Hardware"}
          </button>
        </div>

        {/* Live Hardware Scan Telemetry Grid */}
        <div className="grid grid-cols-1 sm:grid-cols-2 xl:grid-cols-4 gap-3.5 mt-5">
          <div className="rounded-xl bg-slate-950/60 border border-slate-800/80 p-3.5">
            <div className="flex items-center justify-between text-xs text-slate-400">
              <span>Memori Fisik (RAM)</span>
              <MemoryStick className="w-4 h-4 text-sky-400" />
            </div>
            <div className="text-xl font-semibold text-white mt-1">
              {hardware.ram_gb} GB RAM
            </div>
            <div className="text-xs text-slate-400 mt-0.5">
              Profil cocok:{" "}
              <span className="text-sky-300 font-medium uppercase">
                {hardware.recommended_profile}
              </span>
            </div>
          </div>

          <div className="rounded-xl bg-slate-950/60 border border-slate-800/80 p-3.5">
            <div className="flex items-center justify-between text-xs text-slate-400">
              <span>Prosesor (CPU)</span>
              <Cpu className="w-4 h-4 text-indigo-400" />
            </div>
            <div
              className="text-sm font-semibold text-white mt-1.5 truncate"
              title={hardware.cpu_model}
            >
              {hardware.cpu_model}
            </div>
            <div className="text-xs text-slate-400 mt-1">
              {hardware.cpu_cores} Logical Cores •{" "}
              {hardware.kvm_available ? "/dev/kvm ✓" : "/dev/kvm ✗"}
            </div>
          </div>

          <div className="rounded-xl bg-slate-950/60 border border-slate-800/80 p-3.5">
            <div className="flex items-center justify-between text-xs text-slate-400">
              <span>GPU &amp; VRAM</span>
              <Zap className="w-4 h-4 text-amber-400" />
            </div>
            <div
              className="text-sm font-semibold text-white mt-1.5 truncate"
              title={hardware.gpu_name}
            >
              {hardware.gpu_name}
            </div>
            <div className="text-xs text-slate-400 mt-1">
              VRAM Terdeteksi:{" "}
              <span className="text-amber-300 font-medium">
                {hardware.vram_gb} GB
              </span>
            </div>
          </div>

          <div className="rounded-xl bg-slate-950/60 border border-slate-800/80 p-3.5">
            <div className="flex items-center justify-between text-xs text-slate-400">
              <span>Penyimpanan &amp; Kernel</span>
              <HardDrive className="w-4 h-4 text-emerald-400" />
            </div>
            <div className="text-xl font-semibold text-white mt-1">
              {hardware.ssd_free_gb} GB Bebas
            </div>
            <div className="text-xs text-slate-400 mt-0.5 truncate">
              {hardware.storage_type} •{" "}
              {hardware.binder_linux_available
                ? "linux-zen + binder ✓"
                : hardware.kernel_release}
            </div>
          </div>
        </div>
      </div>

      {/* 3 Free Choices Grid */}
      <div className="grid grid-cols-1 xl:grid-cols-3 gap-5">
        {/* Choice 1: Auto-Matched Hardware Recommendation */}
        <div className="glass-card p-5 flex flex-col justify-between border-sky-400/45 bg-gradient-to-b from-sky-950/25 via-slate-900/65 to-slate-900/75">
          <div>
            <div className="flex items-center justify-between gap-2 mb-3">
              <span className="badge-pill bg-sky-500/20 text-sky-200 border-sky-400/40">
                Opsi 1 • Paling Praktis
              </span>
              <span className={`badge-pill ${profileBadgeColor}`}>
                {pack.profile_key.toUpperCase()} PACK
              </span>
            </div>

            <h2 className="text-lg font-semibold text-white">
              Rekomendasi Otomatis Sesuai Spek PC
            </h2>
            <p className="text-xs text-slate-300 mt-1">
              Terdeteksi{" "}
              <strong className="text-white">
                RAM {hardware.ram_gb} GB, {hardware.cpu_cores}-Core, VRAM{" "}
                {hardware.vram_gb} GB
              </strong>{" "}
              — disarankan{" "}
              <strong className="text-sky-300">{pack.profile_label}</strong>.
            </p>

            {/* Matched Pack Breakdown */}
            <div className="mt-4 space-y-2 rounded-xl bg-slate-950/65 border border-slate-800/80 p-3.5 text-xs">
              <div className="flex justify-between gap-2">
                <span className="text-slate-400">Otak Utama</span>
                <span className="text-slate-100 font-medium text-right">
                  {pack.primary_model_name}
                </span>
              </div>
              {pack.draft_model_name && (
                <div className="flex justify-between gap-2">
                  <span className="text-slate-400">Speculative Draft</span>
                  <span className="text-sky-200 font-medium text-right">
                    {pack.draft_model_name}
                  </span>
                </div>
              )}
              <div className="flex justify-between gap-2">
                <span className="text-slate-400">Visual Tier 3</span>
                <span className="text-slate-200 text-right">
                  {pack.vision_model_name}
                </span>
              </div>
              <div className="flex justify-between gap-2">
                <span className="text-slate-400">Suara (CPU)</span>
                <span className="text-slate-200 text-right">
                  {pack.voice_stack}
                </span>
              </div>
              <div className="flex justify-between gap-2">
                <span className="text-slate-400">Memori Semantik</span>
                <span className="text-slate-200 text-right">
                  {pack.embedding_model}
                </span>
              </div>
              <div className="pt-2 border-t border-slate-800 flex items-center justify-between">
                <span className="text-slate-400">Total Unduhan / Respon</span>
                <span className="font-semibold text-emerald-300">
                  ~{pack.total_download_gb} GB • {pack.expected_voice_latency_ms}
                </span>
              </div>
            </div>

            <p className="text-xs text-slate-400 mt-3 leading-relaxed">
              {pack.notes}
            </p>

            {/* llama-server command preview */}
            <div className="mt-3 rounded-lg bg-slate-950/80 border border-slate-800 p-2.5">
              <div className="flex items-center gap-1.5 text-[11px] text-slate-400 mb-1">
                <Terminal className="w-3 h-3 text-sky-400" />
                <span>Profil Eksekusi llama-server</span>
              </div>
              <code className="block font-mono text-[11px] text-sky-200/90 break-all leading-relaxed">
                {pack.llama_args_preview}
              </code>
            </div>
          </div>

          {/* Download Progress + Pause/Resume + SHA-256 Verification Bar */}
          <div className="mt-5 space-y-3">
            {downloadState ? (
              <div className="rounded-xl bg-slate-950/80 border border-sky-500/35 p-3.5 space-y-2.5">
                <div className="flex items-center justify-between text-xs">
                  <span className="font-medium text-sky-200">
                    {downloadState.status === "verified"
                      ? "SHA-256 Terverifikasi ✓"
                      : downloadState.status === "verifying_sha256"
                        ? "Memverifikasi Checksum SHA-256..."
                        : downloadState.status === "paused"
                          ? "Unduhan Dijeda"
                          : "Mengunduh Paket..."}
                  </span>
                  <span className="font-mono text-slate-300">
                    {Math.round(downloadState.progress_percent)}%
                  </span>
                </div>

                {/* Download Progress Bar */}
                <div className="h-2 rounded-full bg-slate-800 overflow-hidden">
                  <div
                    className={`h-full transition-all duration-500 rounded-full ${
                      downloadState.status === "verified"
                        ? "bg-emerald-400"
                        : downloadState.status === "paused"
                          ? "bg-amber-400"
                          : "bg-gradient-to-r from-sky-400 to-indigo-400"
                    }`}
                    style={{ width: `${downloadState.progress_percent}%` }}
                  />
                </div>

                <div className="flex items-center justify-between text-[11px] text-slate-400">
                  <span>
                    {downloadState.downloaded_mb} / {downloadState.total_mb} MB
                  </span>
                  <span>
                    {downloadState.speed_mbps > 0
                      ? `${downloadState.speed_mbps.toFixed(1)} MB/s`
                      : downloadState.status === "paused"
                        ? "Siap Resume"
                        : "SHA-256 Check"}
                  </span>
                </div>

                {/* SHA-256 Verification Bar */}
                <div className="rounded-lg bg-slate-900/90 border border-slate-800 px-2.5 py-2 space-y-1.5">
                  <div className="flex items-center justify-between text-[11px]">
                    <span className="flex items-center gap-1.5 text-slate-300">
                      <ShieldCheck
                        className={`w-3.5 h-3.5 ${
                          downloadState.sha256_verified
                            ? "text-emerald-400"
                            : downloadState.status === "verifying_sha256"
                              ? "text-sky-400 animate-pulse"
                              : "text-slate-500"
                        }`}
                      />
                      Verifikasi Integritas SHA-256
                    </span>
                    <span
                      className={
                        downloadState.sha256_verified
                          ? "text-emerald-300 font-medium"
                          : "text-slate-400"
                      }
                    >
                      {downloadState.sha256_verified
                        ? "COCOK 100%"
                        : downloadState.status === "verifying_sha256"
                          ? "Menghitung hash..."
                          : "Menunggu 100%"}
                    </span>
                  </div>
                  <div className="h-1.5 rounded-full bg-slate-800 overflow-hidden">
                    <div
                      className={`h-full transition-all duration-500 ${
                        downloadState.sha256_verified
                          ? "bg-emerald-400 w-full"
                          : downloadState.status === "verifying_sha256"
                            ? "bg-sky-400 w-2/3 animate-pulse"
                            : "w-0"
                      }`}
                    />
                  </div>
                  <div className="font-mono text-[10px] text-slate-500 truncate">
                    sha256: {downloadState.sha256_expected}
                  </div>
                </div>

                <div className="flex items-center gap-2 pt-1">
                  {downloadState.status === "downloading" && (
                    <button
                      onClick={() => handleDownloadAction("pause")}
                      className="btn-secondary flex-1 py-1.5 text-xs"
                    >
                      <Pause className="w-3.5 h-3.5" />
                      Pause
                    </button>
                  )}
                  {downloadState.status === "paused" && (
                    <button
                      onClick={() => handleDownloadAction("resume")}
                      className="btn-primary flex-1 py-1.5 text-xs"
                    >
                      <Play className="w-3.5 h-3.5" />
                      Resume
                    </button>
                  )}
                  {downloadState.status !== "verified" && (
                    <button
                      onClick={() => handleDownloadAction("cancel")}
                      className="btn-danger py-1.5 px-3 text-xs"
                      title="Batalkan Unduhan"
                    >
                      <X className="w-3.5 h-3.5" />
                    </button>
                  )}
                  {downloadState.status === "verified" && (
                    <button
                      onClick={() => onNavigate("models")}
                      className="btn-emerald flex-1 py-1.5 text-xs"
                    >
                      <CheckCircle2 className="w-3.5 h-3.5" />
                      Kelola di Model Browser
                    </button>
                  )}
                </div>
              </div>
            ) : (
              <button
                onClick={() => handleDownloadAction("start")}
                className="btn-primary w-full py-2.5"
              >
                <Download className="w-4 h-4" />
                Unduh &amp; Aktifkan (~{pack.total_download_gb} GB)
              </button>
            )}
          </div>
        </div>

        {/* Choice 2: Custom Model Browser / Local GGUF Import */}
        <div className="glass-card p-5 flex flex-col justify-between">
          <div>
            <div className="flex items-center justify-between gap-2 mb-3">
              <span className="badge-pill bg-indigo-500/20 text-indigo-200 border-indigo-400/40">
                Opsi 2 • Fleksibel Penuh
              </span>
              <span className="badge-pill bg-slate-800/80 text-slate-300 border-slate-700">
                Hugging Face + GGUF Lokal
              </span>
            </div>

            <h2 className="text-lg font-semibold text-white">
              Cari &amp; Pilih Model Sendiri
            </h2>
            <p className="text-xs text-slate-300 mt-1 leading-relaxed">
              Jelajahi katalog model GGUF/ONNX langsung dari Hugging Face atau
              impor file <code className="text-sky-300">.gguf</code> lokal dari
              Flashdisk/Hardisk tanpa kuota internet besar.
            </p>

            {/* Real-time Compatibility Legend */}
            <div className="mt-4 space-y-2.5 rounded-xl bg-slate-950/65 border border-slate-800/80 p-3.5">
              <div className="text-xs font-medium text-slate-200">
                Lencana Kecocokan Hardware Real-Time:
              </div>
              <div className="space-y-2 text-xs">
                <div className="flex items-start gap-2">
                  <span className="shrink-0">🟢</span>
                  <div>
                    <span className="text-emerald-300 font-medium">
                      Lancar di RAM/VRAM Anda
                    </span>
                    <p className="text-slate-400 text-[11px]">
                      Estimasi tok/s &amp; RAM ditampilkan jujur, respon &lt;
                      350 ms.
                    </p>
                  </div>
                </div>
                <div className="flex items-start gap-2">
                  <span className="shrink-0">🟡</span>
                  <div>
                    <span className="text-amber-300 font-medium">
                      Jalan via SSD Streaming (--mmap)
                    </span>
                    <p className="text-slate-400 text-[11px]">
                      Memakai offload NVMe/CPU dengan catatan jeda awal saat
                      pindah topik.
                    </p>
                  </div>
                </div>
                <div className="flex items-start gap-2">
                  <span className="shrink-0">🔴</span>
                  <div>
                    <span className="text-rose-300 font-medium">
                      Terlalu Berat untuk Perangkat Ini
                    </span>
                    <p className="text-slate-400 text-[11px]">
                      Peringatan OOM jelas (tetap bisa dipaksa dengan Expert
                      Override).
                    </p>
                  </div>
                </div>
              </div>
            </div>

            <div className="mt-3 rounded-xl bg-indigo-950/30 border border-indigo-500/25 p-3 text-xs text-indigo-100/90">
              <strong>Modular:</strong> Bebas pilih LLM teks saja tanpa Suara,
              Vision on-demand saja, atau sambungkan ke{" "}
              <strong>Cloud API / LAN Offload</strong> (PC RTX lain di Wi-Fi)
              tanpa unduh model lokal.
            </div>
          </div>

          <div className="mt-5 space-y-2.5">
            <button
              onClick={() => onNavigate("models")}
              className="btn-secondary w-full py-2.5 border-indigo-400/40 hover:border-indigo-300/60"
            >
              <Search className="w-4 h-4 text-indigo-300" />
              Buka Custom Model Browser
            </button>
            <button
              onClick={() => onNavigate("models", { openImportModal: true })}
              className="btn-secondary w-full py-2 text-xs"
            >
              <FolderOpen className="w-4 h-4 text-sky-300" />
              Import .gguf Lokal dari Disk / USB
            </button>
          </div>
        </div>

        {/* Choice 3: Pure OS Mode (AI Off) */}
        <div
          className={`glass-card p-5 flex flex-col justify-between ${
            !aiMode.ai_enabled
              ? "border-emerald-400/55 bg-gradient-to-b from-emerald-950/25 to-slate-900/75"
              : ""
          }`}
        >
          <div>
            <div className="flex items-center justify-between gap-2 mb-3">
              <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/35">
                Opsi 3 • 0 MB Unduhan
              </span>
              {!aiMode.ai_enabled && (
                <span className="badge-pill bg-emerald-500/25 text-emerald-100 border-emerald-400/50">
                  <CheckCircle2 className="w-3.5 h-3.5" />
                  Sedang Aktif
                </span>
              )}
            </div>

            <h2 className="text-lg font-semibold text-white">
              Lanjut Tanpa AI (Pure OS Mode / AI Off)
            </h2>
            <p className="text-xs text-slate-300 mt-1 leading-relaxed">
              Gunakan Lirai OS sebagai desktop Linux KWin Minimal yang estetik,
              cepat, dan super hemat RAM tanpa mengunduh atau menjalankan model
              AI apa pun.
            </p>

            <div className="mt-4 space-y-2.5 rounded-xl bg-slate-950/65 border border-slate-800/80 p-3.5 text-xs">
              <div className="flex items-center justify-between">
                <span className="text-slate-400">Unduhan Bobot Model</span>
                <span className="font-semibold text-emerald-300">0 MB</span>
              </div>
              <div className="flex items-center justify-between">
                <span className="text-slate-400">Target RAM Idle OS</span>
                <span className="font-semibold text-emerald-300">
                  ≤ 450 MB RAM (~380–450 MB)
                </span>
              </div>
              <div className="flex items-center justify-between">
                <span className="text-slate-400">
                  lirai-brain &amp; lirai-voice
                </span>
                <span className="font-mono text-rose-300">
                  disabled / stopped
                </span>
              </div>
              <div className="flex items-center justify-between">
                <span className="text-slate-400">os_settings.ai_enabled</span>
                <span className="font-mono text-slate-200">&quot;false&quot;</span>
              </div>
            </div>

            <div className="mt-3 space-y-2 text-xs text-slate-300">
              <div className="rounded-xl bg-slate-950/50 border border-slate-800 p-3 leading-relaxed">
                Tetap aktif 100%: <strong>KWin Minimal</strong>,{" "}
                <strong>Floating Glass Dock</strong>, tema manual,{" "}
                <strong>Universal App Hub</strong> (LibreOffice, Steam, Bottles,
                WinBoat, Waydroid), <strong>BTRFS Snapshot Undo</strong>,{" "}
                <strong>Daily Shield</strong>, &amp;{" "}
                <strong>Lirai SecLab</strong>.
              </div>
              <div className="rounded-xl bg-sky-950/30 border border-sky-500/25 p-3 text-sky-100/90 leading-relaxed">
                Di TopBar HUD akan muncul tombol netral{" "}
                <span className="inline-block px-1.5 py-0.5 rounded bg-slate-800 border border-slate-600 font-mono text-[11px] text-white">
                  [Aktifkan AI]
                </span>{" "}
                — Anda dapat menyalakan &amp; mengunduh model AI kapan saja di
                kemudian hari tanpa instal ulang OS.
              </div>
            </div>
          </div>

          <div className="mt-5">
            {!aiMode.ai_enabled ? (
              <button
                onClick={async () => {
                  const next = await liraiIpc.setAiEnabled(true);
                  onAiModeChange(next);
                  onNotify({
                    kind: "info",
                    title: "AI Diaktifkan Kembali",
                    detail:
                      "lirai-brain & lirai-voice kembali menyala. Pilih atau unduh model di Model Browser.",
                  });
                }}
                className="btn-primary w-full py-2.5"
              >
                <Sparkles className="w-4 h-4" />
                [Aktifkan AI] Sekarang
              </button>
            ) : (
              <button
                onClick={handlePureOsMode}
                disabled={pureOsBusy}
                className="btn-emerald w-full py-2.5"
              >
                <PowerOff className="w-4 h-4" />
                {pureOsBusy
                  ? "Mematikan Layanan AI..."
                  : "Lanjut Tanpa AI (Pure OS Mode)"}
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
