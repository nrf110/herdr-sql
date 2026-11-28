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
# A real helper bootstrap must work from the installed archive without a toolchain.
"$HERDR_APP_HOME/data/sql/bin/herdr-sql-helper" bootstrap "$HERDR_APP_HOME/data/sql" > "$stage/ready"
grep -q '"port"' "$stage/ready"
printf 'preserve me' > "$HERDR_APP_HOME/data/sql/draft-sentinel"
bash "$package/deploy.sh" "$package/mods/sql" "$package/bin/herdr-sql-helper" "$version"
[[ $(cat "$HERDR_APP_HOME/data/sql/draft-sentinel") == 'preserve me' ]]
printf 'unrelated' > "$HERDR_APP_HOME/mods/sql/.source"
if bash "$package/deploy.sh" "$package/mods/sql" "$package/bin/herdr-sql-helper" "$version"; then echo 'Collision not refused' >&2; exit 1; fi
