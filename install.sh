#!/usr/bin/env bash
set -euo pipefail
repo=nrf110/herdr-sql
case $(uname -s) in Darwin) os=darwin;; Linux) os=linux;; *) echo 'Unsupported OS; Windows support is not available yet.' >&2; exit 1;; esac
case $(uname -m) in arm64|aarch64) arch=arm64;; x86_64|amd64) arch=x86_64;; *) echo 'Unsupported architecture' >&2; exit 1;; esac
version=${1:-latest}
if [[ "$version" == latest ]]; then
  url=$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest")
  version=${url##*/}
fi
version=${version#v}
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo 'Expected a release version such as v0.1.0' >&2; exit 1; }
name="herdr-sql-$version-$os-$arch"
base="https://github.com/$repo/releases/download/v$version"
mode=${2:-install}
if [[ "$mode" == --apply || "$mode" == --discard ]]; then
  stage=${3:?Missing update staging directory}
  prefix="${HERDR_APP_HOME:-$HOME/.config/herdr-app}/data/sql/.update."
  suffix=${stage#"$prefix"}
  [[ "$stage" == "$prefix"* && "$suffix" =~ ^[a-zA-Z0-9]{6}$ && -d "$stage" && ! -L "$stage" ]] || { echo 'Invalid update staging directory' >&2; exit 1; }
  if [[ "$mode" == --discard ]]; then rm -rf "$stage"; exit 0; fi
else
  if [[ "$mode" == --prepare ]]; then
    data="${HERDR_APP_HOME:-$HOME/.config/herdr-app}/data/sql"
    mkdir -p "$data"
    stage=$(mktemp -d "$data/.update.XXXXXX")
  else
    [[ "$mode" == install ]] || { echo 'Invalid installation mode' >&2; exit 1; }
    stage=$(mktemp -d)
  fi
fi
trap 'rm -rf "$stage"' EXIT
cd "$stage"
if [[ "$mode" != --apply ]]; then
  curl -fsSL --connect-timeout 10 --max-time 120 --retry 2 "$base/$name.tar.gz" -o "$name.tar.gz"
  curl -fsSL --connect-timeout 10 --max-time 30 --retry 2 "$base/$name.tar.gz.sha256" -o "$name.tar.gz.sha256"
fi
expected=$(awk -v file="$name.tar.gz" 'NF==2 && $2==file {print $1}' "$name.tar.gz.sha256")
[[ "$expected" =~ ^[0-9a-fA-F]{64}$ ]] || { echo 'Invalid release checksum' >&2; exit 1; }
if command -v sha256sum >/dev/null; then actual=$(sha256sum "$name.tar.gz"); else actual=$(shasum -a 256 "$name.tar.gz"); fi
[[ "${actual%% *}" == "$expected" ]] || { echo 'Release checksum mismatch' >&2; exit 1; }
if [[ "$mode" == --prepare ]]; then
  trap - EXIT
  printf '%s\n' "$stage"
  exit 0
fi
tar -xzf "$name.tar.gz"
[[ $(cat "$name/VERSION") == "$version" ]] || { echo 'Release version mismatch' >&2; exit 1; }
bash "$name/deploy.sh" "$name/mods/sql" "$name/bin/herdr-sql-helper" "$version" "$name/install.sh"
cd /
rm -rf "$stage"
trap - EXIT
