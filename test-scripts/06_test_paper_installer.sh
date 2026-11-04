#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 6] PaperMC End-to-End Installation & Launch"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

# 执行完整的 Paper 1.20.4 安装 (指定稳定 build 319)、CAS 缓存、EULA 注入、InstanceManager 登记与进程启动验证
cargo run --bin verify-installer -- install-paper --version 1.20.4 --build 319 --instance test_paper_s1 --agree-eula --start

echo "==> [SCENARIO 6 PASSED] Full Paper installation, scoped logs & instance lifecycle verified."
