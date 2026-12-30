#!/usr/bin/env bash
# Builds the pushed HEAD for Linux on this machine (in Docker, which must be
# running), sends it to the engine server and restarts the engine if its
# service is enabled. The server compiles nothing, so 1 GB of memory is enough
# there. Only pushed commits deploy: those passed CI in the pre-push hook.
# Usage: scripts/deploy.sh [ssh-host] (default: poly, an alias in ~/.ssh/config).
set -euo pipefail
host=${1:-poly}
cd "$(dirname "$0")/.."

if ! git merge-base --is-ancestor HEAD origin/main; then
  echo "HEAD is not on origin/main: push it first (the pre-push hook runs CI)" >&2
  exit 1
fi
sha=$(git rev-parse --short HEAD)

step() { printf '\n── %s\n' "$1"; }

step "build $sha"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/src"
git archive HEAD | tar -x -C "$tmp/src"
scripts/build-linux.sh "$tmp/src" "$tmp/poly" "$sha"

step "install on $host"
scp -Cq "$tmp/poly" "$host:.local/bin/poly.new"
ssh "$host" bash -s <<'EOS'
set -euo pipefail
cd ~/.local/bin
./poly.new --version # one that can't run here never replaces the old one
mv poly.new poly
systemctl --user daemon-reload
if ! systemctl --user is-enabled --quiet poly-engine; then
  echo "installed; the engine service is not enabled"
  exit
fi
systemctl --user restart poly-engine
sleep 5
if ! systemctl --user is-active --quiet poly-engine; then
  echo "the engine did not stay up: see ~/poly-engine.log there" >&2
  exit 1
fi
echo "engine restarted"
EOS
echo "DEPLOYED $sha"
