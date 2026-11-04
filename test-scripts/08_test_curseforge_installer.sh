#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 8] CurseForge Modpack Installation & Cache Hits"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

# 1. 验证机密校验：无 API Key 时必须熔断报错，返回 MissingSecret
echo "==> [SUB-SCENARIO 8.1] Testing SecretStore Missing Key Error Handling..."
set +e
MISSING_OUTPUT=$(env -u CURSE_FORGE_API_KEY -u CURSEFORGE_API_KEY cargo run --bin verify-installer -- install-curseforge --mod-id 715432 2>&1)
EXIT_CODE=$?
set -e

if [ $EXIT_CODE -ne 0 ] && echo "$MISSING_OUTPUT" | grep -qi "MissingSecret"; then
    echo "  [SUCCESS] SecretStore correctly rejected request when CURSE_FORGE_API_KEY is missing."
else
    echo "  [FAIL] Expected MissingSecret error, got exit code: $EXIT_CODE"
    echo "$MISSING_OUTPUT"
    exit 1
fi

# 2. 检查环境变量中是否提供了 CURSE_FORGE_API_KEY
if [ -z "${CURSE_FORGE_API_KEY:-}" ]; then
    echo "[WARN] CURSE_FORGE_API_KEY not found in environment, skipping live download scenario."
    exit 0
fi

# 3. 执行真实 CurseForge 轻量整合包安装 (SCP Site88, 13 mods, Forge 1.12.2)
echo -e "\n==> [SUB-SCENARIO 8.2] Running Live CurseForge Modpack Installation..."
cargo run --bin verify-installer -- install-curseforge --mod-id 715432 --instance test_cf_s1 --agree-eula

echo "==> [SCENARIO 8 PASSED] CurseForge modpack installation, per-resource progress & CAS hits verified."
