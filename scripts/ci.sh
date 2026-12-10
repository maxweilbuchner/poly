#!/usr/bin/env bash
# The project's CI, run on this machine: formatting, lints, the supply-chain
# audit and every test. The pre-push hook (.githooks/pre-push) runs it before
# commits leave; run it by hand any time.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"

step() { printf '\n── %s\n' "$1"; }

step "fmt"
cargo fmt -- --check

step "clippy"
cargo clippy --all-targets -- -D warnings -A clippy::uninlined_format_args

step "audit"
if command -v cargo-audit >/dev/null; then
  # The ignore list lives in .cargo/audit.toml, which cargo-audit reads
  # from CARGO_HOME: point it there without moving the real one.
  audit_home=$(mktemp -d)
  trap 'rm -rf "$audit_home"' EXIT
  cp .cargo/audit.toml "$audit_home/"
  ln -s "${CARGO_HOME:-$HOME/.cargo}/registry" "$audit_home/registry" 2>/dev/null || true
  ln -s "${CARGO_HOME:-$HOME/.cargo}/advisory-db" "$audit_home/advisory-db" 2>/dev/null || true
  CARGO_HOME="$audit_home" cargo audit -q
else
  echo "cargo-audit is not installed (cargo install cargo-audit --locked): skipped"
fi

step "test"
cargo test --all-targets

printf '\nCI passed.\n'
