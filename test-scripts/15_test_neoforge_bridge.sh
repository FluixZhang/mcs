#!/usr/bin/env bash
# Live acceptance against an explicitly prepared NeoForge 1.20.4 server.
# MCS_BRIDGE_SERVER_SEED must contain libraries/.../<tested-loader>/unix_args.txt.
# Seed files are copied, never hardlinked. Existing worlds/mods are NOT copied.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
: "${MCS_BRIDGE_SERVER_SEED:?Set to a prepared NeoForge 1.20.4 server directory}"
: "${MCS_ACCEPT_EULA:?Set true only after accepting https://aka.ms/MinecraftEULA}"
[[ "$MCS_ACCEPT_EULA" == true ]] || { echo 'EULA not accepted' >&2; exit 1; }
JAVA17="${MCS_BRIDGE_JAVA:-/usr/lib/jvm/java-17-openjdk-amd64/bin/java}"
GRADLE="${MCS_BRIDGE_GRADLE:-$ROOT/.tools/gradle-8.8/bin/gradle}"
export CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=2
"$GRADLE" -p "$ROOT/mc-bridge" --max-workers=2 build releaseManifest
MANIFEST="$ROOT/mc-bridge/bridge-neoforge/build/libs/manifest.json"
JAR="$(python3 - "$MANIFEST" <<'PY'
import json, pathlib, sys
p = pathlib.Path(sys.argv[1]); m = json.loads(p.read_text()); print(p.parent / m['file'])
PY
)"
# Test fixtures/evidence live under the project test-data directory.
mkdir -p /data/srv/build/mcs/test-data/bridge-tests
TEST_DIR="$(mktemp -d /data/srv/build/mcs/test-data/bridge-tests/run-XXXXXXXX)"
cleanup() {
    if [[ "${MCS_BRIDGE_KEEP_TEST:-false}" == true ]]; then
        echo "Retained test evidence: $TEST_DIR"
    else
        rm -rf -- "$TEST_DIR"
    fi
}
trap cleanup EXIT
mkdir -p "$TEST_DIR/server"
cp -a -- "$MCS_BRIDGE_SERVER_SEED/libraries" "$TEST_DIR/server/libraries"
printf 'eula=true\n' > "$TEST_DIR/server/eula.txt"
printf 'server-ip=127.0.0.1\nserver-port=0\nonline-mode=false\nlevel-name=world\nlevel-type=minecraft:flat\ngenerate-structures=false\nview-distance=2\nsimulation-distance=2\nmax-players=2\n' > "$TEST_DIR/server/server.properties"
cargo run --manifest-path "$ROOT/mcs-backend/Cargo.toml" --bin verify-bridge --offline -- \
    "$TEST_DIR/server" "$JAVA17" "$MANIFEST" "$JAR"
