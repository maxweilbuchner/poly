#!/usr/bin/env bash
# Builds a pushed release tag's binaries on this machine and publishes them
# as its GitLab release: macOS on Apple silicon natively, Linux x86_64 in
# Docker (emulated on Apple silicon — expect a long first build; the Cargo
# registry and target dir are kept for the next one). Notes come from the
# tag's CHANGELOG section. Usage: scripts/release.sh vX.Y.Z
set -euo pipefail
tag=${1:?usage: scripts/release.sh vX.Y.Z}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "not a release tag: $tag" >&2; exit 1; }
repo=$(cd "$(dirname "$0")/.." && pwd)
cd "$repo"
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:/opt/homebrew/bin:$PATH"

git rev-parse -q --verify "refs/tags/$tag" >/dev/null || { echo "no tag $tag" >&2; exit 1; }
git ls-remote --exit-code --tags origin "$tag" >/dev/null || { echo "push $tag first" >&2; exit 1; }

out="$repo/target/dist/$tag"
mkdir -p "$out"
tree=$(mktemp -d)
git worktree add -q --detach "$tree" "$tag"
trap 'git -C "$repo" worktree remove --force "$tree"' EXIT

echo "── macOS aarch64"
CARGO_TARGET_DIR="$repo/target/dist-macos" cargo build --release --locked --manifest-path "$tree/Cargo.toml"
cp "$repo/target/dist-macos/release/poly" "$out/poly-macos-aarch64"
strip "$out/poly-macos-aarch64"
"$out/poly-macos-aarch64" --version

echo "── Linux x86_64 (Docker)"
mkdir -p "$repo/target/dist-linux"
docker run --rm --platform linux/amd64 \
  -v "$tree:/src:ro" -v "$repo/target/dist-linux:/target" \
  -v poly-cargo-registry:/usr/local/cargo/registry \
  -e CARGO_TARGET_DIR=/target -w /src rust:1.91 \
  sh -c 'cargo build --release --locked && strip /target/release/poly && /target/release/poly --version'
cp "$repo/target/dist-linux/release/poly" "$out/poly-linux-x86_64"

version=${tag#v}
notes=$(awk -v v="$version" '
  index($0, "## [" v "]") == 1 { on = 1; next }
  on && /^## \[/ { exit }
  on { print }' "$tree/CHANGELOG.md")
[ -n "$notes" ] || notes="Release $tag"

echo "── GitLab release $tag"
if glab release view "$tag" >/dev/null 2>&1; then
  glab release upload "$tag" "$out/poly-macos-aarch64" "$out/poly-linux-x86_64"
else
  glab release create "$tag" --name "poly $tag" --notes "$notes" \
    "$out/poly-macos-aarch64" "$out/poly-linux-x86_64"
fi
echo "Released $tag."
