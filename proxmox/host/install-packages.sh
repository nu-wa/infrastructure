#!/usr/bin/env bash
set -euo pipefail

if [[ $EUID -ne 0 ]]; then
  echo "Run this script as root." >&2
  exit 1
fi

if ! command -v pveversion >/dev/null 2>&1; then
  echo "This script is for a Proxmox VE host." >&2
  exit 1
fi

apt-get update
apt-get install -y \
  curl \
  git \
  ifupdown2 \
  jq \
  neovim \
  nftables \
  nvme-cli \
  prometheus-node-exporter \
  prometheus-node-exporter-collectors \
  python3 \
  smartmontools \
  sudo \
  systemd-journal-remote \
  wireguard-tools \
  zsh
