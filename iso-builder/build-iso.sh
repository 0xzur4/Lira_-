#!/usr/bin/env bash
# Lirai OS v2.1 — Complete Archiso Build Pipeline
# Builds Rust workspace, Qt6 lirai-hud, Tauri v2 lirai-studio-ui, stages binaries &
# cognition configs into airootfs, executes mkarchiso, and writes SHA-256 checksum.
#
# Target Artifact: out/LiraiOS-v2.1-x86_64.iso (~2.2-2.8 GB, zstd SquashFS)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
AIROOTFS="${SCRIPT_DIR}/airootfs"
WORK_DIR="${SCRIPT_DIR}/work"
OUT_DIR="${SCRIPT_DIR}/out"
SKIP_BUILD=0
CLEAN_WORK=0

usage() {
    cat <<'EOF'
Usage: ./iso-builder/build-iso.sh [OPTIONS]

Options:
  --skip-build     Skip compiling Rust/Qt6/Tauri artifacts (stage existing binaries only)
  --clean          Remove previous work/ directory before running mkarchiso
  --work <dir>     Custom archiso work directory (default: iso-builder/work)
  --out <dir>      Custom ISO output directory (default: iso-builder/out)
  -h, --help       Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --skip-build)
            SKIP_BUILD=1
            shift
            ;;
        --clean)
            CLEAN_WORK=1
            shift
            ;;
        --work)
            WORK_DIR="$2"
            shift 2
            ;;
        --out)
            OUT_DIR="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "[ERROR] Unknown argument: $1" >&2
            usage
            exit 1
            ;;
    esac
done

log() {
    printf '\n[LiraiOS Build] %s\n' "$*"
}

die() {
    printf '[ERROR] %s\n' "$*" >&2
    exit 1
}

# 1. Verify strict architecture invariant: NEVER include plasmashell / plasma-workspace
log "Step 1/6: Verifying package manifest (strictly no plasmashell)..."
if grep -Eq '^[[:space:]]*(plasmashell|plasma-workspace|plasma-desktop)[[:space:]]*$' "${SCRIPT_DIR}/packages.x86_64"; then
    die "packages.x86_64 contains forbidden plasma-workspace/plasmashell package!"
fi

# 2. Sync Single-Source-of-Truth system-cognition files into airootfs
log "Step 2/6: Syncing system-cognition templates and nftables rules into airootfs..."
install -d -m 0755 \
    "${AIROOTFS}/etc/lirai" \
    "${AIROOTFS}/etc/nftables" \
    "${AIROOTFS}/usr/share/lirai/default-home" \
    "${AIROOTFS}/usr/bin" \
    "${AIROOTFS}/.lirai_snapshots" \
    "${AIROOTFS}/var/lib/lirai-state" \
    "${AIROOTFS}/var/lib/lirai-seclab"

install -m 0444 "${REPO_ROOT}/system-cognition/etc/AGENT_SYSTEM.md" "${AIROOTFS}/etc/lirai/AGENT_SYSTEM.md"
install -m 0644 "${REPO_ROOT}/system-cognition/etc/seclab_scope.json" "${AIROOTFS}/etc/lirai/seclab_scope.json"
install -m 0640 "${REPO_ROOT}/system-cognition/etc/nftables/daily-shield.nft" "${AIROOTFS}/etc/nftables/daily-shield.nft"
install -m 0640 "${REPO_ROOT}/system-cognition/etc/nftables/seclab-scope.nft" "${AIROOTFS}/etc/nftables/seclab-scope.nft"

if command -v rsync >/dev/null 2>&1; then
    rsync -a --delete "${REPO_ROOT}/system-cognition/default-home/" "${AIROOTFS}/usr/share/lirai/default-home/"
else
    rm -rf "${AIROOTFS}/usr/share/lirai/default-home"
    cp -a "${REPO_ROOT}/system-cognition/default-home" "${AIROOTFS}/usr/share/lirai/default-home"
fi

# 3. Build Rust workspace, Qt6 lirai-hud, and Tauri v2 lirai-studio-ui
if [[ "${SKIP_BUILD}" -eq 0 ]]; then
    log "Step 3/6: Building Rust workspace daemons (release)..."
    command -v cargo >/dev/null 2>&1 || die "cargo is required (or pass --skip-build)"
    (cd "${REPO_ROOT}" && cargo build --workspace --release)

    log "Step 3b/6: Building Qt6/QML Layer-Shell HUD (lirai-hud)..."
    command -v cmake >/dev/null 2>&1 || die "cmake is required (or pass --skip-build)"
    cmake -B "${REPO_ROOT}/lirai-hud/build" -S "${REPO_ROOT}/lirai-hud" -G Ninja -DCMAKE_BUILD_TYPE=Release
    cmake --build "${REPO_ROOT}/lirai-hud/build"

    log "Step 3c/6: Building on-demand Tauri v2 Studio UI (lirai-studio-ui)..."
    command -v pnpm >/dev/null 2>&1 || die "pnpm is required (or pass --skip-build)"
    if [[ -f "${REPO_ROOT}/lirai-studio-ui/pnpm-lock.yaml" ]]; then
        pnpm --dir "${REPO_ROOT}/lirai-studio-ui" install --frozen-lockfile
    else
        pnpm --dir "${REPO_ROOT}/lirai-studio-ui" install
    fi
    pnpm --dir "${REPO_ROOT}/lirai-studio-ui" build
    if [[ -f "${REPO_ROOT}/lirai-studio-ui/src-tauri/Cargo.toml" ]]; then
        cargo build --manifest-path "${REPO_ROOT}/lirai-studio-ui/src-tauri/Cargo.toml" --release --features custom-protocol
    fi
else
    log "Step 3/6: Skipping compilation (--skip-build)."
fi

# 4. Stage compiled binaries into airootfs/usr/bin/
log "Step 4/6: Staging compiled Lirai OS binaries into airootfs/usr/bin/..."
RUST_BINS=(
    "lirai-privileged"
    "lirai-core"
    "lirai-voice"
    "lirai-brain"
    "lirai-lan-worker"
)

for bin in "${RUST_BINS[@]}"; do
    src="${REPO_ROOT}/target/release/${bin}"
    if [[ -f "${src}" ]]; then
        install -m 0755 "${src}" "${AIROOTFS}/usr/bin/${bin}"
        echo "  staged: /usr/bin/${bin}"
    else
        echo "  [WARN] Binary not found at ${src} (skipped)"
    fi
done

HUD_BIN="${REPO_ROOT}/lirai-hud/build/lirai-hud"
if [[ -f "${HUD_BIN}" ]]; then
    install -m 0755 "${HUD_BIN}" "${AIROOTFS}/usr/bin/lirai-hud"
    echo "  staged: /usr/bin/lirai-hud"
else
    echo "  [WARN] lirai-hud binary not found at ${HUD_BIN} (skipped)"
fi

STUDIO_BIN="${REPO_ROOT}/lirai-studio-ui/src-tauri/target/release/lirai-studio-ui"
if [[ -f "${STUDIO_BIN}" ]]; then
    install -m 0755 "${STUDIO_BIN}" "${AIROOTFS}/usr/bin/lirai-studio-ui"
    echo "  staged: /usr/bin/lirai-studio-ui"
else
    echo "  [WARN] lirai-studio-ui binary not found at ${STUDIO_BIN} (skipped)"
fi

# 5. Prepare isolated mkarchiso profile staging dir & run mkarchiso
#    Stages airootfs/etc/calamares via a PostTransaction pacman hook so upstream
#    calamares packaging cannot trigger file-conflict errors during pacstrap,
#    while guaranteeing Lirai OS's exact 5-subvolume Calamares configs win 100%.
log "Step 5/6: Staging archiso profile and running mkarchiso..."
command -v mkarchiso >/dev/null 2>&1 || die "mkarchiso not found! Install 'archiso' on Arch Linux host."
if [[ "${EUID}" -ne 0 ]]; then
    die "mkarchiso requires root privileges. Re-run with: sudo ./iso-builder/build-iso.sh"
fi

if [[ "${CLEAN_WORK}" -eq 1 && -d "${WORK_DIR}" ]]; then
    rm -rf "${WORK_DIR}"
fi
mkdir -p "${WORK_DIR}" "${OUT_DIR}"

STAGED_PROFILE="${WORK_DIR}/profile"
rm -rf "${STAGED_PROFILE}"
mkdir -p "${STAGED_PROFILE}"
for item in profiledef.sh packages.x86_64 pacman.conf efiboot syslinux airootfs; do
    if [[ -e "${SCRIPT_DIR}/${item}" ]]; then
        cp -a "${SCRIPT_DIR}/${item}" "${STAGED_PROFILE}/${item}"
    fi
done

if [[ -d "${STAGED_PROFILE}/airootfs/etc/calamares" ]]; then
    install -d -m 0755 "${STAGED_PROFILE}/airootfs/usr/share/lirai" \
                       "${STAGED_PROFILE}/airootfs/etc/pacman.d/hooks"
    rm -rf "${STAGED_PROFILE}/airootfs/usr/share/lirai/calamares-config"
    mv "${STAGED_PROFILE}/airootfs/etc/calamares" \
       "${STAGED_PROFILE}/airootfs/usr/share/lirai/calamares-config"

    cat > "${STAGED_PROFILE}/airootfs/etc/pacman.d/hooks/90-lirai-post-pacstrap.hook" <<'EOF'
[Trigger]
Operation = Install
Operation = Upgrade
Type = Package
Target = base
Target = shadow
Target = systemd
Target = *calamares*
Target = plasma-workspace

[Action]
Description = Applying Lirai OS v2.1 Live user, timezone, Calamares config, permissions & zero plasmashell...
When = PostTransaction
Exec = /usr/bin/sh -c 'set -e; if [ -d /usr/share/lirai/calamares-config ]; then rm -rf /etc/calamares && cp -a /usr/share/lirai/calamares-config /etc/calamares; fi; rm -f /usr/bin/plasmashell /usr/bin/startplasma-wayland /usr/bin/startplasma-x11 /usr/share/wayland-sessions/plasma.desktop /usr/lib/systemd/user/plasma-plasmashell.service; getent group lirai >/dev/null || groupadd -g 1000 lirai; for g in wheel video audio network storage optical power; do getent group "$g" >/dev/null || groupadd -r "$g"; done; if ! id -u lirai >/dev/null 2>&1; then useradd -m -u 1000 -g 1000 -G wheel,video,audio,network,storage,optical,power -s /bin/bash -c "Lirai Live User" lirai; fi; echo "lirai:lirai" | chpasswd; chown -R 1000:1000 /home/lirai; ln -sf /usr/share/zoneinfo/Asia/Jakarta /etc/localtime; mkdir -p /etc/systemd/system; ln -sf /dev/null /etc/systemd/system/systemd-firstboot.service; if [ -f /etc/locale.gen ]; then sed -i "s/^#en_US.UTF-8 UTF-8/en_US.UTF-8 UTF-8/;s/^#id_ID.UTF-8 UTF-8/id_ID.UTF-8 UTF-8/" /etc/locale.gen; locale-gen >/dev/null 2>&1 || true; fi; chmod 0440 /etc/sudoers.d/10-lirai-live 2>/dev/null || true; chmod 0755 /usr/bin/lirai-privileged /usr/bin/lirai-core /usr/bin/lirai-voice /usr/bin/lirai-brain /usr/bin/lirai-lan-worker /usr/bin/lirai-hud /usr/bin/lirai-studio-ui /usr/bin/lirai-session-start /usr/local/bin/lirai-sbctl-setup 2>/dev/null || true; chmod 0444 /etc/lirai/AGENT_SYSTEM.md 2>/dev/null || true; chown root:root /etc/lirai/AGENT_SYSTEM.md /.lirai_snapshots 2>/dev/null || true; chmod 0700 /.lirai_snapshots 2>/dev/null || true; chown root:lirai /var/lib/lirai-state /var/lib/lirai-seclab 2>/dev/null || true; chmod 1770 /var/lib/lirai-state 2>/dev/null || true; chmod 0750 /var/lib/lirai-seclab 2>/dev/null || true'
EOF
fi

mkarchiso -v -w "${WORK_DIR}/archiso" -o "${OUT_DIR}" "${STAGED_PROFILE}"

# 6. Verify ISO artifact and generate SHA-256 checksum
log "Step 6/6: Computing SHA-256 checksum and verifying artifact..."
ISO_FILE="${OUT_DIR}/LiraiOS-v2.1-x86_64.iso"
if [[ ! -f "${ISO_FILE}" ]]; then
    # Fallback lookup if archiso appended date or alternate suffix
    ISO_FILE="$(find "${OUT_DIR}" -maxdepth 1 -type f -name 'LiraiOS-*.iso' | head -n 1 || true)"
fi
[[ -n "${ISO_FILE}" && -f "${ISO_FILE}" ]] || die "Expected ISO not found in ${OUT_DIR}"

(
    cd "${OUT_DIR}"
    sha256sum "$(basename "${ISO_FILE}")" > "$(basename "${ISO_FILE}").sha256"
)

ISO_SIZE="$(du -h "${ISO_FILE}" | cut -f1)"
log "Build complete!"
echo "  ISO:      ${ISO_FILE} (${ISO_SIZE})"
echo "  Checksum: ${ISO_FILE}.sha256"
cat "${ISO_FILE}.sha256"
