#!/bin/bash
# Lab only: start the Forgejo, Garage and Harbor applications on their VMs. Safe to rerun.
# Run from the repository root. Each guest's application is created once, then kept.
set -euo pipefail
dir="$(cd "$(dirname "$0")" && pwd)"
run="$dir/run-as-root.sh"
for pair in forgejo:forgejo garage:garage harbor:harbor; do
  guest="${pair%%:*}"; app="${pair##*:}"
  echo "== $app on lab-$guest"
  "$run" "lab-$guest" "$dir/$app.sh"
done
echo "app services started"
