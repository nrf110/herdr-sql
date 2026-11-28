#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd -P)
cargo build --locked --release --manifest-path "$root/helper/Cargo.toml" --target-dir "$root/helper/target"
bash "$root/scripts/deploy.sh" "$root/mods/sql" "$root/helper/target/release/herdr-sql-helper" dev "$root/install.sh"
