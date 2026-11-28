#!/usr/bin/env bash
# shellcheck disable=SC2034
# Lirai OS v2.1 Archiso Profile Definition
# Output artifact: LiraiOS-v2.1-x86_64.iso (zstd SquashFS, ~2.2-2.8 GB)

iso_name="LiraiOS"
iso_label="LIRAIOS_V21"
iso_publisher="Lirai OS Project <https://liraios.org>"
iso_application="Lirai OS v2.1 Live/Install Media (linux-zen + KWin Minimal)"
iso_version="v2.1"
install_dir="lirai"
buildmodes=('iso')
bootmodes=(
    'bios.syslinux'
    'uefi.systemd-boot'
)
arch="x86_64"
pacman_conf="pacman.conf"
airootfs_image_type="squashfs"
airootfs_image_tool_options=('-comp' 'zstd' '-Xcompression-level' '15' '-b' '1M' '-processors' '8')
bootstrap_tarball_compression=('zstd' '-c' '-T0' '--auto-threads=logical' '--long' '-19')

file_permissions=(
    ["/etc/shadow"]="0:0:400"
    ["/etc/gshadow"]="0:0:400"
    ["/etc/sudoers.d/10-lirai-live"]="0:0:0440"
    ["/etc/lirai/AGENT_SYSTEM.md"]="0:0:0444"
    ["/etc/lirai/seclab_scope.json"]="0:0:0644"
    ["/etc/nftables/daily-shield.nft"]="0:0:0640"
    ["/etc/nftables/seclab-scope.nft"]="0:0:0640"
    ["/.lirai_snapshots"]="0:0:0700"
    ["/var/lib/lirai-state"]="0:0:1770"
    ["/var/lib/lirai-seclab"]="0:0:0750"
    ["/usr/bin/lirai-session-start"]="0:0:0755"
    ["/usr/bin/lirai-privileged"]="0:0:0755"
    ["/usr/bin/lirai-core"]="0:0:0755"
    ["/usr/bin/lirai-voice"]="0:0:0755"
    ["/usr/bin/lirai-brain"]="0:0:0755"
    ["/usr/bin/lirai-lan-worker"]="0:0:0755"
    ["/usr/bin/lirai-hud"]="0:0:0755"
    ["/usr/bin/lirai-studio-ui"]="0:0:0755"
    ["/usr/local/bin/lirai-sbctl-setup"]="0:0:0755"
)
