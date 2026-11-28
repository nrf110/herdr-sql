#!/usr/bin/env bash
set -euo pipefail
archive=$1
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
archive=$(cd "$(dirname "$archive")" && pwd)/$(basename "$archive")
name=$(basename "$archive" .tar.gz)
tar -xzf "$archive" -C "$stage"
export HERDR_APP_HOME="$stage/home"
package="$stage/$name"
version=$(cat "$package/VERSION")
bash "$package/deploy.sh" "$package/mods/sql" "$package/bin/herdr-sql-helper" "$version"
[[ $(cat "$HERDR_APP_HOME/mods/sql/.version") == "$version" ]]
[[ -x "$HERDR_APP_HOME/data/sql/bin/herdr-sql-helper" ]]
[[ -x "$HERDR_APP_HOME/data/sql/bin/install.sh" ]]
[[ -f "$HERDR_APP_HOME/mods/sql/updates.js" ]]
# A real helper bootstrap must work from the installed archive without a toolchain.
"$HERDR_APP_HOME/data/sql/bin/herdr-sql-helper" bootstrap "$HERDR_APP_HOME/data/sql" > "$stage/ready"
grep -q '"port"' "$stage/ready"
printf 'preserve me' > "$HERDR_APP_HOME/data/sql/draft-sentinel"
prepared=$(mktemp -d "$HERDR_APP_HOME/data/sql/.update.XXXXXX")
cp "$archive" "$archive.sha256" "$prepared/"
bash "$HERDR_APP_HOME/data/sql/bin/install.sh" "$version" --apply "$prepared"
[[ ! -e "$prepared" ]]
[[ $(cat "$HERDR_APP_HOME/data/sql/draft-sentinel") == 'preserve me' ]]
prepared=$(mktemp -d "$HERDR_APP_HOME/data/sql/.update.XXXXXX")
cp "$archive" "$archive.sha256" "$prepared/"
printf 'corruption' >> "$prepared/$name.tar.gz"
if bash "$HERDR_APP_HOME/data/sql/bin/install.sh" "$version" --apply "$prepared"; then echo 'Invalid checksum accepted' >&2; exit 1; fi
[[ $(cat "$HERDR_APP_HOME/mods/sql/.version") == "$version" ]]
printf 'unrelated' > "$HERDR_APP_HOME/mods/sql/.source"
if bash "$package/deploy.sh" "$package/mods/sql" "$package/bin/herdr-sql-helper" "$version" "$package/install.sh"; then echo 'Collision not refused' >&2; exit 1; fi
