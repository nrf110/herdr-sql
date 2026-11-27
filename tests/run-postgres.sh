#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
container=$(docker run --rm -d -e POSTGRES_PASSWORD=sql-test -p 127.0.0.1::5432 postgres:17-alpine)
trap 'docker stop "$container" >/dev/null' EXIT
for ((i=0; i<60; i++)); do
  if docker exec "$container" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1; then break; fi
  sleep 1
done
docker exec "$container" pg_isready -h 127.0.0.1 -U postgres
export HERDR_SQL_TEST_PGPORT=$(docker port "$container" 5432/tcp | head -1 | awk -F: '{print $NF}')
"${HERDR_APP_HOME:-$HOME/.config/herdr-app}/data/sql/venv/bin/python" -m unittest discover -s tests -v
