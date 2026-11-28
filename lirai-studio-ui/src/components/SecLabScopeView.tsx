import React, { useCallback, useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  Flame,
  Lock,
  Plus,
  Radio,
  RotateCcw,
  Save,
  Shield,
  ShieldAlert,
  ShieldCheck,
  Terminal,
  Trash2,
  X,
} from "lucide-react";
import {
  buildNftablesPreview,
  liraiIpc,
  validateIpv4Cidr,
} from "../lib/ipc";
import type {
  ScopeTargetEntry,
  SecLabState,
  SecurityEventEntry,
  SecurityProfileId,
  ToastNotice,
} from "../types/lirai";

interface SecLabScopeViewProps {
  onNotify: (notice: Omit<ToastNotice, "id">) => void;
  onProfileChange?: (profile: string) => void;
}

export const SecLabScopeView: React.FC<SecLabScopeViewProps> = ({
  onNotify,
  onProfileChange,
}) => {
  const [seclab, setSeclab] = useState<SecLabState | null>(null);
  const [scopeDraft, setScopeDraft] = useState<ScopeTargetEntry[]>([]);
  const [events, setEvents] = useState<SecurityEventEntry[]>([]);
  const [severityFilter, setSeverityFilter] = useState("all");

  // Add CIDR inputs
  const [newCidr, setNewCidr] = useState("192.168.56.0/24");
  const [newLabel, setNewLabel] = useState("Local Vulnerable VM Subnet");
  const [cidrError, setCidrError] = useState<string | null>(null);

  const [savingScope, setSavingScope] = useState(false);
  const [resetting, setResetting] = useState(false);
  const [switchingProfile, setSwitchingProfile] = useState(false);

  // Ring 3 Physical Confirmation Modal for SecLab NetAudit (Rootful)
  const [showNetAuditModal, setShowNetAuditModal] = useState(false);
  const [ttlSeconds, setTtlSeconds] = useState(30);

  const loadAll = useCallback(async () => {
    try {
      const [state, evs] = await Promise.all([
        liraiIpc.getSecLabState(),
        liraiIpc.getSecurityEvents(),
      ]);
      setSeclab(state);
      setScopeDraft(state.scope_entries);
      setEvents(evs);
      onProfileChange?.(state.active_profile);
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal memuat state Lirai SecLab",
        detail: String(err),
      });
    }
  }, [onNotify, onProfileChange]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  // 30s TTL countdown when Ring 3 NetAudit modal is open
  useEffect(() => {
    if (!showNetAuditModal) return;
    setTtlSeconds(30);
    const interval = window.setInterval(() => {
      setTtlSeconds((prev) => {
        if (prev <= 1) {
          setShowNetAuditModal(false);
          return 0;
        }
        return prev - 1;
      });
    }, 1000);
    return () => window.clearInterval(interval);
  }, [showNetAuditModal]);

  const liveNftablesPreview = useMemo(() => {
    return buildNftablesPreview(
      seclab?.active_profile ?? "daily",
      scopeDraft,
    );
  }, [seclab?.active_profile, scopeDraft]);

  const filteredEvents = useMemo(() => {
    if (severityFilter === "all") return events;
    return events.filter((e) => e.severity === severityFilter);
  }, [events, severityFilter]);

  const handleProfileClick = async (profile: SecurityProfileId) => {
    if (profile === seclab?.active_profile) return;
    if (profile === "seclab_netaudit") {
      setShowNetAuditModal(true);
      return;
    }
    setSwitchingProfile(true);
    try {
      const next = await liraiIpc.switchSecurityProfile(profile);
      setSeclab(next);
      onProfileChange?.(next.active_profile);
      const evs = await liraiIpc.getSecurityEvents();
      setEvents(evs);
      onNotify({
        kind: "success",
        title:
          profile === "daily"
            ? "Profil Daily Shield Aktif"
            : "Profil SecLab Standard (Rootless) Aktif",
        detail: next.container_mode,
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal mengganti profil keamanan",
        detail: String(err),
      });
    } finally {
      setSwitchingProfile(false);
    }
  };

  const handleConfirmNetAuditRing3 = async () => {
    setShowNetAuditModal(false);
    setSwitchingProfile(true);
    try {
      const nonce = `ring3_netaudit_${Date.now().toString(16)}`;
      const next = await liraiIpc.switchSecurityProfile(
        "seclab_netaudit",
        nonce,
      );
      setSeclab(next);
      onProfileChange?.(next.active_profile);
      const evs = await liraiIpc.getSecurityEvents();
      setEvents(evs);
      onNotify({
        kind: "warning",
        title: "SecLab NetAudit (Rootful + Ring 3) Aktif",
        detail:
          "Raw socket / monitor mode aktif. Kernel nftables tetap menjatuhkan paket di luar @authorized_targets.",
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Aktivasi SecLab NetAudit Ditolak",
        detail: String(err),
      });
    } finally {
      setSwitchingProfile(false);
    }
  };

  const handleAddCidr = (e: React.FormEvent) => {
    e.preventDefault();
    const err = validateIpv4Cidr(newCidr);
    if (err) {
      setCidrError(err);
      return;
    }
    setCidrError(null);
    const cleaned = newCidr.trim();
    if (scopeDraft.some((s) => s.cidr === cleaned)) {
      setCidrError("CIDR tersebut sudah ada di daftar target.");
      return;
    }
    setScopeDraft((prev) => [
      ...prev,
      {
        cidr: cleaned,
        label: newLabel.trim() || "Authorized Target Subnet",
        enabled: true,
      },
    ]);
    setNewCidr("");
    setNewLabel("");
  };

  const handleSaveScope = async () => {
    setSavingScope(true);
    try {
      const next = await liraiIpc.updateSecLabScope(scopeDraft);
      setSeclab(next);
      setScopeDraft(next.scope_entries);
      const evs = await liraiIpc.getSecurityEvents();
      setEvents(evs);
      onNotify({
        kind: "success",
        title: "seclab_scope.json & Kernel nftables Diperbarui",
        detail: `${next.scope_entries.filter((s) => s.enabled).length} subnet CIDR aktif ditegakkan di level kernel.`,
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Validasi CIDR Gagal",
        detail: String(err),
      });
    } finally {
      setSavingScope(false);
    }
  };

  const handleResetSecLab = async () => {
    setResetting(true);
    try {
      const res = await liraiIpc.resetSecLab();
      await loadAll();
      onNotify({
        kind: "success",
        title: `Reset @seclab Selesai (${res.latency_ms} ms)`,
        detail: res.message,
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Reset @seclab Gagal",
        detail: String(err),
      });
    } finally {
      setResetting(false);
    }
  };

  const severityBadge = (sev: string) => {
    switch (sev) {
      case "critical":
        return "bg-rose-500/25 text-rose-200 border-rose-400/50";
      case "high":
        return "bg-amber-500/20 text-amber-200 border-amber-400/45";
      case "warning":
        return "bg-yellow-500/15 text-yellow-200 border-yellow-400/35";
      default:
        return "bg-sky-500/15 text-sky-200 border-sky-400/35";
    }
  };

  if (!seclab) {
    return (
      <div className="glass-card p-10 text-center text-sm text-slate-400">
        Memuat konfigurasi Lirai SecLab &amp; nftables...
      </div>
    );
  }

  return (
    <div className="space-y-5 pb-8">
      {/* Header + 1-Click Reset @seclab (< 1s) */}
      <div className="glass-card p-5 flex flex-col lg:flex-row lg:items-center justify-between gap-4">
        <div>
          <div className="flex flex-wrap items-center gap-2 mb-1">
            <h1 className="text-xl font-semibold text-white flex items-center gap-2">
              <Shield className="w-5 h-5 text-emerald-400" />
              Lirai SecLab &amp; Kernel-Enforced Scope Guard
            </h1>
            {seclab.lab_aware_sentinel && (
              <span className="badge-pill bg-amber-500/20 text-amber-200 border-amber-400/40">
                <Radio className="w-3 h-3 animate-pulse" />
                Sentinel Lab-Aware Aktif
              </span>
            )}
          </div>
          <p className="text-xs text-slate-300">
            Isolasi 2-Level (Rootless &amp; Rootful Ring 3) + penegakan{" "}
            <code className="text-sky-300">seclab_scope.json</code> langsung di
            kernel <code className="text-emerald-300">nftables</code> (paket
            keluar di luar CIDR otomatis dijatuhkan).
          </p>
        </div>

        <div className="flex items-center gap-3 self-start lg:self-center">
          <div className="text-right hidden sm:block">
            <div className="text-[11px] text-slate-400">
              Reset terakhir @seclab
            </div>
            <div className="text-xs font-mono text-slate-200">
              {seclab.last_reset_at}
            </div>
          </div>
          <button
            onClick={handleResetSecLab}
            disabled={resetting}
            className="btn-danger text-xs py-2.5 shrink-0"
          >
            <RotateCcw
              className={`w-4 h-4 ${resetting ? "animate-spin" : ""}`}
            />
            {resetting ? "Mereset @seclab..." : "1-Klik Reset @seclab (< 1s)"}
          </button>
        </div>
      </div>

      {/* 3-Mode Profile Switcher */}
      <div className="grid grid-cols-1 lg:grid-cols-3 gap-4">
        {(
          [
            {
              id: "daily" as const,
              title: "Daily Shield (Default)",
              tag: "Harian • Aman",
              desc: "Blokir total semua koneksi masuk (policy drop). Sentinel memantau ketat setiap proses dan koneksi asing.",
              badgeColor: "bg-emerald-500/20 text-emerald-200 border-emerald-400/40",
              activeBorder: "border-emerald-400/60 bg-emerald-950/20",
              icon: ShieldCheck,
            },
            {
              id: "seclab_standard" as const,
              title: "SecLab Standard [Rootless]",
              tag: "Podman Rootless",
              desc: "Kontainer BlackArch terisolasi tanpa root untuk BurpSuite, Ghidra, CTF, & VPN. Scope Guard kernel aktif.",
              badgeColor: "bg-sky-500/20 text-sky-200 border-sky-400/40",
              activeBorder: "border-sky-400/60 bg-sky-950/20",
              icon: Terminal,
            },
            {
              id: "seclab_netaudit" as const,
              title: "SecLab NetAudit [Rootful + Ring 3]",
              tag: "Wajib Nonce Fisik",
              desc: "Isolasi mount + --network=host untuk Wireshark, Aircrack-ng, & nmap -sS. Wajib konfirmasi Ring 3 manusia.",
              badgeColor: "bg-rose-500/20 text-rose-200 border-rose-400/40",
              activeBorder: "border-rose-400/60 bg-rose-950/25",
              icon: Flame,
            },
          ] as const
        ).map((prof) => {
          const Icon = prof.icon;
          const isActive = seclab.active_profile === prof.id;
          return (
            <button
              key={prof.id}
              onClick={() => handleProfileClick(prof.id)}
              disabled={switchingProfile}
              className={`text-left glass-card p-5 transition-all ${
                isActive ? prof.activeBorder : "hover:border-slate-600/80"
              }`}
            >
              <div className="flex items-center justify-between gap-2 mb-2.5">
                <span className={`badge-pill ${prof.badgeColor}`}>
                  <Icon className="w-3.5 h-3.5" />
                  {prof.tag}
                </span>
                {isActive && (
                  <span className="badge-pill bg-white/10 text-white border-white/25">
                    <CheckCircle2 className="w-3 h-3" />
                    Aktif
                  </span>
                )}
              </div>
              <h2 className="text-base font-semibold text-white">
                {prof.title}
              </h2>
              <p className="text-xs text-slate-300 mt-1.5 leading-relaxed">
                {prof.desc}
              </p>
            </button>
          );
        })}
      </div>

      {/* Scope Editor + Live Generated nftables Kernel Drop-Rule Preview */}
      <div className="grid grid-cols-1 xl:grid-cols-12 gap-4">
        {/* seclab_scope.json CIDR Target Editor */}
        <div className="xl:col-span-6 glass-card p-5 space-y-4">
          <div className="flex items-center justify-between gap-2">
            <div>
              <h2 className="text-base font-semibold text-white">
                Editor Target Sah (
                <code className="text-sky-300 text-sm">seclab_scope.json</code>)
              </h2>
              <p className="text-xs text-slate-400 mt-0.5">
                Hanya subnet IPv4 CIDR di bawah ini yang diizinkan keluar dari
                cgroup SecLab (<code>{seclab.cgroup_id}</code>).
              </p>
            </div>
            <button
              onClick={handleSaveScope}
              disabled={savingScope}
              className="btn-primary text-xs py-2 shrink-0"
            >
              <Save className="w-3.5 h-3.5" />
              {savingScope ? "Menerapkan..." : "Terapkan ke Kernel"}
            </button>
          </div>

          {/* Existing CIDR List */}
          <div className="space-y-2">
            {scopeDraft.map((entry, idx) => (
              <div
                key={`${entry.cidr}-${idx}`}
                className="flex items-center justify-between gap-3 rounded-xl bg-slate-950/70 border border-slate-800 px-3.5 py-2.5"
              >
                <label className="flex items-center gap-3 flex-1 cursor-pointer min-w-0">
                  <input
                    type="checkbox"
                    checked={entry.enabled}
                    onChange={() =>
                      setScopeDraft((prev) =>
                        prev.map((item, i) =>
                          i === idx
                            ? { ...item, enabled: !item.enabled }
                            : item,
                        ),
                      )
                    }
                    className="rounded border-slate-600 bg-slate-900 text-emerald-400 focus:ring-emerald-500"
                  />
                  <div className="min-w-0">
                    <div className="font-mono text-xs font-semibold text-emerald-300">
                      {entry.cidr}
                    </div>
                    <div className="text-[11px] text-slate-400 truncate">
                      {entry.label}
                    </div>
                  </div>
                </label>

                <button
                  onClick={() =>
                    setScopeDraft((prev) => prev.filter((_, i) => i !== idx))
                  }
                  disabled={entry.cidr === "127.0.0.0/8"}
                  title={
                    entry.cidr === "127.0.0.0/8"
                      ? "Loopback wajib dipertahankan"
                      : "Hapus CIDR"
                  }
                  className="p-1.5 rounded-lg text-slate-400 hover:text-rose-300 hover:bg-rose-500/15 disabled:opacity-30"
                >
                  <Trash2 className="w-4 h-4" />
                </button>
              </div>
            ))}
          </div>

          {/* Add New CIDR Form */}
          <form
            onSubmit={handleAddCidr}
            className="rounded-xl bg-slate-950/60 border border-slate-800/90 p-3.5 space-y-2.5"
          >
            <div className="text-xs font-medium text-slate-200">
              Tambah Subnet CIDR Target Sah
            </div>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
              <input
                type="text"
                value={newCidr}
                onChange={(e) => {
                  setNewCidr(e.target.value);
                  if (cidrError) setCidrError(null);
                }}
                placeholder="Contoh: 10.129.0.0/16"
                className="glass-input font-mono text-xs"
                required
              />
              <input
                type="text"
                value={newLabel}
                onChange={(e) => setNewLabel(e.target.value)}
                placeholder="Keterangan target lab"
                className="glass-input text-xs"
              />
            </div>

            {cidrError && (
              <div className="rounded-lg bg-rose-950/50 border border-rose-500/40 px-3 py-2 text-xs text-rose-200 flex items-center gap-2">
                <AlertTriangle className="w-4 h-4 text-rose-400 shrink-0" />
                <span>{cidrError}</span>
              </div>
            )}

            <div className="flex items-center justify-between gap-2 pt-0.5">
              <span className="text-[11px] text-slate-500">
                Wildcard <code>0.0.0.0/0</code> diblokir otomatis oleh Scope
                Guard.
              </span>
              <button
                type="submit"
                className="btn-secondary text-xs py-1.5 px-3 shrink-0"
              >
                <Plus className="w-3.5 h-3.5" />
                Tambah CIDR
              </button>
            </div>
          </form>
        </div>

        {/* Live Generated nftables Kernel Drop-Rule Preview */}
        <div className="xl:col-span-6 glass-card p-5 flex flex-col">
          <div className="flex items-center justify-between gap-2 mb-3">
            <div>
              <h2 className="text-base font-semibold text-white flex items-center gap-2">
                <Lock className="w-4 h-4 text-emerald-400" />
                Live Preview Ruleset Kernel{" "}
                <code className="text-emerald-300 text-sm">nftables</code>
              </h2>
              <p className="text-xs text-slate-400 mt-0.5">
                Diperbarui otomatis setiap kali CIDR diubah — menjatuhkan paket
                keluar SecLab di luar <code>@authorized_targets</code>.
              </p>
            </div>
            <span className="badge-pill bg-rose-500/15 text-rose-200 border-rose-400/35 font-mono text-[10px] shrink-0">
              SECLAB_SCOPE_DROP
            </span>
          </div>

          <pre className="flex-1 rounded-xl bg-slate-950/90 border border-slate-800 p-4 font-mono text-[11px] leading-relaxed text-emerald-200/95 overflow-x-auto whitespace-pre">
            {liveNftablesPreview}
          </pre>
        </div>
      </div>

      {/* Sentinel security_events Table */}
      <div className="glass-card p-5 space-y-4">
        <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-3">
          <div>
            <h2 className="text-base font-semibold text-white flex items-center gap-2">
              <ShieldAlert className="w-4 h-4 text-amber-400" />
              Sentinel Audit Log (SQLite:{" "}
              <code className="text-sky-300 text-sm">security_events</code>)
            </h2>
            <p className="text-xs text-slate-400 mt-0.5">
              Mencatat blokir <code>nftables</code> Scope Guard, proteksi{" "}
              <code>taint.rs</code> anti prompt-injection, dan snapshot BTRFS
              RO.
            </p>
          </div>

          <div className="flex items-center gap-1.5 text-xs">
            {["all", "critical", "high", "warning", "info"].map((sev) => (
              <button
                key={sev}
                onClick={() => setSeverityFilter(sev)}
                className={`px-2.5 py-1 rounded-lg border capitalize ${
                  severityFilter === sev
                    ? "bg-sky-500/20 border-sky-400/45 text-white"
                    : "bg-slate-950/60 border-slate-800 text-slate-400 hover:text-slate-200"
                }`}
              >
                {sev === "all" ? "Semua" : sev}
              </button>
            ))}
          </div>
        </div>

        <div className="overflow-x-auto rounded-xl border border-slate-800">
          <table className="w-full text-left text-xs">
            <thead className="bg-slate-950/80 text-slate-400 uppercase text-[11px]">
              <tr>
                <th className="px-4 py-3">Severity</th>
                <th className="px-4 py-3">Source Modul</th>
                <th className="px-4 py-3">Deskripsi Kejadian</th>
                <th className="px-4 py-3">Tindakan Kernel / Daemon</th>
                <th className="px-4 py-3">Waktu</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-800/80 bg-slate-900/40">
              {filteredEvents.map((ev) => (
                <tr key={ev.id} className="hover:bg-slate-800/35">
                  <td className="px-4 py-3 whitespace-nowrap">
                    <span
                      className={`badge-pill uppercase text-[10px] ${severityBadge(ev.severity)}`}
                    >
                      {ev.severity}
                    </span>
                  </td>
                  <td className="px-4 py-3 font-mono text-sky-200 whitespace-nowrap">
                    {ev.source}
                  </td>
                  <td className="px-4 py-3 text-slate-200 max-w-md">
                    {ev.description}
                  </td>
                  <td className="px-4 py-3 font-mono text-emerald-300 text-[11px]">
                    {ev.action_taken}
                  </td>
                  <td className="px-4 py-3 font-mono text-slate-400 whitespace-nowrap">
                    {ev.created_at}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>

      {/* Ring 3 Physical Confirmation Modal for SecLab NetAudit */}
      {showNetAuditModal && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/80 backdrop-blur-sm p-4">
          <div className="glass-panel rounded-2xl w-full max-w-md p-6 space-y-4 border-rose-500/55">
            <div className="flex items-start justify-between gap-3">
              <div className="flex items-start gap-3">
                <div className="p-2.5 rounded-xl bg-rose-500/20 text-rose-300 shrink-0">
                  <Flame className="w-5 h-5" />
                </div>
                <div>
                  <h3 className="text-base font-semibold text-white">
                    Konfirmasi Ring 3 — SecLab NetAudit (Rootful)
                  </h3>
                  <p className="text-xs text-slate-300 mt-1 leading-relaxed">
                    Mengaktifkan <strong>SecLab NetAudit</strong> memberikan
                    akses <code>--network=host</code> &amp; raw socket untuk
                    Wireshark / Aircrack-ng / <code>nmap -sS</code>. Diperlukan
                    klik fisik manusia untuk menerbitkan{" "}
                    <code className="text-rose-300">physical_nonce</code>.
                  </p>
                </div>
              </div>
              <button
                onClick={() => setShowNetAuditModal(false)}
                className="text-slate-400 hover:text-white"
              >
                <X className="w-5 h-5" />
              </button>
            </div>

            {/* 30s TTL Bar */}
            <div className="space-y-1.5">
              <div className="flex items-center justify-between text-xs">
                <span className="text-slate-400">
                  Masa berlaku tantangan HMAC Nonce
                </span>
                <span className="font-mono text-rose-300 font-semibold">
                  {ttlSeconds} detik
                </span>
              </div>
              <div className="h-1.5 rounded-full bg-slate-800 overflow-hidden">
                <div
                  className="h-full bg-rose-400 transition-all duration-1000"
                  style={{ width: `${(ttlSeconds / 30) * 100}%` }}
                />
              </div>
            </div>

            <div className="rounded-xl bg-slate-950/80 border border-slate-800 p-3 text-[11px] font-mono text-slate-300 space-y-1">
              <div>cgroup_guard: meta cgroup == 0x00100001</div>
              <div>
                authorized_targets:{" "}
                {scopeDraft
                  .filter((s) => s.enabled)
                  .map((s) => s.cidr)
                  .join(", ")}
              </div>
            </div>

            <div className="flex justify-end gap-2">
              <button
                onClick={() => setShowNetAuditModal(false)}
                className="btn-secondary text-xs"
              >
                Batalkan
              </button>
              <button
                onClick={handleConfirmNetAuditRing3}
                className="btn-danger text-xs"
              >
                <ShieldCheck className="w-4 h-4" />
                Setujui Fisik &amp; Aktifkan NetAudit
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
