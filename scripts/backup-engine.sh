#!/usr/bin/env bash
# Keeps a daily copy of what only the engine server holds: the ledger, the
# strategies' modes and strategies.toml (not the keys). One archive a day in
# the data folder, the latest 30. Run it hourly from launchd: once the day's
# copy is there it does nothing, so a laptop that was asleep or offline
# catches up. Usage: scripts/backup-engine.sh [ssh-host] (default: poly, an
# alias in ~/.ssh/config).
set -euo pipefail
host=${1:-poly}
dir="${XDG_DATA_HOME:-$HOME/.local/share}/poly/server-backups"
copy="$dir/engine-$(date +%F).tar.gz"
if [ -e "$copy" ]; then exit 0; fi

mkdir -p "$dir"
# A damaged ledger ends it here, before it can push the good copies out.
ssh -o BatchMode=yes -o ConnectTimeout=15 "$host" bash -s >"$copy.part" <<'EOS'
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp ~/.config/poly/strategies.toml ~/.local/share/poly/strategies_state.json "$tmp"
sqlite3 ~/.local/share/poly/engine.db ".backup $tmp/engine.db"
[ "$(sqlite3 "$tmp/engine.db" 'PRAGMA integrity_check')" = ok ]
tar -cz -C "$tmp" .
EOS
mv "$copy.part" "$copy"
ls -r "$dir"/engine-*.tar.gz | tail -n +31 | while read -r old; do rm "$old"; done
echo "saved $copy"
