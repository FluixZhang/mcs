import { useEffect, useState } from 'react';
import { AlertTriangle } from 'lucide-react';
import {
  MIN_SUPPORTED_MC_VERSION,
  evaluateMcVersion,
  type McVersionPolicyEvaluation,
} from '../../utils/mc-version-policy';

type OptimisticBounds = { low: string; high: string };
type Candidate = {
  artifact_id: string;
  verified: boolean;
  optimistic_verified?: boolean;
  verification_kind?: 'direct' | 'optimistic' | null;
  optimistic_bounds?: OptimisticBounds | null;
  basis?: string;
};

const reason: Record<string, string> = {
  verified: '实测兼容',
  optimistic_verified: '乐观兼容',
  validation_candidate: '验证候选，尚未验证',
  candidate_mc_only: '同 MC 验证候选，加载器构建未验证',
  optimistic: '版本范围匹配，尚未验证',
  declared: '清单匹配，尚未验证',
  mc_only: 'MC 匹配，加载器构建未验证',
  loader_only: '仅加载器类型匹配',
  not_verified: '未通过完整验证',
};

/** Use the same ordered candidates as server-side validation, not the inventory's version sort. */
export function BridgeRecommendationList({
  instanceId,
  mcVersion,
}: {
  instanceId: string;
  mcVersion?: string;
}) {
  const [rows, setRows] = useState<Candidate[] | null>(null);
  const [mcPolicy, setMcPolicy] = useState<McVersionPolicyEvaluation | null>(null);
  const [error, setError] = useState('');

  useEffect(() => {
    const c = new AbortController();
    setError('');
    setRows(null);
    setMcPolicy(null);
    async function read() {
      const res = await fetch(
        `/api/instances/${encodeURIComponent(instanceId)}/bridge/recommendations`,
        { signal: c.signal, credentials: 'include' },
      );
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const data = await res.json();
      if (!Array.isArray(data?.artifacts)) throw new Error('推荐列表格式不正确');
      if (!c.signal.aborted) {
        setRows(data.artifacts.slice(0, 2));
        if (data.mc_policy && typeof data.mc_policy === 'object') {
          setMcPolicy(data.mc_policy as McVersionPolicyEvaluation);
        }
      }
    }
    void read().catch((e) => {
      if (!c.signal.aborted) setError(e.message);
    });
    return () => c.abort();
  }, [instanceId]);

  const effectivePolicy = mcPolicy ?? (mcVersion ? evaluateMcVersion(mcVersion) : null);
  const legacyUnsupported = Boolean(effectivePolicy && !effectivePolicy.bridge_supported);

  return (
    <section aria-label="智能推荐" className="space-y-1.5 border border-[#343a30] bg-[#151813] p-2.5 text-xs font-mono-code">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="font-semibold text-[#e2e8dd]">智能推荐 · 前两个候选文件</h3>
        {legacyUnsupported && (
          <span
            className="inline-flex items-center gap-1 border border-[#5a4a1e] bg-[#241f10] px-1.5 py-0.5 text-[10px] text-[#e5c158]"
            title={effectivePolicy?.reason || `低于 ${MIN_SUPPORTED_MC_VERSION}`}
          >
            <AlertTriangle size={10} />
            &lt; {effectivePolicy?.min_supported_version || MIN_SUPPORTED_MC_VERSION} · 仅手动选择
          </span>
        )}
      </div>

      {error ? (
        <p className="text-[#f0b0b0]">推荐暂不可用：{error}。可刷新列表重试。</p>
      ) : !rows ? (
        <p className="text-[#8e9988]">正在读取推荐…</p>
      ) : rows.length ? (
        <ol className="list-decimal space-y-1.5 pl-5">
          {rows.map((r) => {
            const isDirect =
              r.verified === true || r.verification_kind === 'direct' || r.basis === 'verified';
            const isOptimistic =
              !isDirect &&
              (r.optimistic_verified === true ||
                r.verification_kind === 'optimistic' ||
                r.basis === 'optimistic_verified');
            const bounds = r.optimistic_bounds;
            const optimisticTitle = bounds
              ? `由边界 ${bounds.low} ↔ ${bounds.high} 实测乐观推断`
              : '由同系列首尾版本实测乐观推断';

            return (
              <li className="break-all" key={r.artifact_id}>
                <span className="inline-flex flex-wrap items-center gap-1.5">
                  <span className="text-[#e8ece1]">{r.artifact_id}</span>
                  {isDirect ? (
                    <span className="border border-[#2d5a2b] bg-[#142614] px-1.5 py-0.5 text-[10px] text-[#7be068]">
                      ✓ 实测
                    </span>
                  ) : isOptimistic ? (
                    <span
                      className="border border-dashed border-[#2b6a82] bg-[#10232b] px-1.5 py-0.5 text-[10px] text-[#6cdbf0]"
                      title={optimisticTitle}
                    >
                      ≈ 乐观{bounds ? ` (${bounds.low}↔${bounds.high})` : ''}
                    </span>
                  ) : (
                    <span className="border border-[#3b4238] bg-[#171b15] px-1.5 py-0.5 text-[10px] text-[#a4ad9f]">
                      {reason[r.basis ?? ''] ?? '尚未验证'}
                    </span>
                  )}
                </span>
              </li>
            );
          })}
        </ol>
      ) : legacyUnsupported ? (
        <p className="text-[#e5c158]">
          历史版本不支持自动兼容推荐，请直接从下方工件列表手动选择安装。
        </p>
      ) : (
        <p className="text-[#8e9988]">没有适合此实例的候选文件。</p>
      )}
    </section>
  );
}
