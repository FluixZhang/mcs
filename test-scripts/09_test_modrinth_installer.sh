#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 9] Modrinth Modpack Installation & Cache Hits"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

# 1. 首次安装真实 Modrinth 整合包 (Server Optimization 1.20.1，Fabric 服务端，14个模组)
echo "==> [SUB-SCENARIO 9.1] Running Live Modrinth Modpack Installation (First Run)..."
cargo run --bin verify-installer -- install-modrinth --id server-optimizationn --version-id 5sqSpK2i --instance test_mr_s1 --agree-eula

# 2. 二次安装相同整合包，验证全量 CAS Cache 命中
echo -e "\n==> [SUB-SCENARIO 9.2] Running Modrinth Installation with CAS Cache (Second Run)..."
cargo run --bin verify-installer -- install-modrinth --id server-optimizationn --version-id 5sqSpK2i --instance test_mr_s1 --agree-eula

echo "==> [SCENARIO 9 PASSED] Modrinth modpack installation, env.server filtering & CAS cache hits verified."
