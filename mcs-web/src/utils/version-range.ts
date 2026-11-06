// 语义化版本解析与范围计算工具函数

/**
 * 将 Minecraft 语义化版本转为可精确比较的数字权重数组
 * 如 "1.7.10" -> [1, 7, 10]
 * 如 "1.20.4" -> [1, 20, 4]
 * 如 "26.3" -> [26, 3, 0]
 */
export function parseMcVersionParts(ver: string): number[] {
  if (!ver) return [0, 0, 0];
  const cleaned = ver.trim().split('-')[0].replace(/^v/i, '');
  const parts = cleaned.split('.').map((p) => {
    const num = parseInt(p, 10);
    return isNaN(num) ? 0 : num;
  });
  while (parts.length < 3) parts.push(0);
  return parts;
}

export function compareMcVersions(a: string, b: string): number {
  const pa = parseMcVersionParts(a);
  const pb = parseMcVersionParts(b);
  for (let i = 0; i < Math.max(pa.length, pb.length); i++) {
    const valA = pa[i] || 0;
    const valB = pb[i] || 0;
    if (valA !== valB) {
      return valA - valB;
    }
  }
  return a.localeCompare(b);
}

/**
 * 格式化多个 Minecraft 版本的范围展示
 * - 若版本为空：返回 "未知版本"
 * - 若只有 1 个：返回 "MC 1.20.1"
 * - 若有多个：排序后计算 [最低] 到 [最高]，返回 "MC 1.20.1 - MC 26.3"
 */
export function formatVersionRange(versions?: string[]): string {
  if (!versions || versions.length === 0) return '未知版本';
  // 过滤清洗掉明显不是 MC 版本的非数字条目 (如纯 loader 名字等杂项)
  const valid = versions
    .map((v) => v.trim())
    .filter((v) => v && (v.startsWith('1.') || /^\d+\./.test(v)));

  if (valid.length === 0) {
    return versions.length === 1 ? `MC ${versions[0]}` : `MC ${versions[0]} - MC ${versions[versions.length - 1]}`;
  }

  // 从小到大排序
  const sorted = Array.from(new Set(valid)).sort(compareMcVersions);
  const lowest = sorted[0];
  const highest = sorted[sorted.length - 1];

  if (lowest === highest) {
    return `MC ${lowest}`;
  }
  return `MC ${lowest} - MC ${highest}`;
}

/**
 * 格式化模组加载器 (Loader) 的标签展示
 * - 若只有 1 个：返回 "NEOFORGE"
 * - 若有多个：排序排重后连接展示，例如 "FABRIC / FORGE / NEOFORGE"
 */
export function formatLoaderRange(loaders?: (string | any)[]): string {
  if (!loaders || loaders.length === 0) return '通用模组';
  const clean = Array.from(
    new Set(
      loaders.map((l) => (typeof l === 'string' ? l.trim().toUpperCase() : String(l).toUpperCase()))
    )
  ).filter(Boolean);

  if (clean.length === 0) return '通用模组';
  if (clean.length === 1) return clean[0];
  return clean.join(' / ');
}
