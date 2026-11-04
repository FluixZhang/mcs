#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 13] Real-world Mod Lifecycle & Safety Guard Test"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

INSTANCE_DIR="/tmp/mcs_mods_test_neoforge"
rm -rf "${INSTANCE_DIR}"

echo "==> [STEP 1] Preparing live server instance directory for NeoForge mod testing..."
cargo run --bin verify-installer -- install-vanilla \
  --version 1.20.4 \
  --instance mods_neoforge_target \
  --agree-eula \
  --keep

ACTUAL_INST_DIR="/tmp/mcs_verify_inst_mods_neoforge_target"

echo "==> [STEP 2] Running comprehensive Mod Management Real-World Test..."
cargo run --bin verify-installer -- test-mods --dir "${ACTUAL_INST_DIR}"

# 验证结束后清理测试现场
rm -rf "${ACTUAL_INST_DIR}"

echo "==> [SCENARIO 13 PASSED] All 7 Mod management scenarios verified successfully."
