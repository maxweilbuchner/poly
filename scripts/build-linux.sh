#!/usr/bin/env bash
# Builds a source tree's Linux x86_64 binary in Docker, for deploy.sh and
# release.sh. Emulated on Apple silicon: expect a slow first build. The Cargo
# registry and the target dir are kept for the next one, in Docker volumes: a
# folder shared from macOS cuts file times to the second, which has Cargo
# rebuild most crates every time. The image is Debian 12's, so the binary runs
# on any Linux with glibc 2.36 or later (Ubuntu 24.04 has 2.39).
# Usage: scripts/build-linux.sh <source-dir> <output-file>
set -euo pipefail
usage='usage: scripts/build-linux.sh <source-dir> <output-file>'
src=${1:?$usage}
out=${2:?$usage}

docker run --rm --platform linux/amd64 \
  -v "$src:/src:ro" -v "$(dirname "$out"):/out" \
  -v poly-cargo-registry:/usr/local/cargo/registry -v poly-linux-target:/target \
  -e CARGO_TARGET_DIR=/target -w /src rust:1.91-bookworm \
  sh -c 'cargo build --release --locked && strip -o "/out/$1" /target/release/poly && "/out/$1" --version' \
  sh "$(basename "$out")"
