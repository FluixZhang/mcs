#!/usr/bin/env bash
# Opt-in acceptance of the release binary and real read-only world fixtures.
# Run as the build user INSIDE a disposable Linux netns with only loopback UP.
# Arguments: isolated output directory, instance fixture, JDK home, backend binary.
set -euo pipefail
[[ $(ip -o link show | wc -l) = 1 && -e /sys/class/net/lo ]] || { echo 'isolated loopback namespace required' >&2; exit 2; }
[[ $EUID != 0 ]] || exit 2
out=$(realpath "$1"); source=$(realpath "$2"); jdk=$(realpath "$3"); bin=$(realpath "$4"); repo=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "$out/http-smoke.XXXXXXXX"); inst=$work/instances/fabric-26-3
mkdir -p "$inst" "$work/state"
cp -a "$source/world" "$source/mods" "$source/squaremap" "$source/fabric-server-launch.jar" "$inst/"
if [[ ${WORLD_MAP_TEST_RUN:-0} == 1 ]]; then
    # Same binaries/cache, private game world, no player traffic or outbound network.
    cp -a --reflink=auto "$source"/{.fabric,libraries,versions,server.jar,eula.txt,server.properties} "$inst/"
    mkdir -m700 "$inst/.mcs"; cp -a "$source/.mcs/bridge-install.json" "$inst/.mcs/"
    cp -a "$(dirname "$(dirname "$source")")/bridge-artifacts" "$work/bridge-artifacts"
    export MCS_BRIDGE_ARTIFACT_STORE="$work/bridge-artifacts"
    export MCS_BRIDGE_RUNTIME_ROOT; MCS_BRIDGE_RUNTIME_ROOT=$(mktemp -d "$out/rt.XXXXXX")
fi
cd "$work"
python3 "$repo/test-scripts/stage1/auth_mock.py" >auth.log 2>&1 & auth=$!
svc=''; cleanup(){ [[ -z "$svc" ]] || kill -TERM "$svc" 2>/dev/null || :; kill "$auth" 2>/dev/null || :; wait || :; }; trap cleanup EXIT
export HOST=127.0.0.1 PORT=8091 MCS_ALLOWED_ORIGIN=http://127.0.0.1:8091 MCS_AUTH_VERIFY_URL=http://127.0.0.1:8090/api/session/verify MCS_AUTH_CLIENT_ID=mcs-stage1
export MCS_DATABASE_PATH=$work/state/test.sqlite3 MCS_INSTANCES_ROOT=$work/instances MCS_JAVA_ROOTS=$jdk
"$bin" >backend.log 2>&1 & svc=$!
for _ in $(seq 1 60); do curl -fsS "$MCS_ALLOWED_ORIGIN/api/health" > /dev/null 2>&1 && break; sleep .25; done
printf 'Acceptance evidence: %s\n' "$work"
export MCS_MAP_FIXTURE="$inst" MCS_MAP_JAVA="$jdk/bin/java"
node "$repo/test-scripts/world-map-live-smoke.mjs"
