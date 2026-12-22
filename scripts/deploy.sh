#!/usr/bin/env bash
# Ships the pushed HEAD to the engine server, builds it there and restarts
# the engine if its service is enabled. Only pushed commits deploy: those
# passed CI in the pre-push hook. Usage: scripts/deploy.sh [ssh-host]
# (default: poly, an alias in ~/.ssh/config).
set -euo pipefail
host=${1:-poly}
cd "$(dirname "$0")/.."

if ! git merge-base --is-ancestor HEAD origin/main; then
  echo "HEAD is not on origin/main: push it first (the pre-push hook runs CI)" >&2
  exit 1
fi
sha=$(git rev-parse --short HEAD)

step() { printf '\n── %s\n' "$1"; }

step "copy $sha to $host"
git archive --format=tar HEAD |
  ssh "$host" 'rm -rf ~/src/poly-v2 && mkdir -p ~/src/poly-v2 && tar -x -C ~/src/poly-v2'

step "build on $host"
ssh "$host" 'cd ~/src/poly-v2 && ~/.cargo/bin/cargo install --path . --locked --force --target-dir ~/target'

step "engine"
ssh "$host" 'systemctl --user daemon-reload'
if ssh "$host" 'systemctl --user is-enabled --quiet poly-engine'; then
  if ! ssh "$host" 'systemctl --user restart poly-engine && sleep 5 && systemctl --user is-active --quiet poly-engine'; then
    echo "the engine did not stay up: see ~/poly-engine.log on $host" >&2
    exit 1
  fi
  echo "restarted"
else
  echo "installed; the engine service is not enabled"
fi
echo "DEPLOYED $sha $(ssh "$host" '~/.cargo/bin/poly --version')"
