#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd -P)
version=$1
platform=$2
binary=$3
out=$4
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo 'Invalid release version' >&2; exit 1; }
case "$platform" in darwin-arm64|darwin-x86_64|linux-arm64|linux-x86_64) ;; *) echo 'Unsupported platform' >&2; exit 1;; esac
[[ $(awk -F '"' '/^version = / {print $2; exit}' "$root/helper/Cargo.toml") == "$version" ]] || { echo 'Cargo version must match release version' >&2; exit 1; }
mkdir -p "$out"
out=$(cd "$out" && pwd -P)
name="herdr-sql-$version-$platform"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/$name/mods/sql" "$stage/$name/bin"
for file in mod.json main.js transport.js completion.js results.js updates.js; do cp "$root/mods/sql/$file" "$stage/$name/mods/sql/$file"; done
install -m 755 "$binary" "$stage/$name/bin/herdr-sql-helper"
cp "$root/scripts/deploy.sh" "$root/install.sh" "$root/LICENSE" "$root/README.md" "$stage/$name/"
python3 "$root/scripts/notices.py" "$stage/$name/THIRD-PARTY"
printf '%s\n' "$version" > "$stage/$name/VERSION"
tar -czf "$out/$name.tar.gz" -C "$stage" "$name"
(cd "$out"; if command -v sha256sum >/dev/null; then sha256sum "$name.tar.gz"; else shasum -a 256 "$name.tar.gz"; fi) > "$out/$name.tar.gz.sha256"
