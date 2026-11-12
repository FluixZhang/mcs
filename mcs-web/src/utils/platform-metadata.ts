export type JsonObject = Record<string, unknown>;
export function object(value: unknown): JsonObject { return value !== null && typeof value === 'object' && !Array.isArray(value) ? value as JsonObject : {}; }
export function objects(value: unknown): JsonObject[] { return Array.isArray(value) ? value.filter(v => v !== null && typeof v === 'object' && !Array.isArray(v)) as JsonObject[] : []; }
export function text(value: unknown): string { return typeof value === 'string' ? value : ''; }
export function sourceLabel(value: unknown): string {
  return ({ platform: '平台资料', jar_fallback: '文件内声明', required_dependency: '必需依赖保留', conflict: '信息不一致', unknown: '未提供' } as Record<string, string>)[text(value)] ?? '未提供';
}
export function metadataSummary(value: unknown) {
  const assessment = object(value); const platform = object(assessment.platform);
  const warnings = objects(platform.warnings).map(w => ({ code: text(w.code), field: text(w.field), message: text(w.message) })).filter(w => w.message);
  const compatible = typeof assessment.compatible === 'boolean' ? assessment.compatible : null;
  return { assessment, platform, warnings, compatible, label: compatible === null ? '未提供' : compatible ? '支持当前实例' : '不支持当前实例',
    needsAttention: compatible === false };
}
