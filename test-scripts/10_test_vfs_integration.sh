#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 10] Real Vanilla Instance & Scoped VFS Sandbox"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

INSTANCE_DIR="/tmp/mcs_vfs_test_vanilla"
rm -rf "${INSTANCE_DIR}"

echo "==> [STEP 1] Installing real Vanilla 1.20.4 server instance (reusing CAS cache)..."
cargo run --bin verify-installer -- install-vanilla \
  --version 1.20.4 \
  --instance vfs_vanilla_target \
  --agree-eula \
  --keep

# verify-installer 将实例置于 /tmp/mcs_verify_inst_vfs_vanilla_target
ACTUAL_INST_DIR="/tmp/mcs_verify_inst_vfs_vanilla_target"

echo "==> [STEP 2] Running comprehensive Scoped VFS operations on real Vanilla instance..."
cargo run --bin verify-installer -- test-vfs --dir "${ACTUAL_INST_DIR}"

# 验证结束后清理测试现场
rm -rf "${ACTUAL_INST_DIR}"

echo "==> [SCENARIO 10 PASSED] Scoped VFS, atomic editing, mod toggling and sandbox security fully verified on live Vanilla instance."
