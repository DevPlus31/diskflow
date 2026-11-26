#!/usr/bin/env bash
# Renders the Homebrew formula and winget manifests for one release.
#
#   packaging/render.sh <version> <SHA256SUMS> <out-dir>
#   packaging/render.sh 0.1.0 dist/SHA256SUMS dist/packaging
#     -> <out-dir>/homebrew/diskflow.rb
#     -> <out-dir>/winget/manifests/m/MustaphaBenchouk/DiskFlow/<version>/*.yaml
#
# The templates in packaging/homebrew and packaging/winget hold @VERSION@ and one
# @SHA256_<TARGET>@ placeholder per release archive. Fails if any archive's checksum is
# missing, so a half-built release never produces a formula that points at nothing.
set -euo pipefail

version="${1:?usage: render.sh <version> <SHA256SUMS> <out-dir>}"
sums="${2:?usage: render.sh <version> <SHA256SUMS> <out-dir>}"
out="${3:?usage: render.sh <version> <SHA256SUMS> <out-dir>}"
here="$(cd "$(dirname "$0")" && pwd)"

targets=(
  aarch64-apple-darwin
  x86_64-apple-darwin
  aarch64-unknown-linux-musl
  x86_64-unknown-linux-musl
  aarch64-pc-windows-msvc
  x86_64-pc-windows-msvc
)

# Homebrew's audit wants lower-case hex; winget's convention is upper-case.
brew=(-e "s/@VERSION@/${version}/g")
winget=(-e "s/@VERSION@/${version}/g")
for target in "${targets[@]}"; do
  case "$target" in
    *windows*) archive="diskflow-v${version}-${target}.zip" ;;
    *)         archive="diskflow-v${version}-${target}.tar.gz" ;;
  esac
  sha="$(awk -v f="$archive" '$2 == f || $2 == "*" f { print $1 }' "$sums")"
  [ -n "$sha" ] || { echo "error: no checksum for $archive in $sums" >&2; exit 1; }
  key="SHA256_$(echo "$target" | tr 'a-z-' 'A-Z_')"
  brew+=(-e "s/@${key}@/$(echo "$sha" | tr 'A-F' 'a-f')/g")
  winget+=(-e "s/@${key}@/$(echo "$sha" | tr 'a-f' 'A-F')/g")
done

mkdir -p "$out/homebrew"
sed "${brew[@]}" "$here/homebrew/diskflow.rb" > "$out/homebrew/diskflow.rb"

winget_dir="$out/winget/manifests/m/MustaphaBenchouk/DiskFlow/${version}"
mkdir -p "$winget_dir"
for manifest in "$here"/winget/*.yaml; do
  sed "${winget[@]}" "$manifest" > "$winget_dir/$(basename "$manifest")"
done

if grep -rn '@[A-Z0-9_]*@' "$out"; then
  echo "error: unrendered placeholders remain" >&2
  exit 1
fi
echo "rendered $out/homebrew/diskflow.rb and $winget_dir"
