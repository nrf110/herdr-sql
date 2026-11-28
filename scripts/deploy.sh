#!/usr/bin/env bash
set -euo pipefail
# Usage: deploy.sh <mod-directory> <helper-binary> <version> [installer]
source_dir=$1
binary=$2
version=${3:-dev}
installer=${4:-"$(dirname "$0")/install.sh"}
home=${HERDR_APP_HOME:-$HOME/.config/herdr-app}
mkdir -p "$home"
home=$(cd "$home" && pwd -P)
target="$home/mods/sql"
data="$home/data/sql"
marker='github.com/nrf110/herdr-sql'
if [[ -L "$target" || -L "$data" ]]; then
  echo 'Refusing symlinked SQL installation' >&2; exit 1
fi
if [[ -e "$target" ]]; then
  owner=$(cat "$target/.source" 2>/dev/null || true)
  # Adopt source installations from this repository, including older installers.
  if [[ "$owner" != "$marker" ]]; then
    if [[ "$owner" != /* || ! -f "$owner/helper/Cargo.toml" || ! -f "$owner/mods/sql/mod.json" ]] || ! grep -q '^name = "herdr-sql-helper"$' "$owner/helper/Cargo.toml"; then
      printf 'Refusing to overwrite %s\n' "$target" >&2; exit 1
    fi
  fi
fi
for file in mod.json main.js transport.js completion.js results.js updates.js; do
  [[ -f "$source_dir/$file" ]] || { echo "Missing mod file $file" >&2; exit 1; }
done
[[ -f "$binary" ]] || { echo 'Missing helper executable' >&2; exit 1; }
[[ -f "$installer" ]] || { echo 'Missing update installer' >&2; exit 1; }
if ! "$binary" --version; then
  echo 'Helper cannot run on this system. On Linux, install libpq 17+ before retrying.' >&2
  exit 1
fi
mkdir -p "$home/mods" "$data/bin"
chmod 700 "$data" "$data/bin"
stage=$(mktemp -d "$data/.install.XXXXXX")
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/mod"
for file in mod.json main.js transport.js completion.js results.js updates.js; do cp "$source_dir/$file" "$stage/mod/$file"; done
printf '%s\n' "$marker" > "$stage/mod/.source"
printf '%s\n' "$version" > "$stage/mod/.version"
install -m 700 "$binary" "$stage/helper"
install -m 700 "$installer" "$stage/install.sh"
mv -f "$stage/install.sh" "$data/bin/install.sh"
mv -f "$stage/helper" "$data/bin/herdr-sql-helper"
if [[ -d "$target" ]]; then
  for file in mod.json updates.js transport.js completion.js results.js .source .version main.js; do
    if [[ ! -f "$target/$file" ]] || ! cmp -s "$stage/mod/$file" "$target/$file"; then mv -f "$stage/mod/$file" "$target/$file"; fi
  done
else
  mv "$stage/mod" "$target"
fi
if [[ -d "$target/helper" && ! -L "$target/helper" ]]; then
  rm -r "$target/helper"
  if [[ -f "$data/venv/pyvenv.cfg" && ! -L "$data/venv" ]]; then rm -r "$data/venv"; fi
fi
printf 'SQL %s installed in %s\n' "$version" "$target"
