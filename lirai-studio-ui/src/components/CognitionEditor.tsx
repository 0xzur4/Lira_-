import React, { useCallback, useEffect, useMemo, useState } from "react";
import {
  BookOpen,
  Brain,
  CheckCircle2,
  FileCode2,
  Lock,
  Plus,
  RefreshCw,
  Save,
  ShieldAlert,
  Sparkles,
  Table2,
  X,
} from "lucide-react";
import { liraiIpc } from "../lib/ipc";
import type {
  AppUiSkillEntry,
  CognitionFileEntry,
  CognitionWorkspace,
  ToastNotice,
} from "../types/lirai";

interface CognitionEditorProps {
  onNotify: (notice: Omit<ToastNotice, "id">) => void;
}

export const CognitionEditor: React.FC<CognitionEditorProps> = ({
  onNotify,
}) => {
  const [workspace, setWorkspace] = useState<CognitionWorkspace | null>(null);
  const [uiSkills, setUiSkills] = useState<AppUiSkillEntry[]>([]);
  const [selectedId, setSelectedId] = useState<string>("agent_system");
  const [draftContent, setDraftContent] = useState<string>("");
  const [saving, setSaving] = useState(false);
  const [reloading, setReloading] = useState(false);
  const [activePanel, setActivePanel] = useState<"editor" | "ui_skills">(
    "editor",
  );
  const [expandedSkillId, setExpandedSkillId] = useState<string | null>(null);

  // Add new sparse skill modal
  const [showNewSkillModal, setShowNewSkillModal] = useState(false);
  const [newSkillSlug, setNewSkillSlug] = useState("coding-rust");
  const [newSkillApps, setNewSkillApps] = useState(
    "code, zed, alacritty, kitty",
  );

  const loadWorkspace = useCallback(async () => {
    try {
      const [ws, skills] = await Promise.all([
        liraiIpc.readCognitionFiles(),
        liraiIpc.getAppUiSkills(),
      ]);
      setWorkspace(ws);
      setUiSkills(skills);
      setSelectedId((prev) =>
        ws.files.some((f) => f.id === prev)
          ? prev
          : (ws.files[0]?.id ?? "agent_system"),
      );
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal memuat file kognisi",
        detail: String(err),
      });
    }
  }, [onNotify]);

  useEffect(() => {
    void loadWorkspace();
  }, [loadWorkspace]);

  const selectedFile: CognitionFileEntry | undefined = useMemo(
    () => workspace?.files.find((f) => f.id === selectedId),
    [workspace, selectedId],
  );

  useEffect(() => {
    if (selectedFile) {
      setDraftContent(selectedFile.content);
    }
  }, [selectedFile]);

  const isDirty = selectedFile
    ? !selectedFile.read_only && draftContent !== selectedFile.content
    : false;

  const systemFiles =
    workspace?.files.filter((f) => f.category === "system_immutable") ?? [];
  const coreFiles =
    workspace?.files.filter((f) => f.category === "user_core") ?? [];
  const sparseSkills =
    workspace?.files.filter((f) => f.category === "sparse_skill") ?? [];

  const handleSave = async (hotReload: boolean) => {
    if (!selectedFile) return;
    setSaving(true);
    try {
      const res = await liraiIpc.saveCognitionFile({
        fileId: selectedFile.id,
        path: selectedFile.path,
        content: draftContent,
        hotReload,
      });
      await loadWorkspace();
      onNotify({
        kind: "success",
        title: hotReload
          ? "Tersimpan & Hot-Reload Kognisi Aktif"
          : "File Kognisi Disimpan",
        detail: res.message,
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Penyimpanan Ditolak",
        detail: String(err),
      });
    } finally {
      setSaving(false);
    }
  };

  const handleTestImmutableGuard = async () => {
    try {
      await liraiIpc.saveCognitionFile({
        fileId: "agent_system",
        path: "/etc/lirai/AGENT_SYSTEM.md",
        content: "# attempted override",
        hotReload: false,
      });
    } catch (err) {
      onNotify({
        kind: "warning",
        title: "Proteksi Root Read-Only Terverifikasi!",
        detail: String(err),
      });
    }
  };

  const handleHotReloadOnly = async () => {
    setReloading(true);
    try {
      const stamp = await liraiIpc.reloadCognition();
      await loadWorkspace();
      onNotify({
        kind: "success",
        title: "reload_cognition Berhasil",
        detail: `lirai-brain (brain.sock) memuat ulang SOUL/AGENT/USER/SKILL pada ${stamp}.`,
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Hot-Reload Gagal",
        detail: String(err),
      });
    } finally {
      setReloading(false);
    }
  };

  const handleCreateSparseSkill = async (e: React.FormEvent) => {
    e.preventDefault();
    const cleanSlug = newSkillSlug
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9-]+/g, "-");
    if (!cleanSlug) return;
    const appsList = newSkillApps
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean)
      .map((s) => `"${s}"`)
      .join(", ");

    const content = `---
name: ${cleanSlug}
match_apps: [${appsList}]
---
# Panduan Sparse Skill: ${cleanSlug}
1. Prioritaskan shortcut keyboard atau CLI/API (Tier 1) sebelum klik mouse Tier 3.
2. Catat langkah yang berhasil ke app_ui_skills untuk eksekusi ulang instan.`;

    const fileId = `skill_${cleanSlug.replace(/-/g, "_")}`;
    const path = `~/.config/lirai/brain/skills/${cleanSlug}/SKILL.md`;
    try {
      await liraiIpc.saveCognitionFile({
        fileId,
        path,
        content,
        hotReload: true,
      });
      await loadWorkspace();
      setSelectedId(fileId);
      setShowNewSkillModal(false);
      onNotify({
        kind: "success",
        title: `Sparse Skill '${cleanSlug}' Dibuat`,
        detail: "Otomatis dimuat hanya saat aplikasi match_apps aktif.",
      });
    } catch (err) {
      onNotify({
        kind: "error",
        title: "Gagal membuat skill baru",
        detail: String(err),
      });
    }
  };

  return (
    <div className="space-y-5 pb-8">
      {/* Header Bar */}
      <div className="glass-card p-5 flex flex-col lg:flex-row lg:items-center justify-between gap-4">
        <div>
          <h1 className="text-xl font-semibold text-white flex items-center gap-2">
            <Brain className="w-5 h-5 text-sky-400" />
            Arsitektur Kognitif Modular &amp; Skill Memory
          </h1>
          <p className="text-xs text-slate-300 mt-0.5">
            Atur kepribadian <code className="text-sky-300">SOUL.md</code>, alur
            kerja <code className="text-sky-300">AGENT.md</code>, preferensi{" "}
            <code className="text-sky-300">USER.md</code>, &amp;{" "}
            <strong>Sparse Skill Loading</strong> (maks{" "}
            {workspace?.active_skill_limit ?? 2} skill aktif per aplikasi).
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2.5">
          <div className="inline-flex rounded-xl bg-slate-950/75 border border-slate-800 p-1">
            <button
              onClick={() => setActivePanel("editor")}
              className={`px-3 py-1.5 rounded-lg text-xs font-medium inline-flex items-center gap-1.5 ${
                activePanel === "editor"
                  ? "bg-sky-500/25 text-white border border-sky-400/40"
                  : "text-slate-400 hover:text-slate-200"
              }`}
            >
              <FileCode2 className="w-3.5 h-3.5" />
              Editor Kognisi &amp; Skills
            </button>
            <button
              onClick={() => setActivePanel("ui_skills")}
              className={`px-3 py-1.5 rounded-lg text-xs font-medium inline-flex items-center gap-1.5 ${
                activePanel === "ui_skills"
                  ? "bg-indigo-500/25 text-white border border-indigo-400/40"
                  : "text-slate-400 hover:text-slate-200"
              }`}
            >
              <Table2 className="w-3.5 h-3.5" />
              app_ui_skills ({uiSkills.length})
            </button>
          </div>

          <button
            onClick={handleHotReloadOnly}
            disabled={reloading}
            className="btn-emerald text-xs py-2"
          >
            <RefreshCw
              className={`w-3.5 h-3.5 ${reloading ? "animate-spin" : ""}`}
            />
            Hot-Reload (reload_cognition)
          </button>
        </div>
      </div>

      {activePanel === "editor" ? (
        <div className="grid grid-cols-1 xl:grid-cols-12 gap-4">
          {/* File Explorer Sidebar */}
          <div className="xl:col-span-4 space-y-4">
            {/* System Immutable Section */}
            <div className="glass-card p-4 space-y-2 border-rose-500/30">
              <div className="flex items-center justify-between text-[11px] uppercase tracking-wider font-semibold text-rose-300">
                <span className="flex items-center gap-1.5">
                  <Lock className="w-3.5 h-3.5" />
                  Guardrail Sistem (Root Read-Only)
                </span>
              </div>
              {systemFiles.map((f) => (
                <button
                  key={f.id}
                  onClick={() => setSelectedId(f.id)}
                  className={`w-full text-left rounded-xl p-3 border transition-all ${
                    selectedId === f.id
                      ? "bg-rose-500/15 border-rose-400/50 text-white"
                      : "bg-slate-950/60 border-slate-800 text-slate-300 hover:border-rose-500/35"
                  }`}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-mono text-xs font-semibold">
                      {f.name}
                    </span>
                    <span className="badge-pill bg-rose-500/20 text-rose-200 border-rose-400/40 text-[10px]">
                      <Lock className="w-2.5 h-2.5" />
                      0444 root
                    </span>
                  </div>
                  <div className="font-mono text-[10px] text-slate-400 mt-1 truncate">
                    {f.path}
                  </div>
                </button>
              ))}
            </div>

            {/* User Editable Core Cognition */}
            <div className="glass-card p-4 space-y-2">
              <div className="text-[11px] uppercase tracking-wider font-semibold text-sky-300 flex items-center gap-1.5">
                <BookOpen className="w-3.5 h-3.5" />
                Kognisi Inti User (~/.config/lirai/brain/)
              </div>
              {coreFiles.map((f) => (
                <button
                  key={f.id}
                  onClick={() => setSelectedId(f.id)}
                  className={`w-full text-left rounded-xl p-3 border transition-all ${
                    selectedId === f.id
                      ? "bg-sky-500/15 border-sky-400/50 text-white"
                      : "bg-slate-950/60 border-slate-800 text-slate-300 hover:border-slate-700"
                  }`}
                >
                  <div className="flex items-center justify-between">
                    <span className="font-mono text-xs font-semibold">
                      {f.name}
                    </span>
                    <span className="text-[10px] text-emerald-300">
                      Editable
                    </span>
                  </div>
                  <div className="font-mono text-[10px] text-slate-400 mt-0.5 truncate">
                    {f.path}
                  </div>
                </button>
              ))}
            </div>

            {/* Sparse Skills List */}
            <div className="glass-card p-4 space-y-2.5">
              <div className="flex items-center justify-between">
                <span className="text-[11px] uppercase tracking-wider font-semibold text-indigo-300 flex items-center gap-1.5">
                  <Sparkles className="w-3.5 h-3.5" />
                  Sparse Skills (skills/*/SKILL.md)
                </span>
                <button
                  onClick={() => setShowNewSkillModal(true)}
                  className="px-2 py-1 rounded-lg bg-indigo-500/20 border border-indigo-400/40 text-[11px] text-indigo-200 hover:bg-indigo-500/30 inline-flex items-center gap-1"
                >
                  <Plus className="w-3 h-3" />
                  Skill Baru
                </button>
              </div>
              <p className="text-[11px] text-slate-400">
                Hemat token konteks: hanya 1–2 <code>SKILL.md</code> yang cocok
                dengan <code>match_apps</code> jendela aktif yang dimuat ke
                otak.
              </p>

              <div className="space-y-2">
                {sparseSkills.map((f) => (
                  <button
                    key={f.id}
                    onClick={() => setSelectedId(f.id)}
                    className={`w-full text-left rounded-xl p-3 border transition-all ${
                      selectedId === f.id
                        ? "bg-indigo-500/15 border-indigo-400/50 text-white"
                        : "bg-slate-950/60 border-slate-800 text-slate-300 hover:border-slate-700"
                    }`}
                  >
                    <div className="font-mono text-xs font-semibold">
                      {f.name}
                    </div>
                    {f.match_apps.length > 0 && (
                      <div className="flex flex-wrap gap-1 mt-1.5">
                        {f.match_apps.map((app) => (
                          <span
                            key={app}
                            className="px-1.5 py-0.5 rounded bg-slate-800/90 text-[10px] font-mono text-indigo-200"
                          >
                            {app}
                          </span>
                        ))}
                      </div>
                    )}
                  </button>
                ))}
              </div>
            </div>
          </div>

          {/* Right Live Markdown Editor */}
          <div className="xl:col-span-8 glass-card p-5 flex flex-col">
            {selectedFile ? (
              <>
                <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-3 pb-3.5 border-b border-slate-800">
                  <div>
                    <div className="flex flex-wrap items-center gap-2">
                      <h2 className="text-base font-semibold text-white font-mono">
                        {selectedFile.name}
                      </h2>
                      {selectedFile.read_only ? (
                        <span className="badge-pill bg-rose-500/20 text-rose-200 border-rose-400/45">
                          <Lock className="w-3 h-3" />
                          Root Read-Only (Terkunci Kernel)
                        </span>
                      ) : (
                        <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/35">
                          Dapat Diedit + Hot-Reload
                        </span>
                      )}
                      {isDirty && (
                        <span className="badge-pill bg-amber-500/20 text-amber-200 border-amber-400/40">
                          Belum Disimpan
                        </span>
                      )}
                    </div>
                    <div className="text-xs font-mono text-slate-400 mt-1">
                      {selectedFile.path} • {selectedFile.owner_label} (
                      {selectedFile.permissions})
                    </div>
                  </div>

                  {selectedFile.read_only ? (
                    <button
                      onClick={handleTestImmutableGuard}
                      className="btn-danger text-xs py-1.5 shrink-0"
                    >
                      <ShieldAlert className="w-3.5 h-3.5" />
                      Uji Blokir Write Non-Root
                    </button>
                  ) : (
                    <div className="flex items-center gap-2 shrink-0">
                      <button
                        onClick={() => handleSave(false)}
                        disabled={saving || !isDirty}
                        className="btn-secondary text-xs py-1.5"
                      >
                        <Save className="w-3.5 h-3.5" />
                        Simpan
                      </button>
                      <button
                        onClick={() => handleSave(true)}
                        disabled={saving}
                        className="btn-primary text-xs py-1.5"
                      >
                        <RefreshCw className="w-3.5 h-3.5" />
                        Simpan &amp; Hot-Reload
                      </button>
                    </div>
                  )}
                </div>

                {/* Read-Only Immutable Explanation Banner */}
                {selectedFile.read_only && (
                  <div className="mt-3.5 rounded-xl bg-rose-950/35 border border-rose-500/35 p-3.5 text-xs text-rose-100 flex items-start gap-2.5">
                    <Lock className="w-4 h-4 text-rose-400 shrink-0 mt-0.5" />
                    <div>
                      <strong>Aturan Mutlak Tidak Bisa Diubah:</strong>{" "}
                      <code>/etc/lirai/AGENT_SYSTEM.md</code> dimiliki oleh{" "}
                      <code>root:root (0444)</code> dan memuat 6 guardrail inti
                      (Tier 1→2→3, wajib BTRFS RO Snapshot, Taint Rule anti
                      prompt-injection, kunci ~/.ssh saat TAINTED, wajib{" "}
                      <code>physical_nonce</code> Ring 3, dan SecLab Scope
                      Guard). Editor dikunci read-only.
                    </div>
                  </div>
                )}

                {/* Code Editor Textarea */}
                <div className="mt-4 flex-1 flex flex-col">
                  <textarea
                    value={draftContent}
                    onChange={(e) => {
                      if (!selectedFile.read_only) {
                        setDraftContent(e.target.value);
                      }
                    }}
                    readOnly={selectedFile.read_only}
                    spellCheck={false}
                    rows={18}
                    className={`w-full flex-1 min-h-[380px] rounded-xl p-4 font-mono text-xs leading-relaxed border focus:outline-none transition-all resize-y ${
                      selectedFile.read_only
                        ? "bg-slate-950/85 border-rose-500/30 text-slate-300 cursor-not-allowed select-text"
                        : "bg-slate-950/80 border-slate-700/70 text-sky-100 focus:border-sky-400/70 focus:ring-2 focus:ring-sky-500/20"
                    }`}
                  />

                  <div className="mt-3 flex flex-wrap items-center justify-between gap-2 text-[11px] text-slate-400">
                    <span>
                      Terakhir reload di{" "}
                      <code className="text-sky-300">lirai-brain</code>:{" "}
                      {workspace?.last_reload_at ?? "-"}
                    </span>
                    <span>
                      {draftContent.split("\n").length} baris •{" "}
                      {draftContent.length} karakter
                    </span>
                  </div>
                </div>
              </>
            ) : null}
          </div>
        </div>
      ) : (
        /* Learned app_ui_skills Table */
        <div className="glass-card p-5 space-y-4">
          <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-2">
            <div>
              <h2 className="text-base font-semibold text-white">
                Tabel Skill Memory Terpelajari (SQLite:{" "}
                <code className="text-sky-300">app_ui_skills</code> di{" "}
                <code className="text-emerald-300">@lirai_state</code>)
              </h2>
              <p className="text-xs text-slate-400 mt-0.5">
                Langkah multi-tahap yang terverifikasi sukses oleh{" "}
                <code>orchestrator.rs</code> disimpan di sini agar tugas serupa
                berjalan jauh lebih cepat dan akurat.
              </p>
            </div>
            <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/35 self-start">
              <CheckCircle2 className="w-3.5 h-3.5" />
              {uiSkills.length} Skill Terverifikasi
            </span>
          </div>

          <div className="overflow-x-auto rounded-xl border border-slate-800">
            <table className="w-full text-left text-xs">
              <thead className="bg-slate-950/80 text-slate-400 uppercase text-[11px]">
                <tr>
                  <th className="px-4 py-3">App Class</th>
                  <th className="px-4 py-3">Task Signature</th>
                  <th className="px-4 py-3">Sukses</th>
                  <th className="px-4 py-3">Diperbarui</th>
                  <th className="px-4 py-3 text-right">Verified Steps JSON</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-800/80 bg-slate-900/40">
                {uiSkills.map((skill) => {
                  const expanded = expandedSkillId === skill.id;
                  return (
                    <React.Fragment key={skill.id}>
                      <tr className="hover:bg-slate-800/35">
                        <td className="px-4 py-3 font-mono font-medium text-sky-200">
                          {skill.app_class}
                        </td>
                        <td className="px-4 py-3 font-mono text-slate-100">
                          {skill.task_signature}
                        </td>
                        <td className="px-4 py-3">
                          <span className="badge-pill bg-emerald-500/15 text-emerald-200 border-emerald-400/35">
                            {skill.success_count}× sukses
                          </span>
                        </td>
                        <td className="px-4 py-3 text-slate-400 font-mono">
                          {skill.updated_at}
                        </td>
                        <td className="px-4 py-3 text-right">
                          <button
                            onClick={() =>
                              setExpandedSkillId(expanded ? null : skill.id)
                            }
                            className="px-2.5 py-1 rounded-lg bg-slate-800 hover:bg-slate-700 text-slate-200 text-[11px]"
                          >
                            {expanded ? "Sembunyikan Steps" : "Lihat Steps"}
                          </button>
                        </td>
                      </tr>
                      {expanded && (
                        <tr className="bg-slate-950/75">
                          <td colSpan={5} className="px-4 py-3">
                            <pre className="font-mono text-[11px] text-indigo-200 overflow-x-auto whitespace-pre-wrap">
                              {JSON.stringify(
                                JSON.parse(skill.verified_steps_json),
                                null,
                                2,
                              )}
                            </pre>
                          </td>
                        </tr>
                      )}
                    </React.Fragment>
                  );
                })}
              </tbody>
            </table>
          </div>
        </div>
      )}

      {/* New Sparse Skill Modal */}
      {showNewSkillModal && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/75 backdrop-blur-sm p-4">
          <div className="glass-panel rounded-2xl w-full max-w-md p-6 space-y-4 border-indigo-400/40">
            <div className="flex items-start justify-between">
              <div>
                <h3 className="text-base font-semibold text-white">
                  Tambah Sparse Skill Baru (SKILL.md)
                </h3>
                <p className="text-xs text-slate-400 mt-0.5">
                  Akan disimpan di{" "}
                  <code>~/.config/lirai/brain/skills/&lt;nama&gt;/SKILL.md</code>
                </p>
              </div>
              <button
                onClick={() => setShowNewSkillModal(false)}
                className="text-slate-400 hover:text-white"
              >
                <X className="w-5 h-5" />
              </button>
            </div>

            <form onSubmit={handleCreateSparseSkill} className="space-y-3.5">
              <div>
                <label className="block text-xs text-slate-300 mb-1">
                  Nama Folder Skill (slug)
                </label>
                <input
                  type="text"
                  value={newSkillSlug}
                  onChange={(e) => setNewSkillSlug(e.target.value)}
                  className="glass-input w-full font-mono text-xs"
                  required
                />
              </div>
              <div>
                <label className="block text-xs text-slate-300 mb-1">
                  match_apps (pisahkan dengan koma)
                </label>
                <input
                  type="text"
                  value={newSkillApps}
                  onChange={(e) => setNewSkillApps(e.target.value)}
                  placeholder="code, zed, firefox"
                  className="glass-input w-full font-mono text-xs"
                  required
                />
              </div>
              <div className="flex justify-end gap-2 pt-1">
                <button
                  type="button"
                  onClick={() => setShowNewSkillModal(false)}
                  className="btn-secondary text-xs"
                >
                  Batal
                </button>
                <button type="submit" className="btn-primary text-xs">
                  Buat &amp; Hot-Reload
                </button>
              </div>
            </form>
          </div>
        </div>
      )}
    </div>
  );
};
