#!/usr/bin/env bash
# Opt-in acceptance of the release binary and real read-only world fixtures.
# Run as the build user INSIDE a disposable Linux netns with only loopback UP.
# Arguments: isolated output directory, instance fixture, JDK home, backend binary.
set -euo pipefail
[[ $(ip -o link show | wc -l) = 1 && -e /sys/class/net/lo ]] || { echo 'isolated loopback namespace required' >&2; exit 2; }
[[ $EUID != 0 ]] || exit 2
out=$(realpath "$1"); source=$(realpath "$2"); jdk=$(realpath "$3"); bin=$(realpath "$4"); repo=$(cd "$(dirname "$0")/.." && pwd)
# Only disposable output roots; do not populate production mounts with fixtures.
case "$out" in
    /tmp|/tmp/*|"$repo/.test-data"|"$repo/.test-data/"*|"$repo/test-data"|"$repo/test-data/"*) ;;
    *) echo 'use /tmp or a repository test-data directory for smoke output' >&2; exit 2 ;;
esac
work=$(mktemp -d "$out/http-smoke.XXXXXXXX"); inst=$work/instances/fabric-26-3
mkdir -p "$inst" "$work/state" "$work/runtimes/java"
# A real private runtime, not a symlink escaping the disposable data root.
cp -a --reflink=auto "$jdk" "$work/runtimes/java/fixture"
[[ -x "$work/runtimes/java/fixture/bin/java" ]]
if [[ ${WORLD_DATA_EDIT_SMOKE:-0} == 1 ]]; then
    # Writable smoke is separate, opt-in, loopback-only and never starts the JVM.
    [[ $work == /tmp/* && ${WORLD_MAP_TEST_RUN:-0} == 0 ]] || { echo 'edit smoke requires /tmp output and no runtime test' >&2; exit 2; }
    # Use real map + region data but no installed mods in this edit-only copy.
    # The unrelated automatic mod-sync legitimately downgrades snapshots to read-only.
    (cd "$source" && tar -cf - world squaremap fabric-server-launch.jar) | tar -xf - -C "$inst"
else
# Keep the rendered PNGs genuine. In the private copy only, model three common
# mismatches: a missing spawn PNG, a published tile with no MCA, and a stale
# published pixel over a now-empty slot in an otherwise populated region.
region=world/dimensions/minecraft/overworld/region
(cd "$source" && tar --exclude=squaremap/web/tiles/minecraft_overworld/3/0_0.png \
    --exclude="$region/r.-1.-1.mca" -cf - world mods squaremap fabric-server-launch.jar) | tar -xf - -C "$inst"
python3 - "$inst/$region/r.0.-1.mca" <<'PYTHON'
import pathlib, sys
path = pathlib.Path(sys.argv[1])
# No symlink components or external hardlinks when editing the disposable copy.
assert path.resolve() == path and path.is_file() and path.stat().st_nlink == 1
slot = 770  # chunk (2,-8), same opaque pixel colour as saved chunk (3,-9)
with path.open('r+b') as f:
    f.seek(4 * slot)
    assert f.read(4) != bytes(4), 'expected saved slot in Fabric 26.3 source fixture'
    for table in (0, 4096):
        f.seek(table + 4 * slot)
        f.write(bytes(4))
PYTHON
fi
if [[ ${WORLD_MAP_TEST_RUN:-0} == 1 ]]; then
    # Same binaries/cache, private game world, no player traffic or outbound network.
    cp -a --reflink=auto "$source"/{.fabric,libraries,versions,server.jar,eula.txt,server.properties} "$inst/"
    mkdir -m700 "$inst/.mcs"; cp -a "$source/.mcs/bridge-install.json" "$inst/.mcs/"
    cp -a "$(dirname "$(dirname "$source")")/bridge-artifacts" "$work/bridge-artifacts"
fi
cd "$work"
svc=''; cleanup(){ [[ -z "$svc" ]] || kill -TERM "$svc" 2>/dev/null || :; wait || :; }; trap cleanup EXIT
export HOST=127.0.0.1 PORT=8091 MCS_ALLOWED_ORIGIN=http://127.0.0.1:8091
export MCS_DATA_PATH="$work"
set +x
source "$repo/test-scripts/stage1/read-admin.sh"
read_admin "$bin" --init-admin
"$bin" >backend.log 2>&1 & svc=$!
for _ in $(seq 1 60); do [[ $(curl -s -o /dev/null -w '%{http_code}' "$MCS_ALLOWED_ORIGIN/api/health") == 200 ]] && break; sleep .25; done
printf 'Acceptance evidence: %s\n' "$work"
export MCS_TEST_USERNAME MCS_TEST_PASSWORD
export MCS_MAP_FIXTURE="$inst" MCS_MAP_JAVA="$work/runtimes/java/fixture/bin/java"
if [[ ${WORLD_DATA_EDIT_SMOKE:-0} == 1 ]]; then
    node "$repo/test-scripts/world-data-edit-live-smoke.mjs"
else
    node "$repo/test-scripts/world-map-live-smoke.mjs"
fi
