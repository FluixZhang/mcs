#!/usr/bin/env bash
# Single entry: host downloads/build/orchestration only; never host Java or MC.
set -euo pipefail
[[ ${MCS_ACCEPT_EULA:-} == true ]] || {
    echo 'Review Minecraft EULA and explicitly export MCS_ACCEPT_EULA=true; no prior consent is inherited.' >&2
    exit 2
}
SRC=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
BINARY=${1:-/data/srv/build/mcs/mcs-backend/target/release/mcs-backend}
ROOT=/data/srv/mcs/data/integration-stage1
FILE=/data/srv/mcs/docker-compose.integration-stage1.yml
[[ "$BINARY" = /* && -x "$BINARY" ]] || { echo 'An absolute executable release binary is required' >&2; exit 2; }
command -v docker >/dev/null
command -v python3 >/dev/null
docker compose version >/dev/null
docker network inspect nginx_net >/dev/null
mkdir -p "$ROOT/evidence"
# flock on the test data root excludes concurrent executions of this entrypoint.
exec 9>"$ROOT/orchestration.lock"
flock -n 9 || { echo 'Another stage1 run owns this test root' >&2; exit 2; }
cd /data/srv/mcs
compose() { docker compose -f "$FILE" "$@"; }
# Put only the dedicated project definition here; never read/write production compose.
cp "$SRC/compose.yml" "$FILE"
cleanup() {
    result=$?
    trap - EXIT
    compose down --remove-orphans --timeout 75 || true
    exit "$result"
}
trap cleanup EXIT
# Prior interrupted test processes cannot keep using fixtures during preparation.
compose down --remove-orphans --timeout 75
python3 "$SRC/prepare.py"
PYTHONDONTWRITEBYTECODE=1 python3 "$SRC/prefetch-forge.py"
# Source/build tree used for docker build only; services always from service dir.
docker build -t mcs-stage1-runtime:local -f "$SRC/Dockerfile" "$SRC"
compose config --quiet
bash "$SRC/install.sh"
# run-api.sh explicitly starts ONLY auth/backend. Client/runner use one-shot
# compose run --rm -T, whose restart policy is disabled by Compose run.
bash "$SRC/run-api.sh" "$BINARY"
compose down --remove-orphans --timeout 75
python3 "$SRC/summarize.py"
sha256sum "$BINARY" "$ROOT/bin/mcs-backend"
echo "Complete: $SRC/results.json; raw evidence: $ROOT/evidence"
