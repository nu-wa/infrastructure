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

if [[ $# -ne 1 || ! -s $1 ]]; then
  echo "Usage: $0 <rendered-admin-authorized-keys-file>" >&2
  exit 2
fi

keys_file=$1
authorized_keys=/etc/pve/priv/authorized_keys

if [[ ! -d /etc/pve/priv || ! -w /etc/pve/priv ]]; then
  echo "Proxmox cluster filesystem is not writable at /etc/pve/priv." >&2
  exit 1
fi

ssh-keygen -lf "$keys_file" >/dev/null
touch "$authorized_keys"

while IFS= read -r key || [[ -n $key ]]; do
  [[ -z $key ]] && continue
  ssh-keygen -lf <(printf '%s\n' "$key") >/dev/null
  if ! grep -qxF -- "$key" "$authorized_keys"; then
    printf '%s\n' "$key" >> "$authorized_keys"
  fi
done < "$keys_file"

echo "Installed rendered administrator keys in $authorized_keys."
echo "Verify root's authorized_keys resolves there with: readlink -f /root/.ssh/authorized_keys"
