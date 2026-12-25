#!/bin/bash
# Lab only. Usage: run-as-root.sh <ssh-host> <script>
# Runs the script as root on a guest. The script travels base64-encoded in the command line,
# so stdin carries only the sudo password (from the lab's recovery-password file).
set -euo pipefail
host="$1"; script="$2"
config="$(dirname "$0")/../../../.cache/lab/ssh_config"
b64=$(base64 -w0 "$script")
timeout 900 ssh -F "$config" -o ConnectTimeout=15 -o BatchMode=yes "$host" \
  "echo $b64 | base64 -d > /tmp/lab-root.sh && sudo -S -p '' bash /tmp/lab-root.sh; rc=\$?; rm -f /tmp/lab-root.sh; exit \$rc" \
  < ~/.config/proxmox-lab/recovery-password
