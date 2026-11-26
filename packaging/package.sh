#!/usr/bin/env bash
# Packages one built release binary into dist/ as an archive plus its SHA-256 checksum.
#
#   packaging/package.sh <target-triple> <tag>
#   packaging/package.sh aarch64-apple-darwin v0.1.0
#     -> dist/diskflow-v0.1.0-aarch64-apple-darwin.tar.gz (+ .sha256)
#
# Archives are flat (binary, README, LICENSE at the top level): Homebrew and winget both
# install the binary straight from the archive root. Windows gets a .zip, everything else
# a .tar.gz.
set -euo pipefail

target="${1:?usage: package.sh <target-triple> <tag>}"
tag="${2:?usage: package.sh <target-triple> <tag>}"
name="diskflow-${tag}-${target}"

case "$target" in
  *windows*) binary="diskflow.exe"; archive="${name}.zip" ;;
  *)         binary="diskflow";     archive="${name}.tar.gz" ;;
esac

built="target/${target}/release/${binary}"
[ -f "$built" ] || { echo "error: $built not found; run cargo build --release --target $target" >&2; exit 1; }

staging="$(mktemp -d)"
trap 'rm -rf "$staging"' EXIT
cp "$built" README.md LICENSE "$staging/"

mkdir -p dist
dist="$(cd dist && pwd)"
case "$archive" in
  *.zip)    (cd "$staging" && 7z a -tzip -bso0 "$dist/$archive" ./*) ;;
  *.tar.gz) tar -C "$staging" -czf "$dist/$archive" "$binary" README.md LICENSE ;;
esac

cd "$dist"
if command -v sha256sum >/dev/null; then
  sha256sum "$archive" > "$archive.sha256"
else
  shasum -a 256 "$archive" > "$archive.sha256"
fi
cat "$archive.sha256"
