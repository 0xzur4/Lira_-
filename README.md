# Lirai OS v2.1

> [!IMPORTANT]
> **Experimental & Educational Project Disclaimer**
>
> **Lirai OS is strictly an experimental and educational operating system project built for testing, prototyping, and learning.** It is **not** intended for production deployment, daily mission-critical use, or high-assurance security environments. Use it in virtual machines (VirtualBox, QEMU/KVM) or dedicated test hardware only.

Lirai OS v2.1 is an AI-native desktop OS prototype built on **Arch Linux (`linux-zen`)** and **KDE KWin Minimal (Wayland)** — strictly **without `plasmashell`**. It explores strict Linux privilege separation, adaptive multi-tier UI automation (OS API -> `AT-SPI2` -> visual `libei`), full-duplex local voice interaction, transactional read-only BTRFS rollback, kernel-enforced `nftables` containment, and an optional zero-AI **Pure OS Mode**.

> **Zero Bundled AI Weights:** The installable ISO (`LiraiOS-v2.1-x86_64.iso`, ~2.9 GiB zstd SquashFS) ships **no** local AI model weights. On first login, the First-Boot Wizard offers three choices: (1) auto-recommended local pack based on detected hardware, (2) custom Hugging Face / local `.gguf` import, or (3) **Continue Without AI (Pure OS Mode)** with 0 MB downloaded and `lirai-brain`/`lirai-voice` stopped and disabled.

---

## Architecture Overview

Lirai OS v2.1 separates privileged OS operations from unprivileged user-session desktop and AI services across dedicated IPC sockets:

### 1. Privilege-Separated Rust Daemons (`crates/`)
- **`lirai-proto`**: Shared length-prefixed JSON IPC protocol (`4-byte BE u32` framing, 8 MiB max frame), `RingLevel` (Ring 1–3), `TaintContext`, all 18 `ToolCall` variants, WCAG 2.1 AA `ThemeTokens`, `VoiceEvent`, `HumanYieldSignal`, HMAC-SHA256 + 30s TTL `PhysicalNonce`, `HardwareProfile`, `BtrfsSnapshotManifest`, `SecLabMode`/`SecLabScope`, and cross-platform socket paths (`/run/lirai-sys/priv.sock` and `$XDG_RUNTIME_DIR/lirai/{core,voice,brain}.sock`).
- **`lirai-privileged`** *(systemd system daemon, root with minimal capabilities, group `lirai`)*: Enforces Ring 1–3 policy and taint guards, creates read-only BTRFS snapshots (`btrfs subvolume snapshot -r`) and `< 1 s` `--reflink` rollbacks without touching `@lirai_state`, manages `nftables` (`Daily Shield` vs `SecLab Standard` rootless vs `SecLab NetAudit` rootful with kernel cgroup `0x00100001` egress scope enforcement), runs Sentinel anomaly checks, and watches physical `evdev` strictly for `REL_X`/`REL_Y`/`KEY_ESC` to emit a boolean `HumanYield` signal (`< 10 ms`, zero keylogger surface — desktop users are never placed in the `input` group).
- **`lirai-core`** *(user daemon)*: Native KWin control via D-Bus, `AT-SPI2` structured UI tree reader (`< 1,500` token budget), `libei` virtual mouse/keyboard with cubic Bezier trajectories and instant human yield, on-demand visual grounding (`< 65%` co-driving clarification guard), atomic WCAG AA theme sync, Universal App Hub (`Flatpak`, `pacman`, Steam/Proton/GameMode, Bottles, Waydroid on `linux-zen` `binder_linux`, 16 GB + `/dev/kvm` gate for WinBoat), and Creator/Gaming Auto-Yield.
- **`lirai-voice`** *(user daemon, optional — disabled in Pure OS Mode)*: Local CPU-only PipeWire full-duplex audio pipeline with NLMS echo cancellation, wake word & VAD (`< 30 ms` barge-in flush), streaming STT, clause-chunked TTS routing, and `< 150 ms` `/think` audio fillers.
- **`lirai-brain`** *(user daemon, optional — disabled in Pure OS Mode)*: Cognitive loader (immutable system policy + user files + sparse active-app `SKILL.md`), SQLite WAL state store (`@lirai_state`), hardware profiler & honest RAM compatibility evaluator (`Lite` 8 GB / `Standard` 16 GB / `Workstation` 32+ GB), VRAM auto-sleep/yield/OOM downgrade ladder, dual GBNF grammars (`/no_think` speech-first vs `/think` reasoning), semantic file indexer, and 4-step `Observe -> Think -> Act -> Verify` orchestrator with a 3-retry loop guard.
- **`lirai-lan-worker`**: Optional authenticated mDNS-SD (`_lirai-infer._tcp.local`) TCP inference offload worker with constant-time HMAC-SHA256 pairing auth for offloading prompts to a stronger LAN GPU host.

### 2. Two-Layer Wayland Desktop UI (`lirai-hud/` & `lirai-studio-ui/`)
- **`lirai-hud`** *(always-on Qt6/QML + `layer-shell-qt` + `KF6WindowSystem`, ~45–65 MB RAM)*: Native Wayland Layer-Shell desktop chrome over KWin Minimal with seven surfaces — `DesktopBackdrop.qml` (`LayerBackground` aurora backdrop), `TopStatusBar.qml` (with Pure OS `[Aktifkan AI]` toggle), `FloatingDock.qml` (including a Live-ISO-only `Install OS` Calamares launcher), `VoiceIntentBar.qml`, `LiveActionFeed.qml`, `PermissionDialog.qml` (physical click verification for Ring 3 `physical_nonce`), and click-through `CursorAuraEffect.qml`.
- **`lirai-studio-ui`** *(on-demand Tauri v2 + React + TypeScript + Tailwind, 0 MB RAM when closed)*: Exits cleanly on window close (`app.exit(0)`), embeds production `dist/` via `--features custom-protocol`, and provides six views: `FirstBootWizard.tsx` (with graphical IANA Time Zone picker, WIB/WITA/WIT presets, Live ISO Calamares button, and 3 AI setup choices), `ModelBrowserView.tsx`, `AppHubView.tsx`, `UndoHistoryView.tsx`, `CognitionEditor.tsx`, and `SecLabScopeView.tsx`.

### 3. Modular Cognitive Architecture (`system-cognition/`)
- **`etc/AGENT_SYSTEM.md`**: Root read-only (`0444`) immutable system guardrails installed at `/etc/lirai/AGENT_SYSTEM.md` (Tier 1->2->3 priority, mandatory BTRFS RO snapshot before writes, Taint Rule, Ring 3 `physical_nonce`, SecLab scope boundary).
- **`etc/seclab_scope.json` & `etc/nftables/{daily-shield,seclab-scope}.nft`**: Default loopback + RFC1918 lab scope (`127.0.0.0/8`, `10.10.0.0/16`) and kernel-enforced `nftables` profiles.
- **`default-home/{SOUL,AGENT,USER}.md` & `default-home/skills/*/SKILL.md`**: User-editable personality, operational loop, preferences, and 5 sparse app-matched skills (`creative-studio`, `office-docs`, `gaming-proton`, `seclab-whitehat`, `android-waydroid`).

### 4. OS Packaging & Installer (`iso-builder/`)
- **`archiso` + `linux-zen` + `Calamares` + `AppArmor` + `sbctl` + `Plymouth`**:
  - Configures 5 BTRFS subvolumes (`@` -> `/`, `@home` -> `/home`, `@lirai_state` -> `/var/lib/lirai-state`, `@lirai_snapshots` -> `/.lirai_snapshots`, `@seclab` -> `/var/lib/lirai-seclab`) with `compress=zstd:1,noatime` and optional LUKS2 encryption.
  - Boots `linux-zen` with `lsm=landlock,lockdown,yama,integrity,apparmor,bpf quiet splash` and post-install `sbctl` Secure Boot signing.
  - Enforces zero `plasmashell` in the rootfs via `NoExtract` + post-pacstrap pacman hooks, AppArmor confinement profiles for all 4 user daemons/HUD, Live ISO SDDM autologin (`lirai`/`lirai`, cleanly stripped post-install), and offline-ready Calamares graphical locale/timezone selection.

---

## Repository Structure

```text
.
├── Cargo.toml                     # Rust workspace root (6 member crates)
├── LiraiOS-Plan.md                # Full engineering specification (Indonesian)
├── README.md                      # Project overview (this file)
├── .gitignore
├── crates/
│   ├── lirai-proto/               # Shared IPC framing, ToolCall, Ring, Taint, Theme, Security types
│   ├── lirai-privileged/          # Root minimal-caps daemon (BTRFS, nftables, SecLab, Sentinel, evdev yield)
│   ├── lirai-core/                # User daemon (KWin, AT-SPI2, libei, Vision, Theme, App Hub, FS)
│   ├── lirai-voice/               # Full-duplex PipeWire AEC, VAD/Wake, STT, TTS pipeline
│   ├── lirai-brain/               # Cognition loader, SQLite-vec, profiler, VRAM manager, Dual GBNF, orchestrator
│   └── lirai-lan-worker/          # Optional mDNS-SD authenticated LAN inference offload daemon
├── lirai-hud/                     # Always-on Qt6/QML + layer-shell-qt + KF6WindowSystem HUD
│   ├── CMakeLists.txt
│   ├── src/                       # main.cpp, ipc_client.{h,cpp}, theme_model.{h,cpp}
│   ├── qml/                       # DesktopBackdrop, TopStatusBar, FloatingDock, VoiceIntentBar, LiveActionFeed, PermissionDialog, CursorAuraEffect
│   └── tests/verify_hud.py        # Static CMake/C++/QML binding verifier
├── lirai-studio-ui/               # On-demand Tauri v2 + React + Tailwind management UI
│   ├── src/components/            # FirstBootWizard, ModelBrowserView, AppHubView, UndoHistoryView, CognitionEditor, SecLabScopeView
│   └── src-tauri/                 # Independent Tauri v2 Rust backend (custom-protocol embedded dist)
├── system-cognition/              # Single source of truth for guardrails, nftables, and cognition templates
│   ├── etc/                       # AGENT_SYSTEM.md, seclab_scope.json, nftables/*.nft
│   └── default-home/              # SOUL.md, AGENT.md, USER.md, skills/*/SKILL.md
└── iso-builder/                   # Archiso profile, Calamares BTRFS/LUKS2, AppArmor, systemd, Plymouth
    ├── profiledef.sh
    ├── packages.x86_64
    ├── pacman.conf
    ├── airootfs/
    ├── build-iso.sh               # Full workspace + HUD + Studio UI + mkarchiso pipeline
    ├── test-qemu.sh               # QEMU/KVM UEFI harness (--mode lite 8G | --mode standard 16G)
    └── validate_configs.py        # Static validator for cognition, systemd, AppArmor, Calamares & archiso
```

---

## Build & Verification Commands

### Rust Workspace (6 Crates)
```bash
cargo test --workspace --all-targets
cargo build --workspace --release
```

### Qt6/QML Wayland HUD (`lirai-hud`)
```bash
# Static CMake / C++20 / QML binding verification (cross-platform)
python lirai-hud/tests/verify_hud.py

# Native Linux Arch/Qt6 build
cmake -B lirai-hud/build -S lirai-hud -G Ninja -DCMAKE_BUILD_TYPE=Release
cmake --build lirai-hud/build
```

### Tauri v2 Studio UI (`lirai-studio-ui`)
```bash
pnpm --dir lirai-studio-ui install
pnpm --dir lirai-studio-ui exec tsc --noEmit
pnpm --dir lirai-studio-ui build

# Production Rust binary with embedded dist/ (custom-protocol)
cargo test --manifest-path lirai-studio-ui/src-tauri/Cargo.toml --lib --features custom-protocol
cargo build --manifest-path lirai-studio-ui/src-tauri/Cargo.toml --release --features custom-protocol
```

### Cognition & Archiso Config Validation
```bash
python iso-builder/validate_configs.py
```

### Building the Bootable ISO (Arch Linux Host or Arch WSL2 Chroot)
```bash
sudo ./iso-builder/build-iso.sh --clean
# Outputs: iso-builder/out/LiraiOS-v2.1-x86_64.iso (+ .sha256)
```

---

## Testing in Virtual Machines

### QEMU / KVM (Linux Host)
`iso-builder/test-qemu.sh` launches UEFI (`OVMF`) with PipeWire audio, VirtIO-GL graphics, and a 60 GB virtual disk:
```bash
# Mode Lite profile (8 GB RAM, 4 vCPUs)
./iso-builder/test-qemu.sh --mode lite --iso ./out/LiraiOS-v2.1-x86_64.iso

# Mode Standard profile (16 GB RAM, 8 vCPUs)
./iso-builder/test-qemu.sh --mode standard --iso ./out/LiraiOS-v2.1-x86_64.iso
```

### VirtualBox (Windows / Linux / macOS Host)
1. Create a new VM (**Type:** Linux, **Version:** Arch Linux 64-bit).
2. Allocate **>= 4–8 GB RAM** (8 GB recommended for Mode Lite, 16 GB for Mode Standard), **4+ vCPUs**, and a **>= 40–60 GB** virtual disk.
3. Under **System -> Motherboard**, enable **EFI (special OSes only)**.
4. Under **Display -> Screen**, select **VMSVGA**, allocate **128 MB Video Memory**, and enable 3D Acceleration if supported on your host.
5. Attach `out/LiraiOS-v2.1-x86_64.iso` as the optical drive and boot. The Live ISO auto-logs into user `lirai` (password `lirai`) on KDE KWin Minimal Wayland with the Qt6 HUD and First-Boot Wizard (including the graphical Time Zone Picker and 1-click Calamares installer).

---

## Full Specification & License

- **Engineering Specification (Indonesian):** See [LiraiOS-Plan.md](LiraiOS-Plan.md) for the complete architecture, audit log, BTRFS/SQLite/IPC schemas, and step-by-step acceptance criteria.
- **License:** Dual-licensed under **MIT OR Apache-2.0** (see [Cargo.toml](Cargo.toml)).
