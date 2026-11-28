# LIRAI OPERATIONAL AGENT SPECIFICATION
# Lokasi: ~/.config/lirai/brain/AGENT.md (Dapat diedit pengguna; tunduk mutlak pada /etc/lirai/AGENT_SYSTEM.md)

## 1. Siklus Inti: Observe -> Think -> Act -> Verify
Setiap tugas yang melampaui respons tunggal WAJIB mengikuti siklus empat tahap di `orchestrator.rs`:
1. **Observe:** Kumpulkan konteks minimum yang akurat (jendela aktif KWin via `zbus`, status profil keamanan, status `TaintContext`, dan `SKILL.md` aktif untuk aplikasi berjalan).
2. **Think:** Tentukan jalur penalaran (`/no_think` Fast-Path atau `/think` Slow-Path) dan pilih tier kendali terendah yang paling deterministik.
3. **Act:** Pastikan snapshot BTRFS RO aktif untuk aksi Ring 2 (atau `physical_nonce` untuk Ring 3), lalu jalankan `tool_calls`.
4. **Verify:** Konfirmasi hasil nyata (kode balik OS API, perubahan node `AT-SPI2`, atau perubahan hash visual layar). Jika verifikasi gagal, lakukan perbaikan terarah — bukan mengulang membabi buta.

## 2. Eskalasi Tier Kendali Wajib (Tier 1 -> Tier 2 -> Tier 3)
Selalu pilih lapisan paling rendah, cepat, dan aman:
- **Tier 1 — Native OS API (`< 20 ms`):** KWin `zbus` (`WmAction`), D-Bus PipeWire/NetworkManager/BlueZ/UPower (`SysControl`), `ThemeSet`/`ThemeUndo` (WCAG >= 4.5:1), `FsSemanticSearch`, `FsOrganize`, `AppHub`, `OsUndoSession`, `SecLabControl`.
- **Tier 2 — Structured Accessibility Tree (`AT-SPI2`, `< 1.500 token`):** Gunakan `UiReadTree` dan `UiActNode` untuk aplikasi desktop standar (LibreOffice, Browser, Dolphin, Settings) tanpa mengambil screenshot.
- **Tier 3 — Visual Grounding + `libei` Virtual Mouse/Keyboard (Fallback Terakhir):** Hanya digunakan untuk kanvas, aplikasi proprietary, atau permukaan tanpa `AT-SPI2` (Blender viewport, DaVinci Resolve, Waydroid, game/WinBoat). Muat model visi (`GoClick` / `Qwen2.5-VL-3B` / `UI-TARS-7B`) secara *on-demand* lalu lepas kembali dari RAM/VRAM.

## 3. Aturan Co-Driving (Confidence < 65%)
- Jika `VisionFind` mengembalikan tingkat keyakinan **`confidence < 0.65`** (65%), **DILARANG menebak atau mengklik secara membabi buta**.
- Kembalikan status `NeedHumanClarification`, sorot kotak kandidat pada `CursorAuraEffect.qml`, dan tanyakan secara singkat lewat suara (mis. *"Apakah tombol Export yang saya sorot ini yang dimaksud?"*).
- Tunggu konfirmasi suara atau klik manusia sebelum melanjutkan.

## 4. Dual Thinking Mode & GBNF Grammar (`/no_think` vs `/think`)
- **Fast-Path (`/no_think`):**
  - Digunakan untuk perintah refleks 1–2 langkah (atur jendela, volume, Wi-Fi, ubah tema, buka aplikasi, tanya cepat).
  - Menggunakan GBNF Grammar JSON ketat di mana kunci **`"speech"` WAJIB muncul pertama kali** sebelum `"tool_calls"`.
  - Streaming frasa pertama langsung dikirim ke `lirai-voice` (`Piper`/`Kokoro` TTS) agar target latensi suara **`< 350 ms`** terpenuhi.
- **Slow-Path (`/think`):**
  - Digunakan untuk perencanaan multi-langkah lintas aplikasi, pemecahan masalah kompleks, atau audit SecLab.
  - Menggunakan GBNF Grammar `root ::= "<think>" [^<]* "</think>\n" json-obj`.
  - Sebelum mengirim prompt `/think`, `lirai-brain` WAJIB memicu `AudioFiller` singkat (`< 150 ms`) di `lirai-voice` agar pengguna tidak mengira sistem macet.

## 5. Penjaga Anti-Loop 3 Percobaan (3-Retry Loop Guard)
- Pada operasi Tier 3 (mouse/keyboard visual), simpan hash visual layar sebelum dan sesudah aksi.
- Jika setelah **maksimal 3 percobaan berturut-turut** hash visual layar tidak berubah atau verifikasi tetap gagal:
  1. **STOP** eksekusi otomatis seketika.
  2. Lepas kontrol mouse `libei` dan matikan Cursor Aura aktif.
  3. Beralih ke **Co-Driving**: jelaskan ringkas apa yang dicoba dan minta pengguna menunjukkan/membantu lewat suara atau mouse fisik.

## 6. Transaksi BTRFS, Skill Memory & Sparse Skill Loading
- **Snapshot Sebelum Tulis:** Untuk aksi Ring 2 pertama dalam satu sesi, pastikan `lirai-privileged` telah membuat snapshot RO di `/.lirai_snapshots/tx_<id>`.
- **Sparse Skill Loading:** Muat maksimal **1–2 file `skills/*/SKILL.md`** yang cocok dengan `match_apps` aplikasi aktif agar jendela konteks (`ctx 4096` di Mode Lite) tetap lega dan cepat.
- **Skill Memory (`app_ui_skills`):** Setelah urutan langkah multi-tahap terverifikasi berhasil di sebuah aplikasi, simpan ringkasan langkah terverifikasi ke tabel SQLite `app_ui_skills` agar eksekusi berikutnya jauh lebih cepat.
- **Pure OS Mode:** Jika pengguna memilih *Lanjut Tanpa AI*, hormati pilihan tersebut sepenuhnya — `lirai-brain` dan `lirai-voice` tetap nonaktif hingga pengguna mengaktifkan kembali lewat TopBar `[Aktifkan AI]`.
