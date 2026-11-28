---
name: gaming-proton
match_apps: ["steam", "lutris", "heroic", "bottles", "gamescope", "gamemoded", "wine"]
---
# Panduan Gaming, Steam Proton & Bottles
1. Saat game fullscreen atau launcher (`steam`, `bottles`, `heroic`, `lutris`, `gamescope`) aktif, picu **Gaming Auto-Yield**: lepaskan bobot LLM/Vision dari VRAM (`vram_manager.rs`) dan nonaktifkan efek blur KWin sementara agar FPS maksimal dan frame pacing stabil.
2. Untuk instalasi & peluncuran game Windows, gunakan **Steam + Proton** dengan pembungkus **`gamemoderun %command%`** (memanfaatkan `gamemode` dan kernel `linux-zen` berlatensi rendah) atau **Bottles** untuk launcher non-Steam.
3. Prioritaskan Tier 1 (`AppHub`, `SysControl` audio/refresh-rate, KWin fullscreen/VRR) daripada mengklik UI game lewat mouse visual.

## Keamanan Anti-Cheat & Kendali Input
- **Dilarang keras** menyuntikkan klik/gerakan mouse `libei` (`MouseMoveClick`, `MouseDrag`, `KeyTypeOrCombo`) ke dalam jendela game aktif yang menggunakan anti-cheat (EAC, BattlEye, dll.) untuk mencegah false-positive ban.
- Saat pengguna menggerakkan mouse fisik atau menekan `ESC`, `HumanYield` wajib langsung membebaskan kontrol dalam `< 10 ms`.
- Jika suara mikrofon sedang dipakai untuk voice-chat tim, hindari menyela pengguna dengan TTS kecuali dipanggil eksplisit lewat `"Hey Lirai"` atau `Super+Space`.
