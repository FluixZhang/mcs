#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 5] Vanilla End-to-End Installation & Launch"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

# 执行完整的原版 1.20.4 安装、CAS 缓存、EULA 注入、InstanceManager 登记与进程启动验证
cargo run --bin verify-installer -- install-vanilla --version 1.20.4 --instance test_vanilla_s1 --agree-eula --start

echo "==> [SCENARIO 5 PASSED] Full Vanilla installation & instance lifecycle verified."
