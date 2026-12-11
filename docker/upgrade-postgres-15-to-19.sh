#!/usr/bin/env bash
set -Eeuo pipefail

PGDATA="${1:?usage: upgrade-postgres-15-to-19.sh PGDATA DATA_DIR}"
DATA_DIR="${2:?usage: upgrade-postgres-15-to-19.sh PGDATA DATA_DIR}"
OLD_BIN="/usr/lib/postgresql/15/bin"
NEW_BIN="/usr/lib/postgresql/19/bin"
NEW_DATA="${PGDATA}.pg19-upgrade"
BACKUP_DATA="${PGDATA}.pg15-backup"
SOCKET_DIR="$DATA_DIR/pg-upgrade-sockets"
WORK_DIR="$DATA_DIR/pg-upgrade-work"

run_pg() {
  if [[ "$(id -u)" -eq 0 ]]; then
    gosu postgres "$@"
  else
    "$@"
  fi
}

OLD_SERVER_RUNNING=0
STAGING_CREATED=0
stop_old_server() {
  if [[ "$OLD_SERVER_RUNNING" == "1" ]]; then
    run_pg "$OLD_BIN/pg_ctl" -D "$PGDATA" -m fast -w stop || true
    OLD_SERVER_RUNNING=0
  fi
}
cleanup_upgrade() {
  local status=$?
  trap - EXIT
  stop_old_server
  # A failed pre-activation attempt must not poison the next container start.
  # Never remove the active cluster or a retained rollback copy.
  if [[ "$status" -ne 0 && -s "$PGDATA/PG_VERSION" && "$(cat "$PGDATA/PG_VERSION")" == "15" \
      && ! -e "$BACKUP_DATA" && "$STAGING_CREATED" == "1" && -d "$NEW_DATA" ]]; then
    rm -rf "$NEW_DATA"
    echo "[VoxyTok] Removed the incomplete PostgreSQL 19 staging directory; PostgreSQL 15 remains untouched." >&2
  fi
  exit "$status"
}
trap cleanup_upgrade EXIT

if [[ ! -s "$PGDATA/PG_VERSION" ]]; then
  echo "[VoxyTok] No existing PostgreSQL cluster found; the entrypoint will initialize PostgreSQL 19."
  exit 0
fi
OLD_MAJOR="$(cat "$PGDATA/PG_VERSION")"
if [[ "$OLD_MAJOR" == "19" ]]; then
  echo "[VoxyTok] PostgreSQL 19 is already active; skipping major upgrade."
  exit 0
fi
if [[ "$OLD_MAJOR" != "15" ]]; then
  echo "[VoxyTok] Automatic upgrade supports PostgreSQL 15 -> 19 only; found PostgreSQL $OLD_MAJOR." >&2
  exit 1
fi
for binary in "$OLD_BIN/pg_ctl" "$OLD_BIN/pg_upgrade" "$OLD_BIN/pg_controldata" "$OLD_BIN/psql" "$NEW_BIN/initdb" "$NEW_BIN/pg_upgrade" "$NEW_BIN/pg_ctl" "$NEW_BIN/vacuumdb"; do
  if [[ ! -x "$binary" ]]; then
    echo "[VoxyTok] Required PostgreSQL upgrade binary is missing: $binary" >&2
    exit 1
  fi
done
if [[ -e "$NEW_DATA" || -e "$BACKUP_DATA" ]]; then
  echo "[VoxyTok] Upgrade target or backup already exists. Inspect it manually; refusing to overwrite data." >&2
  exit 1
fi

mkdir -p "$NEW_DATA" "$SOCKET_DIR" "$WORK_DIR"
STAGING_CREATED=1
chmod 0700 "$NEW_DATA" "$SOCKET_DIR" "$WORK_DIR"
if [[ "$(id -u)" -eq 0 ]]; then
  chown -R postgres:postgres "$PGDATA" "$NEW_DATA" "$SOCKET_DIR" "$WORK_DIR"
elif [[ ! -w "$PGDATA" || ! -w "$NEW_DATA" ]]; then
  echo "[VoxyTok] Container UID $(id -u) cannot write the PostgreSQL data directories." >&2
  exit 1
fi

OLD_CONTROL="$(run_pg "$OLD_BIN/pg_controldata" "$PGDATA")"
CHECKSUM_VERSION="$(printf '%s' "$OLD_CONTROL" | awk -F': *' '/^Data page checksum version:/ {print $2}')"
if [[ ! "$CHECKSUM_VERSION" =~ ^[0-9]+$ ]]; then
  echo "[VoxyTok] Could not determine the old cluster's data-checksum setting; refusing to guess." >&2
  exit 1
fi
if [[ "$CHECKSUM_VERSION" == "0" ]]; then
  CHECKSUM_ARGS=(--no-data-checksums)
else
  CHECKSUM_ARGS=(--data-checksums)
fi

# Locale and encoding are stored in the database catalogs, not pg_control.
# Start the old cluster locally to read template1, then stop it before pg_upgrade.
run_pg "$OLD_BIN/pg_ctl" -D "$PGDATA" -o "-c listen_addresses=127.0.0.1 -c unix_socket_directories=$SOCKET_DIR -c port=50432" -w start
OLD_SERVER_RUNNING=1
OLD_LOCALE_SETTINGS="$(run_pg "$OLD_BIN/psql" -XAt -F '|' -h "$SOCKET_DIR" -p 50432 -U postgres -d template1 -c "SELECT datcollate, datctype, pg_encoding_to_char(encoding) FROM pg_database WHERE datname='template1'")"
IFS='|' read -r LC_COLLATE LC_CTYPE DB_ENCODING <<< "$OLD_LOCALE_SETTINGS"
if [[ -z "$LC_COLLATE" || -z "$LC_CTYPE" || -z "$DB_ENCODING" ]]; then
  echo "[VoxyTok] Could not determine the old cluster's locale/encoding; refusing to guess." >&2
  exit 1
fi
stop_old_server

echo "[VoxyTok] Preparing PostgreSQL 19 cluster (checksum version: $CHECKSUM_VERSION; locale: $LC_COLLATE/$LC_CTYPE; encoding: $DB_ENCODING)..."
run_pg "$NEW_BIN/initdb" -D "$NEW_DATA" --username=postgres --encoding="$DB_ENCODING" --locale-provider=libc --lc-collate="$LC_COLLATE" --lc-ctype="$LC_CTYPE" --auth-local=trust --auth-host=trust "${CHECKSUM_ARGS[@]}"

UPGRADE_ARGS=(
  --old-bindir="$OLD_BIN"
  --new-bindir="$NEW_BIN"
  --old-datadir="$PGDATA"
  --new-datadir="$NEW_DATA"
  --username=postgres
  --old-port=50432
  --new-port=50433
  --socketdir="$SOCKET_DIR"
  --copy
  --retain
)

cd "$WORK_DIR"
echo "[VoxyTok] Checking PostgreSQL 15 -> 19 compatibility (no data changes)..."
run_pg "$NEW_BIN/pg_upgrade" "${UPGRADE_ARGS[@]}" --check

echo "[VoxyTok] Upgrading PostgreSQL 15 -> 19 using copy mode..."
run_pg "$NEW_BIN/pg_upgrade" "${UPGRADE_ARGS[@]}"

# Keep the original cluster intact for rollback; never use --link.
mv "$PGDATA" "$BACKUP_DATA"
if ! mv "$NEW_DATA" "$PGDATA"; then
  mv "$BACKUP_DATA" "$PGDATA"
  echo "[VoxyTok] Could not activate the upgraded cluster; the original cluster was restored." >&2
  exit 1
fi
if [[ "$(id -u)" -eq 0 ]]; then
  chown -R postgres:postgres "$PGDATA" "$BACKUP_DATA"
fi

# pg_upgrade's generated scripts still reference the pre-swap paths. In
# particular, delete_old_cluster.sh would target the new PGDATA after the swap.
rm -f "$WORK_DIR/analyze_new_cluster.sh" "$WORK_DIR/delete_old_cluster.sh"

echo "[VoxyTok] Refreshing PostgreSQL 19 planner statistics..."
run_pg "$NEW_BIN/pg_ctl" -D "$PGDATA" -o "-c listen_addresses=127.0.0.1 -c unix_socket_directories=$SOCKET_DIR -c port=50433" -w start
if ! run_pg "$NEW_BIN/vacuumdb" --all --analyze-in-stages --missing-stats-only -h "$SOCKET_DIR" -p 50433 -U postgres; then
  echo "[VoxyTok] Warning: staged statistics refresh failed; the database is still upgraded and can be analyzed later." >&2
fi
if ! run_pg "$NEW_BIN/vacuumdb" --all --analyze-only -h "$SOCKET_DIR" -p 50433 -U postgres; then
  echo "[VoxyTok] Warning: full statistics refresh failed; the database is still upgraded and can be analyzed later." >&2
fi
run_pg "$NEW_BIN/pg_ctl" -D "$PGDATA" -m fast -w stop

echo "[VoxyTok] PostgreSQL 19 upgrade completed. Original PostgreSQL 15 cluster retained at: $BACKUP_DATA"
echo "[VoxyTok] Keep the backup until application readiness and webhook delivery have been verified."
