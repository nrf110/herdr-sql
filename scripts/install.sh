#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd -P)
home=${HERDR_APP_HOME:-$HOME/.config/herdr-app}
mkdir -p "$home"
home=$(cd "$home" && pwd -P)
target="$home/mods/sql"
data="$home/data/sql"
if [[ -L "$target" || ( -e "$target" && ( ! -f "$target/.source" || $(cat "$target/.source") != "$root" ) ) ]]; then
  printf 'Refusing to overwrite %s\n' "$target" >&2
  exit 1
fi
cargo build --locked --release --manifest-path "$root/helper/Cargo.toml" --target-dir "$root/helper/target"
mkdir -p "$home/mods" "$data/bin"
chmod 700 "$data" "$data/bin"
tmp=$(mktemp "$data/bin/.helper.XXXXXX")
trap 'rm -f "$tmp"' EXIT
install -m 700 "$root/helper/target/release/herdr-sql-helper" "$tmp"
mv -f "$tmp" "$data/bin/herdr-sql-helper"
if [[ -d "$target" ]]; then
  for file in mod.json main.js transport.js completion.js results.js; do
    [[ -f "$target/$file" ]] && cmp -s "$root/mods/sql/$file" "$target/$file" || cp "$root/mods/sql/$file" "$target/$file"
  done
else
  stage=$(mktemp -d "$data/.mod.XXXXXX")
  for file in mod.json main.js transport.js completion.js results.js; do
    cp "$root/mods/sql/$file" "$stage/$file"
  done
  printf '%s' "$root" > "$stage/.source"
  mv "$stage" "$target"
fi
# Remove executable source from the watched mod directory after migrating the owned installation.
if [[ -d "$target/helper" && ! -L "$target/helper" ]]; then
  rm -r "$target/helper"
  if [[ -f "$data/venv/pyvenv.cfg" && ! -L "$data/venv" ]]; then
    rm -r "$data/venv"
  fi
fi
printf 'SQL installed in %s\n' "$target"
