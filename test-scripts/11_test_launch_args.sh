#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 11] Launch Arguments Management & Lifecycle"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

INSTANCE_DIR="/tmp/mcs_args_test_vanilla"
rm -rf "${INSTANCE_DIR}"

echo "==> [STEP 1] Installing real Vanilla 1.20.4 server instance (reusing CAS cache)..."
cargo run --bin verify-installer -- install-vanilla \
  --version 1.20.4 \
  --instance args_vanilla_target \
  --agree-eula \
  --keep

ACTUAL_INST_DIR="/tmp/mcs_verify_inst_args_vanilla_target"

echo "==> [STEP 2] Running real-world Launch Arguments & Process Lifecycle Integration Test..."
cargo run --bin verify-installer -- test-launch-args --dir "${ACTUAL_INST_DIR}"

# 验证结束后清理测试现场
rm -rf "${ACTUAL_INST_DIR}"

echo "==> [SCENARIO 11 PASSED] Dynamic parameter synthesis, State Guard and process start/stop lifecycle fully verified."
