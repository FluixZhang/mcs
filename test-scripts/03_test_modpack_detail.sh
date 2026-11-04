#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 3] Real Modpack Metadata & Version Resolution"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

# 真实获取指定 Modrinth 整合包的详细图文与版本文件
cargo run --bin verify-fetcher -- detail --id create_plus

echo "==> [SCENARIO 3 PASSED] Modpack detail & primary file resolution verified."
