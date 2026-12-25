#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
# Export the evaluated configuration into an immutable Nix input snapshot. The
# export prints the snapshot path on stdout; warnings go to stderr.
snapshot=$(tools/infra/target/release/infra config-export \
  --tfvars "proxmox/${INFRA_TFVARS_FILE:-infrastructure.tfvars}")
target=${1:?Nix target required}
shift
nix_flags=(--extra-experimental-features 'nix-command flakes')
if [[ "$target" == *.assertions ]]; then
  # Evaluate only failing assertions. Rendering every message fails on nixpkgs'
  # fileSystems message even when that assertion passes.
  failed=$(nix "${nix_flags[@]}" eval --json --no-update-lock-file "path:$snapshot#$target" \
    --apply 'as: map (a: a.message) (builtins.filter (a: !a.assertion) as)' "$@")
  if [[ "$failed" != "[]" ]]; then
    echo "$failed" >&2
    exit 1
  fi
  echo "$failed"
  exit 0
fi
exec nix "${nix_flags[@]}" build --print-build-logs --no-update-lock-file "path:$snapshot#$target" "$@"
