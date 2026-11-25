import { useEffect, useState } from 'react';

type Candidate = { artifact_id: string; verified: boolean; basis?: string };
const reason: Record<string,string> = { validation_candidate: '验证候选，尚未验证', candidate_mc_only: '同 MC 验证候选，加载器构建未验证', optimistic: '版本范围匹配，可安装；此组合尚未验证', declared: '清单匹配，尚未验证', mc_only: 'MC 匹配，加载器构建未验证', loader_only: '仅加载器类型匹配', not_verified: '未通过完整验证' };

/** Use the same ordered candidates as server-side validation, not the inventory's version sort. */
export function BridgeRecommendationList({ instanceId }: { instanceId: string }) {
  const [rows, setRows] = useState<Candidate[] | null>(null);
  const [error, setError] = useState('');
  useEffect(() => {
    const c = new AbortController(); setError(''); setRows(null);
    async function read() {
      const res = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/bridge/recommendations`, { signal: c.signal, credentials: 'include' });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const data = await res.json();
      if (!Array.isArray(data?.artifacts)) throw new Error('推荐列表格式不正确');
      if (!c.signal.aborted) setRows(data.artifacts.slice(0, 2));
    }
    void read().catch(e => { if (!c.signal.aborted) setError(e.message); });
    return () => c.abort();
  }, [instanceId]);
  return <section aria-label="智能推荐" className="space-y-1 border border-[#343a30] p-2 text-xs">
    <h3 className="font-semibold">智能推荐 · 前两个候选文件</h3>
    {error ? <p>推荐暂不可用：{error}。可刷新列表重试。</p> : !rows ? <p>正在读取推荐…</p> : rows.length
      ? <ol className="list-decimal pl-5">{rows.map(r => <li className="break-all" key={r.artifact_id}>{r.artifact_id} · {r.verified ? '已验证' : reason[r.basis ?? ''] ?? '尚未验证'}</li>)}</ol>
      : <p>没有适合此实例的候选文件。</p>}
  </section>;
}
