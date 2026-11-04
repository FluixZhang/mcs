#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 2] Real Modrinth Modpack Search Pipeline"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

# 真实向 Modrinth API 查询整合包 (关键词 create, loader=neoforge, version=1.20.1)
cargo run --bin verify-fetcher -- search --keyword create --loader neoforge --version 1.20.1

echo "==> [SCENARIO 2 PASSED] Real search query verified with live API."
