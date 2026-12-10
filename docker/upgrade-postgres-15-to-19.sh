#!/usr/bin/env bash
set -Eeuo pipefail

PGDATA="${1:?usage: upgrade-postgres-15-to-19.sh PGDATA DATA_DIR}"
DATA_DIR="${2:?usage: upgrade-postgres-15-to-19.sh PGDATA DATA_DIR}"
OLD_BIN="/usr/lib/postgresql/15/bin"
NEW_BIN="/usr/lib/postgresql/19/bin"
NEW_DATA="${PGDATA}.pg19-upgrade"
BACKUP_DATA="${PGDATA}.pg15-backup"
SOCKET_DIR="$DATA_DIR/pg-upgrade-sockets"

run_pg() {
  if [[ "$(id -u)" -eq 0 ]]; then
    gosu postgres "$@"
  else
    "$@"
  fi
}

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
for binary in "$OLD_BIN/pg_ctl" "$OLD_BIN/pg_upgrade" "$NEW_BIN/initdb" "$NEW_BIN/pg_upgrade"; do
  if [[ ! -x "$binary" ]]; then
    echo "[VoxyTok] Required PostgreSQL upgrade binary is missing: $binary" >&2
    exit 1
  fi
done
if [[ -e "$NEW_DATA" || -e "$BACKUP_DATA" ]]; then
  echo "[VoxyTok] Upgrade target or backup already exists. Inspect it manually; refusing to overwrite data." >&2
  exit 1
fi

WORK_DIR="$DATA_DIR/pg-upgrade-work"
mkdir -p "$NEW_DATA" "$SOCKET_DIR" "$WORK_DIR"
chmod 0700 "$NEW_DATA" "$SOCKET_DIR" "$WORK_DIR"
if [[ "$(id -u)" -eq 0 ]]; then
  chown -R postgres:postgres "$PGDATA" "$NEW_DATA" "$SOCKET_DIR" "$WORK_DIR"
elif [[ ! -w "$PGDATA" || ! -w "$NEW_DATA" ]]; then
  echo "[VoxyTok] Container UID $(id -u) cannot write the PostgreSQL data directories." >&2
  exit 1
fi

OLD_CONTROL="$(run_pg "$OLD_BIN/pg_controldata" "$PGDATA")"
CHECKSUM_VERSION="$(printf '%s\n' "$OLD_CONTROL" | awk -F': *' '/^Data page checksum version:/ {print $2}')"
LC_COLLATE="$(printf '%s\n' "$OLD_CONTROL" | awk -F': *' '/^LC_COLLATE:/ {print $2}')"
LC_CTYPE="$(printf '%s\n' "$OLD_CONTROL" | awk -F': *' '/^LC_CTYPE:/ {print $2}')"
if [[ ! "$CHECKSUM_VERSION" =~ ^[0-9]+$ || -z "$LC_COLLATE" || -z "$LC_CTYPE" ]]; then
  echo "[VoxyTok] Could not determine the old cluster's data-checksum setting; refusing to guess." >&2
  exit 1
fi
if [[ "$CHECKSUM_VERSION" == "0" ]]; then
  CHECKSUM_ARGS=(--no-data-checksums)
else
  CHECKSUM_ARGS=(--data-checksums)
fi

echo "[VoxyTok] Preparing PostgreSQL 19 cluster (preserving data checksum setting: $CHECKSUM_VERSION)..."
run_pg "$NEW_BIN/initdb" -D "$NEW_DATA" --username=postgres --encoding=UTF8 --lc-collate="$LC_COLLATE" --lc-ctype="$LC_CTYPE" --auth-local=trust --auth-host=trust "${CHECKSUM_ARGS[@]}"

UPGRADE_ARGS=(
  --old-bindir="$OLD_BIN"
  --new-bindir="$NEW_BIN"
  --old-datadir="$PGDATA"
  --new-datadir="$NEW_DATA"
  --username=postgres
  --old-port=50432
  --new-port=50433
  --socketdir="$SOCKET_DIR"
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

echo "[VoxyTok] PostgreSQL 19 upgrade completed. Original PostgreSQL 15 cluster retained at: $BACKUP_DATA"
echo "[VoxyTok] Keep the backup until application readiness and webhook delivery have been verified."
