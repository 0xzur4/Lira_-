#!/usr/bin/env bash
# Lirai OS v2.1 — QEMU/KVM Full Installation & Runtime Test Harness (Section 7 Step 11)
# Supports:
#   --mode lite      8 GB RAM (8192 MiB, 4 vCPUs)  -> Tests Mode Lite (Qwen3-4B), Pure OS <= 450 MB, WinBoat 8 GB rejection
#   --mode standard 16 GB RAM (16384 MiB, 8 vCPUs) -> Tests Mode Standard (Qwen3-30B-A3B 1.58-bit --mmap) & WinBoat

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MODE="lite"
ISO_PATH="${SCRIPT_DIR}/out/LiraiOS-v2.1-x86_64.iso"
DISK_PATH=""
DISK_SIZE="60G"
RESET_DISK=0
USE_KVM=1
DRY_RUN=0

usage() {
    cat <<'EOF'
Usage: ./iso-builder/test-qemu.sh [OPTIONS]

Options:
  --mode <lite|standard>  Hardware profile to emulate:
                            lite     = 8 GB RAM (8192M), 4 vCPUs (default)
                            standard = 16 GB RAM (16384M), 8 vCPUs
  --iso <path>            Path to LiraiOS-v2.1-x86_64.iso
  --disk <path>           Path to qcow2 virtual disk (default: lirai-v21-<mode>.qcow2)
  --disk-size <size>      Virtual disk capacity when creating new disk (default: 60G)
  --reset-disk            Recreate qcow2 disk and UEFI NVRAM vars cleanly before boot
  --no-kvm                Disable KVM hardware acceleration (TCG software fallback)
  --dry-run               Print resolved QEMU command without launching VM
  -h, --help              Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --mode)
            MODE="$2"
            shift 2
            ;;
        --iso)
            ISO_PATH="$2"
            shift 2
            ;;
        --disk)
            DISK_PATH="$2"
            shift 2
            ;;
        --disk-size)
            DISK_SIZE="$2"
            shift 2
            ;;
        --reset-disk)
            RESET_DISK=1
            shift
            ;;
        --no-kvm)
            USE_KVM=0
            shift
            ;;
        --dry-run)
            DRY_RUN=1
            shift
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

case "${MODE}" in
    lite)
        MEM_MB="8192"
        SMP_CORES="4"
        PROFILE_NOTES="Mode Lite (8 GB): Verify Qwen3-4B < 350ms, Pure OS Mode <= 450 MB RAM, and WinBoat 8 GB rejection."
        ;;
    standard)
        MEM_MB="16384"
        SMP_CORES="8"
        PROFILE_NOTES="Mode Standard (16 GB): Verify Qwen3-30B-A3B Dynamic 1.58-bit (--mmap) + Draft 0.6B and WinBoat 16 GB gate."
        ;;
    *)
        echo "[ERROR] Invalid --mode '${MODE}'. Expected 'lite' or 'standard'." >&2
        exit 1
        ;;
esac

if [[ -z "${DISK_PATH}" ]]; then
    DISK_PATH="${SCRIPT_DIR}/out/lirai-v21-${MODE}.qcow2"
fi
OVMF_VARS_COPY="${DISK_PATH%.qcow2}-OVMF_VARS.fd"

# Locate UEFI OVMF firmware paths across Arch Linux standard locations
OVMF_CODE=""
for candidate in \
    /usr/share/edk2/x64/OVMF_CODE.4m.fd \
    /usr/share/edk2-ovmf/x64/OVMF_CODE.4m.fd \
    /usr/share/OVMF/OVMF_CODE_4M.fd; do
    if [[ -f "${candidate}" ]]; then
        OVMF_CODE="${candidate}"
        break
    fi
done
OVMF_CODE="${OVMF_CODE:-/usr/share/edk2/x64/OVMF_CODE.4m.fd}"

OVMF_VARS_TEMPLATE=""
for candidate in \
    /usr/share/edk2/x64/OVMF_VARS.4m.fd \
    /usr/share/edk2-ovmf/x64/OVMF_VARS.4m.fd \
    /usr/share/OVMF/OVMF_VARS_4M.fd; do
    if [[ -f "${candidate}" ]]; then
        OVMF_VARS_TEMPLATE="${candidate}"
        break
    fi
done

if [[ "${DRY_RUN}" -eq 0 ]]; then
    command -v qemu-system-x86_64 >/dev/null 2>&1 || { echo "[ERROR] qemu-system-x86_64 not found." >&2; exit 1; }
    command -v qemu-img >/dev/null 2>&1 || { echo "[ERROR] qemu-img not found." >&2; exit 1; }
    [[ -f "${ISO_PATH}" ]] || { echo "[ERROR] ISO not found at ${ISO_PATH}. Run ./iso-builder/build-iso.sh first." >&2; exit 1; }
    [[ -f "${OVMF_CODE}" ]] || { echo "[ERROR] UEFI firmware not found at ${OVMF_CODE}. Install edk2-ovmf." >&2; exit 1; }

    mkdir -p "$(dirname "${DISK_PATH}")"
    if [[ "${RESET_DISK}" -eq 1 ]]; then
        rm -f "${DISK_PATH}" "${OVMF_VARS_COPY}"
    fi
    if [[ ! -f "${DISK_PATH}" ]]; then
        echo "[LiraiOS QEMU] Creating ${DISK_SIZE} qcow2 disk at ${DISK_PATH}..."
        qemu-img create -f qcow2 "${DISK_PATH}" "${DISK_SIZE}"
    fi
    if [[ -n "${OVMF_VARS_TEMPLATE}" && ! -f "${OVMF_VARS_COPY}" ]]; then
        cp "${OVMF_VARS_TEMPLATE}" "${OVMF_VARS_COPY}"
    fi
fi

QEMU_CMD=(
    qemu-system-x86_64
    -name "LiraiOS-v2.1-${MODE}"
    -machine q35
    -m "${MEM_MB}"
    -smp "${SMP_CORES}"
)

if [[ "${USE_KVM}" -eq 1 && ( -e /dev/kvm || "${DRY_RUN}" -eq 1 ) ]]; then
    QEMU_CMD+=(-enable-kvm -cpu host)
else
    QEMU_CMD+=(-cpu max)
fi

QEMU_CMD+=(
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}"
)
if [[ -n "${OVMF_VARS_TEMPLATE}" || -f "${OVMF_VARS_COPY}" ]]; then
    QEMU_CMD+=(-drive "if=pflash,format=raw,file=${OVMF_VARS_COPY}")
fi

QEMU_CMD+=(
    -drive "file=${DISK_PATH},format=qcow2,if=virtio"
    -cdrom "${ISO_PATH}"
    -boot menu=on
    -audiodev pipewire,id=snd0
    -device ich9-intel-hda
    -device hda-duplex,audiodev=snd0
    -vga virtio
    -display gtk,gl=on
    -nic user,model=virtio-net-pci
)

echo "[LiraiOS QEMU] Profile: ${MODE} (${MEM_MB} MiB RAM, ${SMP_CORES} vCPUs)"
echo "[LiraiOS QEMU] Checklist: ${PROFILE_NOTES}"
echo "[LiraiOS QEMU] Command: ${QEMU_CMD[*]}"

if [[ "${DRY_RUN}" -eq 1 ]]; then
    exit 0
fi

exec "${QEMU_CMD[@]}"
