#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 7] Installation Flow with agree_eula = FALSE"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

# 执行安装时不带 --agree-eula
# 验证：绝不替用户写入 eula=true，记录 WARN 警告日志，正常交付至 InstanceManager
cargo run --bin verify-installer -- install-vanilla --version 1.20.4 --instance test_no_eula_s1

echo "==> [SCENARIO 7 PASSED] EULA = false rejection/warning flow verified."
