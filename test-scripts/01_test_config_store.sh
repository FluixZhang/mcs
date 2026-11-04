#!/usr/bin/env bash
set -euo pipefail

echo "=========================================================="
echo " [SCENARIO 1] Component ConfigStore & Schema Validation"
echo "=========================================================="

CWD="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${CWD}/mcs-backend"

# 运行 Config 模块的全量单元测试，包含边界校验、默认值回退、敏感信息脱敏
cargo test config::tests -- --nocapture

echo "==> [SCENARIO 1 PASSED] ConfigStore schema validation & masking verified."
