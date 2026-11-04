#!/usr/bin/env bash
set -euo pipefail

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

echo "=========================================================="
echo "    Running All MCS Real-world Verification Scenarios     "
echo "=========================================================="

"${CWD}/01_test_config_store.sh"
echo
"${CWD}/02_test_modrinth_search.sh"
echo
"${CWD}/03_test_modpack_detail.sh"
echo
"${CWD}/04_test_cas_cache_hit.sh"
echo
"${CWD}/05_test_vanilla_installer.sh"
echo
"${CWD}/06_test_paper_installer.sh"
echo
"${CWD}/07_test_eula_false_flow.sh"
echo
"${CWD}/08_test_curseforge_installer.sh"
echo
"${CWD}/09_test_modrinth_installer.sh"
echo
"${CWD}/10_test_vfs_integration.sh"
echo
"${CWD}/11_test_launch_args.sh"
echo
"${CWD}/12_test_preflight.sh"
echo
"${CWD}/13_test_mod_manager.sh"
echo
"${CWD}/14_test_world_dimensions.sh"

# Scenario 15 needs a prepared, exact-version NeoForge seed and explicit EULA acceptance.
if [[ -n "${MCS_BRIDGE_SERVER_SEED:-}" ]]; then
    bash "${CWD}/15_test_neoforge_bridge.sh"
else
    echo "[SCENARIO 15 SKIPPED] Set MCS_BRIDGE_SERVER_SEED and MCS_ACCEPT_EULA=true to run live bridge acceptance."
fi
echo
echo "=========================================================="
echo "  [ALL SCENARIOS PASSED] Fetcher, Cache & Config Verified!"
echo "=========================================================="
