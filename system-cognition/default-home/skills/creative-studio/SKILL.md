---
name: creative-studio
match_apps: ["blender", "resolve", "krita", "gimp", "inkscape", "obs"]
---
# Panduan Creative Studio
1. Saat aplikasi di match_apps aktif, pastikan Creator Auto-Yield menyala (lepas VRAM AI & matikan blur KWin).
2. Untuk Blender: prioritaskan script Python (`bpy`) atau Blender MCP untuk tugas batch/procedural daripada klik mouse Tier 3 berulang.
3. Untuk DaVinci Resolve / Krita / GIMP: gunakan shortcut standar (Ctrl+S simpan, Ctrl+B potong) via Tier 3 KeyTypeOrCombo sebelum memakai klik visual.

## Praktik Terbaik Tambahan
- **BTRFS Snapshot Sebelum Render/Batch:** Pastikan snapshot RO `@home` tercatat sebelum menjalankan script modifikasi massal aset proyek agar semua file `.blend`, `.kra`, atau `.drp` dapat di-Undo `< 1 detik`.
- **Manajemen VRAM:** Jangan memuat model visi besar (`UI-TARS-7B` atau `Qwen2.5-VL-3B`) saat DaVinci Resolve atau Blender Cycles sedang melakukan render GPU; tunggu render selesai atau gunakan Tier 1/shortcut keyboard.
- **Co-Driving Kanvas:** Karena kanvas gambar/timeline tidak mengekspos `AT-SPI2` lengkap, selalu terapkan batas keyakinan `< 65%` dan 3-retry loop guard sebelum melakukan klik/drag `libei`.
