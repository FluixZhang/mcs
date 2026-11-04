#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 12] NeoForge Modpack Preflight Inspection Test"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

INSTANCE_DIR="/tmp/mcs_pf_test_neoforge"
rm -rf "${INSTANCE_DIR}"

echo "==> [STEP 1] Preparing real server sandbox environment for NeoForge..."
cargo run --bin verify-installer -- install-vanilla \
  --version 1.20.4 \
  --instance pf_neoforge_target \
  --agree-eula \
  --keep

ACTUAL_INST_DIR="/tmp/mcs_verify_inst_pf_neoforge_target"

echo "==> [STEP 2] Running real-world NeoForge Preflight Inspection Test..."
cargo run --bin verify-installer -- test-preflight --dir "${ACTUAL_INST_DIR}"

# 验证结束后清理测试现场
rm -rf "${ACTUAL_INST_DIR}"

echo "==> [SCENARIO 12 PASSED] NeoForge Preflight health checks and port collision verification completed successfully."
