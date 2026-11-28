import React, { useCallback, useEffect, useState } from "react";
import {
  CheckCircle2,
  Clock,
  Database,
  FileMinus2,
  FilePenLine,
  History,
  Lock,
  Palette,
  RotateCcw,
  ShieldCheck,
  Sparkles,
} from "lucide-react";
import { liraiIpc } from "../lib/ipc";
import type {
  ThemeHistoryEntry,
  ToastNotice,
  UndoActionResult,
  UndoSessionEntry,
} from "../types/lirai";

interface UndoHistoryViewProps {
  onNotify: (notice: Omit<ToastNotice, "id">) => void;
}

export const UndoHistoryView: React.FC<UndoHistoryViewProps> = ({
  onNotify,
}) => {
  const [subTab, setSubTab] = useState<"btrfs" | "themes">("btrfs");
  const [sessions, setSessions] = useState<UndoSessionEntry[]>([]);
  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(
    null,
  );
  const [lastRollback, setLastRollback] = useState<UndoActionResult | null>(
    null,
  );
  const [rollingBackId, setRollingBackId] = useState<string | null>(null);

  const [themes, setThemes] = useState<ThemeHistoryEntry[]>([]);
  const [switchingThemeId, setSwitchingThemeId] = useState<string | null>(null);

  const loadData = useCallback(async () => {
    try {
      const [undoList, themeList] = await Promise.all([
        liraiIpc.getUndoSessions(),
        liraiIpc.getThemeHistory(),
      ]);
      setSessions(undoList);
      setThemes(themeList);
      setSelectedSessionId((prev) =>
        prev && undoList.some((u) => u.session_id === prev)
          ? prev
          : (undoList[0]?.session_id ?? null),
      );
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal memuat histori Undo & Tema",
        detail: String(err),
      });
    }
  }, [onNotify]);

  useEffect(() => {
    void loadData();
  }, [loadData]);

  const selectedSession =
    sessions.find((s) => s.session_id === selectedSessionId) ?? sessions[0];

  const handleRollback = async (session: UndoSessionEntry) => {
    setRollingBackId(session.session_id);
    try {
      const res = await liraiIpc.undoSession(session.session_id);
      setLastRollback(res);
      await loadData();
      onNotify({
        kind: "success",
        title: `Rollback BTRFS Selesai (${res.latency_ms} ms)`,
        detail: res.message,
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Rollback Gagal",
        detail: String(err),
      });
    } finally {
      setRollingBackId(null);
    }
  };

  const handleUndoTheme = async (themeId?: string) => {
    setSwitchingThemeId(themeId ?? "prev");
    try {
      const res = await liraiIpc.undoTheme(themeId);
      await loadData();
      onNotify({
        kind: "success",
        title: `Tema Dipulihkan (${res.sync_latency_ms} ms)`,
        detail: res.message,
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal memulihkan tema",
        detail: String(err),
      });
    } finally {
      setSwitchingThemeId(null);
    }
  };

  return (
    <div className="space-y-5 pb-8">
      {/* Header + Sub-Tab Switcher */}
      <div className="glass-card p-5 flex flex-col lg:flex-row lg:items-center justify-between gap-4">
        <div>
          <h1 className="text-xl font-semibold text-white flex items-center gap-2">
            <History className="w-5 h-5 text-sky-400" />
            Ctrl+Z Seluruh OS (BTRFS Snapshot &amp; Histori Tema)
          </h1>
          <p className="text-xs text-slate-300 mt-0.5">
            Setiap aksi Ring 2/3 didahului snapshot{" "}
            <strong className="text-emerald-300">BTRFS Read-Only</strong>{" "}
            sebelum menulis. Pemulihan instan{" "}
            <code className="text-sky-300">&lt; 1 detik</code> via{" "}
            <code className="text-sky-300">cp --reflink=always</code>.
          </p>
        </div>

        <div className="inline-flex rounded-xl bg-slate-950/75 border border-slate-800 p-1 self-start">
          <button
            onClick={() => setSubTab("btrfs")}
            className={`px-3.5 py-1.5 rounded-lg text-xs font-medium inline-flex items-center gap-1.5 transition-all ${
              subTab === "btrfs"
                ? "bg-sky-500/25 text-white border border-sky-400/40"
                : "text-slate-400 hover:text-slate-200"
            }`}
          >
            <RotateCcw className="w-3.5 h-3.5" />
            BTRFS Snapshots ({sessions.length})
          </button>
          <button
            onClick={() => setSubTab("themes")}
            className={`px-3.5 py-1.5 rounded-lg text-xs font-medium inline-flex items-center gap-1.5 transition-all ${
              subTab === "themes"
                ? "bg-indigo-500/25 text-white border border-indigo-400/40"
                : "text-slate-400 hover:text-slate-200"
            }`}
          >
            <Palette className="w-3.5 h-3.5" />
            Histori &amp; Undo Tema ({themes.length})
          </button>
        </div>
      </div>

      {subTab === "btrfs" ? (
        <>
          {/* 5 Subvolume BTRFS Immunity Architecture Banner */}
          <div className="glass-card p-4 border-emerald-500/30 bg-gradient-to-r from-emerald-950/20 via-slate-900/60 to-sky-950/20">
            <div className="flex flex-wrap items-center justify-between gap-2 mb-3">
              <span className="text-xs font-semibold text-white flex items-center gap-1.5">
                <ShieldCheck className="w-4 h-4 text-emerald-400" />
                Topologi 5 Subvolume BTRFS (Audit Fix #3 — Anti-Ransomware &amp;
                Imunitas Database)
              </span>
              <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/35">
                @lirai_state Kebal Rollback 100%
              </span>
            </div>
            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-5 gap-2 text-[11px]">
              {[
                {
                  sub: "@",
                  mount: "/",
                  role: "Root OS (target snapshot /etc)",
                  highlight: false,
                },
                {
                  sub: "@home",
                  mount: "/home",
                  role: "Data & proyek user (Ring 2)",
                  highlight: false,
                },
                {
                  sub: "@lirai_state",
                  mount: "/var/lib/lirai-state",
                  role: "TERPISAH! lirai_state.db tidak pernah tergulung saat Undo",
                  highlight: true,
                },
                {
                  sub: "@lirai_snapshots",
                  mount: "/.lirai_snapshots",
                  role: "Read-Only 0700 root:root (kebal ransomware)",
                  highlight: true,
                },
                {
                  sub: "@seclab",
                  mount: "/var/lib/lirai-seclab",
                  role: "Kontainer SecLab (reset < 1 detik)",
                  highlight: false,
                },
              ].map((item) => (
                <div
                  key={item.sub}
                  className={`rounded-xl p-2.5 border ${
                    item.highlight
                      ? "bg-emerald-500/10 border-emerald-400/40"
                      : "bg-slate-950/60 border-slate-800"
                  }`}
                >
                  <div className="font-mono font-semibold text-white">
                    {item.sub}{" "}
                    <span className="text-slate-400 font-normal">
                      → {item.mount}
                    </span>
                  </div>
                  <div className="text-slate-300 mt-1 leading-snug">
                    {item.role}
                  </div>
                </div>
              ))}
            </div>
          </div>

          {lastRollback && (
            <div className="rounded-2xl bg-emerald-950/35 border border-emerald-400/45 p-4 flex flex-wrap items-center justify-between gap-3 text-xs">
              <div className="flex items-center gap-2.5 text-emerald-100">
                <CheckCircle2 className="w-5 h-5 text-emerald-400 shrink-0" />
                <div>
                  <div className="font-semibold">
                    Rollback Sesi {lastRollback.session_id} Berhasil dalam{" "}
                    {lastRollback.latency_ms} ms (&lt; 1 detik)
                  </div>
                  <div className="text-emerald-200/80 mt-0.5">
                    {lastRollback.message}
                  </div>
                </div>
              </div>
              <span className="badge-pill bg-emerald-500/20 text-emerald-200 border-emerald-400/40">
                <Database className="w-3 h-3" />
                @lirai_state Utuh
              </span>
            </div>
          )}

          {/* Master-Detail Snapshot History & Manifest Viewer */}
          <div className="grid grid-cols-1 xl:grid-cols-12 gap-4">
            {/* Snapshot List */}
            <div className="xl:col-span-5 space-y-2.5">
              {sessions.map((sess) => {
                const selected =
                  selectedSession?.session_id === sess.session_id;
                return (
                  <button
                    key={sess.id}
                    onClick={() => setSelectedSessionId(sess.session_id)}
                    className={`w-full text-left glass-card p-4 transition-all ${
                      selected
                        ? "border-sky-400/60 bg-sky-950/25"
                        : "hover:border-slate-600/70"
                    }`}
                  >
                    <div className="flex items-center justify-between gap-2 mb-1.5">
                      <div className="flex items-center gap-1.5">
                        <span
                          className={`badge-pill font-mono ${
                            sess.subvolume_source === "@"
                              ? "bg-indigo-500/20 text-indigo-200 border-indigo-400/40"
                              : "bg-sky-500/20 text-sky-200 border-sky-400/40"
                          }`}
                        >
                          {sess.subvolume_source}
                        </span>
                        <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/35">
                          <Lock className="w-3 h-3" />
                          RO
                        </span>
                      </div>
                      {sess.is_reverted ? (
                        <span className="badge-pill bg-slate-800 text-slate-300 border-slate-700">
                          Sudah di-Rollback
                        </span>
                      ) : (
                        <span className="text-[11px] font-mono text-slate-400">
                          {sess.session_id}
                        </span>
                      )}
                    </div>

                    <div className="text-sm font-medium text-white leading-snug">
                      {sess.user_intent}
                    </div>

                    <div className="flex items-center justify-between mt-2.5 text-[11px] text-slate-400">
                      <span className="inline-flex items-center gap-1">
                        <Clock className="w-3 h-3" />
                        {sess.created_at}
                      </span>
                      <span>
                        +{sess.created_paths.length} baru •{" "}
                        {sess.modified_paths.length} ubah
                      </span>
                    </div>
                  </button>
                );
              })}
            </div>

            {/* Per-Session Manifest Viewer */}
            <div className="xl:col-span-7 glass-card p-5 space-y-4">
              {selectedSession ? (
                <>
                  <div className="flex flex-col sm:flex-row sm:items-start justify-between gap-3 pb-3.5 border-b border-slate-800">
                    <div>
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-mono text-xs text-sky-300">
                          {selectedSession.session_id}
                        </span>
                        <span className="badge-pill bg-slate-800 text-slate-300 border-slate-700">
                          {selectedSession.brain_path}
                        </span>
                        <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/35">
                          @lirai_state Immune ✓
                        </span>
                      </div>
                      <h2 className="text-base font-semibold text-white mt-1.5">
                        {selectedSession.user_intent}
                      </h2>
                      <div className="text-xs font-mono text-slate-400 mt-1 break-all">
                        Snapshot RO: {selectedSession.snapshot_path}
                      </div>
                    </div>

                    <button
                      onClick={() => handleRollback(selectedSession)}
                      disabled={
                        selectedSession.is_reverted ||
                        rollingBackId === selectedSession.session_id
                      }
                      className={
                        selectedSession.is_reverted
                          ? "btn-secondary shrink-0 text-xs"
                          : "btn-primary shrink-0 text-xs"
                      }
                    >
                      <RotateCcw
                        className={`w-4 h-4 ${rollingBackId === selectedSession.session_id ? "animate-spin" : ""}`}
                      />
                      {selectedSession.is_reverted
                        ? "Sudah Dipulihkan"
                        : rollingBackId === selectedSession.session_id
                          ? "Menggulung Balik..."
                          : "1-Klik Rollback (< 1s)"}
                    </button>
                  </div>

                  {/* created_paths manifest */}
                  <div className="space-y-2">
                    <div className="flex items-center justify-between text-xs">
                      <span className="font-semibold text-rose-200 flex items-center gap-1.5">
                        <FileMinus2 className="w-4 h-4 text-rose-400" />
                        created_paths ({selectedSession.created_paths.length}{" "}
                        file baru — dihapus bersih saat Undo)
                      </span>
                    </div>
                    <div className="rounded-xl bg-slate-950/75 border border-slate-800 divide-y divide-slate-800/80">
                      {selectedSession.created_paths.map((p) => (
                        <div
                          key={p}
                          className="px-3.5 py-2 font-mono text-xs text-rose-200/90 flex items-center justify-between gap-2"
                        >
                          <span className="truncate">{p}</span>
                          <span className="text-[10px] text-rose-400 shrink-0">
                            rm on undo
                          </span>
                        </div>
                      ))}
                    </div>
                  </div>

                  {/* modified_paths manifest */}
                  <div className="space-y-2">
                    <div className="flex items-center justify-between text-xs">
                      <span className="font-semibold text-sky-200 flex items-center gap-1.5">
                        <FilePenLine className="w-4 h-4 text-sky-400" />
                        modified_paths ({selectedSession.modified_paths.length}{" "}
                        file diubah — dipulihkan zero-copy via cp
                        --reflink=always)
                      </span>
                    </div>
                    <div className="rounded-xl bg-slate-950/75 border border-slate-800 divide-y divide-slate-800/80">
                      {selectedSession.modified_paths.map((p) => (
                        <div
                          key={p}
                          className="px-3.5 py-2 font-mono text-xs text-sky-200/90 flex items-center justify-between gap-2"
                        >
                          <span className="truncate">{p}</span>
                          <span className="text-[10px] text-emerald-400 shrink-0">
                            reflink restore
                          </span>
                        </div>
                      ))}
                    </div>
                  </div>

                  <div className="rounded-xl bg-emerald-950/25 border border-emerald-500/25 p-3 text-xs text-emerald-100/90">
                    <strong>Jaminan Integritas @lirai_state:</strong> Database{" "}
                    <code className="text-emerald-300">lirai_state.db</code>,
                    histori snapshot, dan histori tema tersimpan di subvolume
                    terpisah{" "}
                    <code className="text-emerald-300">@lirai_state</code>{" "}
                    sehingga tidak ikut terhapus atau mundur ketika{" "}
                    <code>{selectedSession.subvolume_source}</code> di-rollback.
                  </div>
                </>
              ) : (
                <div className="text-sm text-slate-400 text-center py-8">
                  Pilih sesi snapshot di sebelah kiri untuk memeriksa manifest.
                </div>
              )}
            </div>
          </div>
        </>
      ) : (
        /* Theme History & Undo Theme Tab */
        <div className="space-y-4">
          <div className="glass-card p-4 flex flex-col sm:flex-row sm:items-center justify-between gap-3">
            <div>
              <h2 className="text-base font-semibold text-white flex items-center gap-2">
                <Sparkles className="w-4 h-4 text-indigo-400" />
                AI Living Aesthetic — Histori &amp; Undo Tema
              </h2>
              <p className="text-xs text-slate-300 mt-0.5">
                Setiap perubahan tema disinkronkan atomik (&lt; 200 ms) ke KWin
                (zbus), lirai-hud, Qt6 KColorScheme, &amp; GTK4 dengan penjaga
                kontras WCAG AA ≥ 4.5:1.
              </p>
            </div>
            <button
              onClick={() => handleUndoTheme(undefined)}
              disabled={switchingThemeId !== null}
              className="btn-primary shrink-0 text-xs"
            >
              <RotateCcw className="w-3.5 h-3.5" />
              Undo ke Tema Sebelumnya
            </button>
          </div>

          <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
            {themes.map((theme) => (
              <div
                key={theme.id}
                className={`glass-card p-5 flex flex-col justify-between ${
                  theme.is_active ? "border-sky-400/60 bg-sky-950/20" : ""
                }`}
              >
                <div>
                  <div className="flex items-center justify-between gap-2 mb-3">
                    <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/35">
                      WCAG {theme.wcag_min_ratio.toFixed(1)}:1 ✓
                    </span>
                    {theme.is_active && (
                      <span className="badge-pill bg-sky-500/20 text-sky-200 border-sky-400/40">
                        Tema Aktif
                      </span>
                    )}
                  </div>

                  {/* Mini Theme Swatch Preview */}
                  <div
                    className="rounded-xl p-4 border border-white/10 mb-3.5"
                    style={{ backgroundColor: theme.tokens.surface }}
                  >
                    <div className="flex items-center justify-between">
                      <span
                        className="text-sm font-semibold"
                        style={{ color: theme.tokens.text_primary }}
                      >
                        {theme.name}
                      </span>
                      <span
                        className="h-5 w-5 rounded-full border border-white/25"
                        style={{ backgroundColor: theme.tokens.accent }}
                      />
                    </div>
                    <div
                      className="text-[11px] mt-1"
                      style={{ color: theme.tokens.text_secondary }}
                    >
                      Wallpaper: {theme.tokens.wallpaper_label} • Blur{" "}
                      {theme.tokens.blur_px}px
                    </div>
                    <div className="flex items-center gap-1.5 mt-3">
                      {[
                        theme.tokens.surface,
                        theme.tokens.accent,
                        theme.tokens.accent_soft,
                        theme.tokens.text_primary,
                      ].map((hex) => (
                        <div
                          key={hex}
                          className="h-4 flex-1 rounded border border-white/15"
                          style={{ backgroundColor: hex }}
                          title={hex}
                        />
                      ))}
                    </div>
                  </div>

                  <div className="text-[11px] text-slate-400 flex items-center gap-1.5">
                    <Clock className="w-3.5 h-3.5" />
                    Diterapkan: {theme.applied_at}
                  </div>
                </div>

                <div className="mt-4 pt-3 border-t border-slate-800/80">
                  <button
                    onClick={() => handleUndoTheme(theme.id)}
                    disabled={theme.is_active || switchingThemeId === theme.id}
                    className={
                      theme.is_active
                        ? "btn-emerald w-full text-xs py-2"
                        : "btn-secondary w-full text-xs py-2"
                    }
                  >
                    {theme.is_active ? (
                      <>
                        <CheckCircle2 className="w-3.5 h-3.5" />
                        Sedang Aktif di KWin &amp; HUD
                      </>
                    ) : (
                      <>
                        <RotateCcw className="w-3.5 h-3.5" />
                        Pulihkan Tema Ini (&lt; 200 ms)
                      </>
                    )}
                  </button>
                </div>
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
};
