#!/usr/bin/env bash
# Restore every old database into ONE throwaway Postgres server, to check they can share it.
#   db-restore-test.sh DUMP_DIR     (expects <name>.dump files made with pg_dump -Fc)
# Needs Docker. The server has no network and is removed at the end. PG_IMAGE overrides the version.
set -euo pipefail
dir=$(cd "${1:?usage: db-restore-test.sh DUMP_DIR}" && pwd)
image=${PG_IMAGE:-postgres:18-alpine}
shopt -s nullglob
dumps=("$dir"/*.dump)
[ ${#dumps[@]} -gt 0 ] || { echo "no *.dump files in $dir" >&2; exit 1; }

id=$(docker run -d --rm --network none -e POSTGRES_HOST_AUTH_METHOD=trust -v "$dir:/dumps:ro" "$image")
trap 'docker rm -f "$id" >/dev/null' EXIT
sql() { docker exec "$id" psql -h 127.0.0.1 -U postgres -v ON_ERROR_STOP=1 -At "$@"; }
for _ in $(seq 60); do sql -c 'select 1' >/dev/null 2>&1 && break; sleep 1; done
sql -c 'select version()'

failed=0
for f in "${dumps[@]}"; do
  db=$(basename "$f" .dump)
  case $db in roundcube) owner=mailu ;; harbor) owner=harbor; db=registry ;; *) owner=$db ;; esac
  sql -c "select 1 from pg_roles where rolname='$owner'" | grep -q 1 || sql -c "create role \"$owner\" login" >/dev/null
  sql -c "create database \"$db\" owner \"$owner\"" >/dev/null
  if docker exec "$id" pg_restore -h 127.0.0.1 -U postgres --no-owner --no-privileges --role="$owner" \
       --exit-on-error -d "$db" "/dumps/$(basename "$f")"; then
    rows=$(sql -d "$db" -c "select coalesce(sum((xpath('/row/c/text()', query_to_xml(format('select count(*) as c from %I.%I', schemaname, tablename), false, true, '')))[1]::text::bigint), 0) from pg_tables where schemaname not in ('pg_catalog','information_schema')")
    echo "OK   $db: $rows rows, $(sql -d "$db" -c "select count(*) from information_schema.tables where table_schema not in ('pg_catalog','information_schema')") tables, $(sql -c "select pg_size_pretty(pg_database_size('$db'))")"
  else
    echo "FAIL $db"; failed=1
  fi
done
exit $failed
