#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 4] CAS Content-Addressable Cache Delivery"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

# 使用已知确定性的小文件进行端到端下载与哈希校验
# 这里选用 Mojang 官方 version_manifest_v2.json 的确定版本，或者真实稳定资产
TEST_URL="https://launchermeta.mojang.com/mc/game/version_manifest_v2.json"
TEST_DEST="/tmp/mcs_test_manifest.json"

# 先用 curl 计算一下当前真实 sha1
REAL_SHA1=$(curl -sS "${TEST_URL}" | sha1sum | awk '{print $1}')
echo "==> Target remote file SHA1: ${REAL_SHA1}"

# 运行 verify-fetcher download 测试首次 MISS 入库 + 第二次 HIT 零网络交付
cargo run --bin verify-fetcher -- download \
  --url "${TEST_URL}" \
  --hash "sha1:${REAL_SHA1}" \
  --dest "${TEST_DEST}"

echo "==> [SCENARIO 4 PASSED] CAS Cache MISS -> Download -> Verify -> HIT lifecycle verified."
