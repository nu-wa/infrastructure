#!/usr/bin/env bash
set -euo pipefail
case "${SSH_ORIGINAL_COMMAND:-}" in
  'infra broker info'|\
  'infra broker grant'|\
  'infra broker revoke'|\
  'infra broker expire'|\
  'infra broker delete-legacy')
    action=${SSH_ORIGINAL_COMMAND##* }
    ;;
  *) echo 'Only infrastructure access-broker operations are permitted.' >&2; exit 64 ;;
esac
exec /usr/bin/sudo -n /usr/local/libexec/infrastructure/infra broker "$action"
