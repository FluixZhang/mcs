import { useEffect, useMemo, useState } from 'react';
import { CheckCircle2, Sparkles } from 'lucide-react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import {
  loaderName,
  newest,
  newestMc,
  readArtifactTargets,
  targetKey,
  type ArtifactTargetRow,
} from './bridgeValidation';

type FilterKind = 'all' | 'direct' | 'optimistic';

export function ArtifactTargetsDialog({ id, onClose }: { id: string; onClose: () => void }) {
  const [targets, setTargets] = useState<ArtifactTargetRow[] | null>(null);
  const [error, setError] = useState('');
  const [attempt, retry] = useState(0);
  const [filter, setFilter] = useState<FilterKind>('all');

  useEffect(() => {
    const c = new AbortController();
    setError('');
    void readArtifactTargets(id, c.signal)
      .then(rows => {
        if (!c.signal.aborted) {
          setTargets(
            rows.sort(
              (a, b) =>
                newestMc(a.mc_version, b.mc_version) ||
                a.loader.localeCompare(b.loader) ||
                newest(a.loader_version, b.loader_version),
            ),
          );
        }
      })
      .catch(e => {
        if (!c.signal.aborted) setError((e as Error).message);
      });
    return () => c.abort();
  }, [id, attempt]);

  const counts = useMemo(() => {
    const list = targets ?? [];
    const optimistic = list.filter(t => t.verification_kind === 'optimistic').length;
    const direct = list.length - optimistic;
    return { total: list.length, direct, optimistic };
  }, [targets]);

  const visible = useMemo(() => {
    const list = targets ?? [];
    if (filter === 'direct') return list.filter(t => t.verification_kind !== 'optimistic');
    if (filter === 'optimistic') return list.filter(t => t.verification_kind === 'optimistic');
    return list;
  }, [targets, filter]);

  return (
    <WorkspaceDialog title="已验证的兼容目标" onClose={onClose}>
      <div className="space-y-3 font-mono-code text-xs">
        <div className="flex flex-wrap items-center justify-between gap-2 border border-black bg-[#151813] px-3 py-2">
          <span className="break-all font-semibold text-[#e8ece1]">{id}</span>
          {targets && (
            <div className="flex items-center gap-1.5 shrink-0">
              <span className="inline-flex items-center gap-1 border border-[#2d5a2b] bg-[#142614] px-1.5 py-0.5 text-[11px] text-[#7be068]">
                <CheckCircle2 size={11} /> 实测 {counts.direct}
              </span>
              <span className="inline-flex items-center gap-1 border border-dashed border-[#2b6a82] bg-[#10232b] px-1.5 py-0.5 text-[11px] text-[#6cdbf0]">
                <Sparkles size={11} /> 乐观 {counts.optimistic}
              </span>
            </div>
          )}
        </div>

        {targets && counts.total > 0 && (
          <div className="flex flex-wrap items-center gap-1.5">
            {([
              ['all', `全部 (${counts.total})`],
              ['direct', `实测 (${counts.direct})`],
              ['optimistic', `乐观 (${counts.optimistic})`],
            ] as const).map(([key, label]) => (
              <button
                key={key}
                type="button"
                onClick={() => setFilter(key)}
                className={`border px-2 py-0.5 text-[11px] transition-colors ${
                  filter === key
                    ? 'border-[#5fd4f0] bg-[#0f232b] text-[#5fd4f0]'
                    : 'border-black bg-[#151813] text-[#a4ad9f] hover:text-white'
                }`}
              >
                {label}
              </button>
            ))}
          </div>
        )}

        {error ? (
          <div role="alert" className="border border-[#6b2b2b] bg-[#2a1717] px-3 py-2 text-[#ff8585] flex items-center justify-between gap-2">
            <span>读取失败：{error}</span>
            <button type="button" className="mc-btn mc-btn-gray ui-btn ui-btn-sm" onClick={() => retry(n => n + 1)}>
              重试
            </button>
          </div>
        ) : !targets ? (
          <p role="status" className="py-6 text-center text-[#8e9988]">正在读取关联版本…</p>
        ) : visible.length ? (
          <ul className="max-h-[48vh] overflow-y-auto mc-scrollbar divide-y divide-[#242b20] border border-black bg-[#151813]">
            {visible.map(t => {
              const isOptimistic = t.verification_kind === 'optimistic';
              return (
                <li
                  key={targetKey(t)}
                  className="flex flex-wrap items-center justify-between gap-2 px-3 py-2 hover:bg-[#1c2219]"
                >
                  <span className="text-[#e8ece1]">
                    MC {t.mc_version} · {loaderName(t.loader)} {t.loader_version}
                  </span>
                  <div className="flex items-center gap-2 shrink-0">
                    {isOptimistic ? (
                      <>
                        {t.optimistic_bounds && (
                          <span className="text-[11px] text-[#7f9aa6]">
                            {t.optimistic_bounds.low} ↔ {t.optimistic_bounds.high}
                          </span>
                        )}
                        <span
                          title={
                            t.optimistic_bounds
                              ? `由同系列边界 ${t.optimistic_bounds.low} 与 ${t.optimistic_bounds.high} 实测一致推断`
                              : '同系列边界实测一致推断'
                          }
                          className="inline-flex items-center gap-1 border border-dashed border-[#2b6a82] bg-[#10232b] px-1.5 py-0.5 text-[10px] text-[#6cdbf0]"
                        >
                          ≈ 乐观
                        </span>
                      </>
                    ) : (
                      <span className="inline-flex items-center gap-1 border border-[#2d5a2b] bg-[#142614] px-1.5 py-0.5 text-[10px] text-[#7be068]">
                        ✓ 实测
                      </span>
                    )}
                  </div>
                </li>
              );
            })}
          </ul>
        ) : (
          <p className="py-6 text-center text-[#8e9988]">
            {counts.total > 0 ? '当前筛选下无匹配目标。' : '暂无已验证的兼容目标。'}
          </p>
        )}
      </div>
    </WorkspaceDialog>
  );
}
