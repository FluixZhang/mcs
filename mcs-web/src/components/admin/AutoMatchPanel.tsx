import { useEffect, useState, type ReactNode } from 'react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import { RunDetail } from './BridgeRunPanel';
import { active, cancellableMatch, loaderName, validationLabel, readMatchPage, type Capability, type MatchJob, type MatchPage } from './bridgeValidation';
import { useBridgeCancel } from './useBridgeCancel';

const limit = 8;

function statusBadgeCls(status: string): string {
  if (active(status)) return 'bg-[#183014] text-[#55ff55] border-[#2b5924]';
  if (status === 'completed' || status === 'passed') return 'bg-[#1a2b16] text-[#8fdf76] border-[#356329]';
  if (status === 'failed') return 'bg-[#2a1717] text-[#ff8585] border-[#6b2b2b]';
  return 'bg-[#241f18] text-[#e5c158] border-[#5a4a20]';
}

function Progress({ job }: { job: MatchJob }) {
  const pct = job.total > 0 ? Math.min(100, Math.round((job.processed / job.total) * 100)) : 0;
  return (
    <div className="min-w-0 flex-1 break-words space-y-1 text-xs font-mono-code">
      <div className="flex flex-wrap items-center gap-2">
        <strong className="text-[#e8ece1]">
          MC {job.mc_version} · {loaderName(job.loader)} {job.loader_version ?? '整个目录'}
        </strong>
        <span className={`px-1.5 py-0.5 border text-[11px] ${statusBadgeCls(job.status)}`}>
          · {validationLabel(job.status)}
        </span>
      </div>
      {job.total > 0 && (
        <div className="h-1.5 max-w-md bg-[#0e100d] border border-black overflow-hidden">
          <div className="h-full bg-[#55ff55] transition-all" style={{ width: `${pct}%` }} />
        </div>
      )}
      <p className="text-[#a4ad9f]">
        已处理 {job.processed} / {job.total} · 已匹配 <span className="text-[#8fdf76]">{job.matched}</span> · 已跳过 {job.skipped}
      </p>
      {!job.loader_version && job.stop_on_unmatched != null && (
        <p className="text-[#8e9988]">遇到未匹配版本：{job.stop_on_unmatched ? '停止匹配' : '继续匹配'}</p>
      )}
      {job.stop_reason && <p className="text-[#e5c158]">停止原因：{validationLabel(job.stop_reason)}</p>}
      {job.stopped_version && <p className="text-[#e5c158]">停止版本：{job.stopped_version}</p>}
      {job.current_target && <p className="text-[#8fdf76]">当前版本：{job.current_target}</p>}
      {job.summary && <p className="text-[#c7cec2]">{job.summary}</p>}
    </div>
  );
}

function Attempts({ job, capabilities, offset, setOffset, cancelControl }: { cancelControl: (job: MatchJob) => ReactNode; job: MatchJob; capabilities: Capability[]; offset: number; setOffset: (n: number) => void }) {
  const [page, setPage] = useState<MatchPage | null>(null);
  const [error, setError] = useState('');
  const [attempt, retry] = useState(0);
  const [runId, selectRun] = useState('');
  useEffect(() => {
    const c = new AbortController(); let timer: number, reading = false;
    async function load() {
      if (reading || document.hidden) return;
      reading = true;
      let live = active(job.status);
      try {
        const result = await readMatchPage(job.id, offset, limit, c.signal);
        if (!c.signal.aborted) { setPage(result); setError(''); live = active(result.job.status); }
      } catch (e) { if (!c.signal.aborted) setError((e as Error).message); }
      finally { reading = false; if (live && !c.signal.aborted && !document.hidden) timer = window.setTimeout(load, 2000); }
    }
    const visibility = () => { window.clearTimeout(timer); if (!document.hidden) void load(); };
    void load(); document.addEventListener('visibilitychange', visibility);
    return () => { c.abort(); window.clearTimeout(timer); document.removeEventListener('visibilitychange', visibility); };
  }, [job.id, job.status, offset, attempt]);
  const selected = page?.runs.find(r => r.id === runId) ?? page?.runs[0];
  return (
    <div className="space-y-3">
      <Progress job={page?.job ?? job} />
      {cancellableMatch(job.status) && cancelControl(page?.job ?? job)}
      <p className="break-all text-xs font-mono-code text-[#8e9988]">任务：{job.id}</p>
      {error && <p role="alert">读取任务详情失败：{error} <button className="ui-btn" onClick={() => retry(n => n + 1)}>重试</button></p>}
      {!page && !error && <p role="status">正在读取任务详情…</p>}
      {page && (
        <>
          <h3 className="ui-panel-title">验证尝试（{page.total_runs}）</h3>
          {selected ? (
            <>
              <label className="block text-xs font-mono-code text-[#a4ad9f] space-y-1">
                <span>选择尝试与日志</span>
                <select className="mc-select block w-full min-w-0 !py-1" value={selected.id} onChange={e => selectRun(e.target.value)}>
                  {page.runs.map(r => <option key={r.id} value={r.id}>{r.loader_version} · {r.file} · {validationLabel(r.status)} · {r.id}</option>)}
                </select>
              </label>
              <RunDetail key={selected.id} run={selected} capabilities={capabilities} />
            </>
          ) : <p className="text-xs font-mono-code text-[#8e9988]">暂无验证尝试。</p>}
          {(offset > 0 || offset + limit < page.total_runs) && (
            <div className="flex items-center gap-2 text-xs font-mono-code">
              <button className="ui-btn" disabled={!offset} onClick={() => setOffset(offset - limit)}>上一页</button>
              <span>第 {1 + Math.floor(offset / limit)} 页</span>
              <button className="ui-btn" disabled={offset + limit >= page.total_runs} onClick={() => setOffset(offset + limit)}>下一页</button>
            </div>
          )}
        </>
      )}
    </div>
  );
}

export function AutoMatchPanel({ jobs, capabilities }: { jobs: MatchJob[]; capabilities: Capability[] }) {
  const [id, select] = useState('');
  const [offset, setOffset] = useState(0);
  const control = useBridgeCancel('auto-match');
  const cancelControl = (job: MatchJob) => cancellableMatch(job.status) && control(job.id);
  const job = jobs.find(j => j.id === id);
  return (
    <section aria-label="自动匹配任务" className="border-2 border-black bg-[#1b1f19]">
      <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center justify-between">
        <h3 className="ui-panel-title">自动匹配任务 · 全部 MC 版本</h3>
        <span className="text-xs font-mono-code text-[#8e9988]">{jobs.length} 条任务</span>
      </div>
      <div className="p-3">
        {jobs.length ? (
          <ul className="max-h-64 overflow-y-auto mc-scrollbar divide-y divide-[#2a3124]">
            {jobs.map(j => (
              <li key={j.id} className="flex flex-wrap items-center justify-between gap-3 py-2.5 first:pt-0 last:pb-0">
                <Progress job={j} />
                <div className="flex items-center gap-2 shrink-0">
                  {cancelControl(j)}
                  <button
                    className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                    aria-label={`查看任务 ${j.id} 的详情与日志`}
                    onClick={() => { select(j.id); setOffset(0); }}
                  >
                    详情与日志
                  </button>
                </div>
              </li>
            ))}
          </ul>
        ) : (
          <p className="text-xs font-mono-code text-[#8e9988]">暂无自动匹配任务。</p>
        )}
      </div>
      {job && (
        <WorkspaceDialog title="自动匹配任务详情" onClose={() => select('')} wide>
          <Attempts key={`${job.id}:${offset}`} job={job} capabilities={capabilities} cancelControl={cancelControl} offset={offset} setOffset={setOffset} />
        </WorkspaceDialog>
      )}
    </section>
  );
}
