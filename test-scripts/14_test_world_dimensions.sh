#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 14] Multi-Format World & Dimensions Integration"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

INSTANCE_DIR="/tmp/mcs_worlds_test_target"
rm -rf "${INSTANCE_DIR}"

echo "==> [STEP 1] Preparing live server instance directory..."
cargo run --bin verify-installer -- install-vanilla \
  --version 1.20.4 \
  --instance worlds_test_target \
  --agree-eula \
  --keep

ACTUAL_INST_DIR="/tmp/mcs_verify_inst_worlds_test_target"

echo "==> [STEP 2] Running comprehensive Multi-Format World & Dimensions Integration Test..."
cargo run --bin verify-installer -- test-worlds --dir "${ACTUAL_INST_DIR}"

# 验证结束后清理测试现场
rm -rf "${ACTUAL_INST_DIR}"

echo "==> [SCENARIO 14 PASSED] All World & Multi-Format Dimensions lifecycle checks verified successfully."
