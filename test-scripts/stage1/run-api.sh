#!/usr/bin/env bash
# Host-side orchestration only. All backend/Java/MC execution is in Compose.
set -euo pipefail
ROOT=/data/srv/mcs/data/integration-stage1
FILE=/data/srv/mcs/docker-compose.integration-stage1.yml
SRC=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
BINARY=${1:?usage: run-api.sh /absolute/path/to/release/mcs-backend}
[[ "$BINARY" = /* && -x "$BINARY" ]]
mkdir -p "$ROOT"/{scripts,bin,state,tmp,evidence}
cp "$SRC/compose.yml" "$FILE"
cd /data/srv/mcs
compose() { docker compose -f "$FILE" "$@"; }
cleanup() {
    compose logs --no-color backend > "$ROOT/evidence/backend-final.log" || true
    compose down --remove-orphans --timeout 75 || true
}
trap cleanup EXIT
# Stop before replacing a mounted executable (also avoids text-file-busy races).
compose stop backend
cp "$BINARY" "$ROOT/bin/mcs-backend.new"
chmod 755 "$ROOT/bin/mcs-backend.new"
mv "$ROOT/bin/mcs-backend.new" "$ROOT/bin/mcs-backend"
cp "$SRC"/{auth_mock.py,api_acceptance.py} "$ROOT/scripts/"
sha256sum "$ROOT/bin/mcs-backend" > "$ROOT/evidence/backend-binary.sha256"
docker image inspect mcs-stage1-runtime:local > "$ROOT/evidence/runtime-image.json"
compose config > "$ROOT/evidence/compose-resolved.yml"
compose up -d auth backend
client() {
    compose run --rm -T --name mcs-stage1-acceptance client python /stage1/scripts/api_acceptance.py "$1" 2>&1 | tee "$ROOT/evidence/$1-console.log"
}
client matrix
compose stop backend
compose rm -f backend
compose up -d backend
client retention
client crash-start
compose kill -s SIGKILL backend
compose rm -f backend
compose up -d backend
client recovery
printf 'PASS all stages; evidence: %s/evidence\n' "$ROOT"
