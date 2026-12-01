import { useEffect, useState, type ReactNode } from 'react';
import { ChevronLeft, ChevronRight, Sparkles } from 'lucide-react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import { RunDetail } from './BridgeRunPanel';
import {
  active,
  cancellableMatch,
  cleanupPolicyLabel,
  loaderName,
  readMatchPage,
  validationLabel,
  type Capability,
  type MatchJob,
  type MatchPage,
  type SyncJob,
} from './bridgeValidation';
import { useBridgeCancel } from './useBridgeCancel';

const PAGE_LIMIT = 8;

function statusMeta(status: string): { cls: string; dot: string; pulse: boolean } {
  if (status === 'cancelling') {
    return { cls: 'mc-pill-warning', dot: 'bg-[#e8c252]', pulse: true };
  }
  if (status === 'queued' || status === 'pending') {
    return { cls: 'mc-pill-neutral', dot: 'bg-[#9aa695]', pulse: false };
  }
  if (status === 'waiting_for_sync' || status === 'waiting_for_prerequisite' || active(status)) {
    return { cls: 'mc-pill-running', dot: 'bg-[#5fd4f0]', pulse: true };
  }
  if (status === 'completed' || status === 'passed') {
    return { cls: 'mc-pill-success', dot: 'bg-[#7be068]', pulse: false };
  }
  if (status === 'failed') {
    return { cls: 'mc-pill-danger', dot: 'bg-[#ff7373]', pulse: false };
  }
  return { cls: 'mc-pill-warning', dot: 'bg-[#e8c252]', pulse: false };
}

function jobTitle(job: MatchJob): string {
  if (job.scope === 'all' || (!job.mc_version && !job.loader)) {
    return '全部受支持 MC (≥ 1.20)';
  }
  if (job.scope === 'mc' || (job.mc_version && !job.loader)) {
    return `MC ${job.mc_version} · 全部加载器`;
  }
  return `MC ${job.mc_version ?? '—'} · ${loaderName(job.loader ?? '')} ${job.loader_version ?? '整条线路'}`;
}

export function MatchJobProgress({ job, syncJobs = [] }: { job: MatchJob; syncJobs?: SyncJob[] }) {
  const pct = job.total > 0 ? Math.min(100, Math.round((job.processed / job.total) * 100)) : 0;
  const meta = statusMeta(job.status);
  const ultraOptimisticEnabled = Boolean(
    job.effective_options?.ultra_optimistic_match ?? job.ultra_optimistic_match,
  );
  const optimisticEnabled = job.effective_options?.optimistic_minor_match ?? job.optimistic_minor_match;
  const optimisticCount = job.optimistic_matched ?? 0;
  const cleanup = job.effective_options?.seed_cleanup_policy;
  const prereqIds = Array.from(
    new Set([...(job.depends_on ?? []), ...(job.sync_job_id ? [job.sync_job_id] : [])].filter(Boolean)),
  );
  const currentLine = [
    job.current_mc_version && `MC ${job.current_mc_version}`,
    job.current_loader && loaderName(job.current_loader),
    job.current_target,
  ]
    .filter(Boolean)
    .join(' · ');

  return (
    <div className="min-w-0 flex-1 break-words space-y-1.5 text-xs font-mono-code">
      <div className="flex flex-wrap items-center gap-1.5">
        <span className={`inline-flex items-center gap-1.5 px-1.5 py-0.5 border text-[11px] ${meta.cls}`}>
          <span className={`w-1.5 h-1.5 ${meta.dot} ${meta.pulse ? 'animate-pulse' : ''}`} />
          {validationLabel(job.status)}
        </span>
        <strong className="text-[#e8ece1]">{jobTitle(job)}</strong>
        {ultraOptimisticEnabled ? (
          <span className="inline-flex items-center gap-0.5 border border-dashed border-[#6b5620] bg-[#2a2312] px-1.5 py-0.2 text-[10px] text-[#e5c158]">
            <Sparkles size={10} /> 更乐观匹配
          </span>
        ) : optimisticEnabled ? (
          <span className="inline-flex items-center gap-0.5 border border-dashed border-[#2b6a82] bg-[#10232b] px-1.5 py-0.2 text-[10px] text-[#6cdbf0]">
            <Sparkles size={10} /> 乐观匹配
          </span>
        ) : null}
        {cleanup && (
          <span className="border border-[#2f372a] bg-[#151813] px-1.5 py-0.2 text-[10px] text-[#8e9988]">
            {cleanupPolicyLabel(cleanup)}
          </span>
        )}
        {prereqIds.map(depId => {
          const linkedSync = syncJobs.find(s => s.id === depId);
          const depMeta = linkedSync ? statusMeta(linkedSync.status) : null;
          return (
            <span
              key={depId}
              title={linkedSync ? `前置任务 ${depId} · ${validationLabel(linkedSync.status)}` : `前置任务 ${depId}`}
              className={`mc-pill !py-0 !text-[10px] ${depMeta ? depMeta.cls : 'mc-pill-neutral'}`}
            >
              {depMeta && <span className={`w-1.5 h-1.5 ${depMeta.dot} ${depMeta.pulse ? 'animate-pulse' : ''}`} />}
              <span>前置任务 {depId}</span>
              {linkedSync && <span>· {validationLabel(linkedSync.status)}</span>}
            </span>
          );
        })}
      </div>

      {job.waiting_reason && (job.status === 'waiting_for_sync' || job.status === 'waiting_for_prerequisite') && (
        <div className="text-[11px] text-[#5fd4f0]">{job.waiting_reason}</div>
      )}

      {/* App-consistent progress bar */}
      {job.total > 0 && (
        <div className="flex items-center gap-2 max-w-lg">
          <div className="mc-progress-bar flex-1">
            <div
              className={
                job.status === 'failed'
                  ? 'mc-progress-fill-danger'
                  : job.status === 'stopped' || job.status === 'cancelled' || job.status === 'cancelling'
                    ? 'mc-progress-fill-warning'
                    : active(job.status)
                      ? 'mc-progress-fill-running'
                      : 'mc-progress-fill-success'
              }
              style={{ width: `${pct}%` }}
            />
          </div>
          <span className="text-[11px] text-[#a4ad9f] tabular-nums shrink-0">
            {job.processed}/{job.total} ({pct}%)
          </span>
        </div>
      )}

      {/* Compact Metric Counters */}
      <div className="flex flex-wrap items-center gap-x-3 gap-y-0.5 text-[11px] text-[#a4ad9f] tabular-nums">
        <span>
          实测 <strong className="text-[#7be068]">{job.matched}</strong>
        </span>
        {optimisticCount > 0 && (
          <span>
            乐观 <strong className="text-[#5fd4f0]">{optimisticCount}</strong>
          </span>
        )}
        <span>跳过 {job.skipped}</span>
        {currentLine && <span className="text-[#5fd4f0]">当前：{currentLine}</span>}
        {job.stop_reason && (
          <span className="text-[#e5c158]">
            停止：{validationLabel(job.stop_reason)}
            {job.stopped_version ? ` (${job.stopped_version})` : ''}
          </span>
        )}
      </div>

      {job.stopped_lines && job.stopped_lines.length > 0 && (
        <div className="flex flex-wrap gap-1 pt-0.5">
          {job.stopped_lines.slice(0, 6).map((line, i) => (
            <span
              key={`${line.mc_version}:${line.loader}:${i}`}
              className="border border-[#5a4a20] bg-[#241f10] px-1.5 py-0.2 text-[10px] text-[#e5c158]"
            >
              止于 MC {line.mc_version} {loaderName(line.loader)} {line.loader_version}
            </span>
          ))}
          {job.stopped_lines.length > 6 && (
            <span className="text-[10px] text-[#8e9988]">+{job.stopped_lines.length - 6} 条线路</span>
          )}
        </div>
      )}

      {job.summary && <p className="text-[11px] text-[#c7cec2]">{job.summary}</p>}
    </div>
  );
}

function Attempts({
  job,
  syncJobs,
  capabilities,
  offset,
  setOffset,
  cancelControl,
}: {
  cancelControl: (job: MatchJob) => ReactNode;
  job: MatchJob;
  syncJobs?: SyncJob[];
  capabilities: Capability[];
  offset: number;
  setOffset: (n: number) => void;
}) {
  const [page, setPage] = useState<MatchPage | null>(null);
  const [error, setError] = useState('');
  const [attempt, retry] = useState(0);
  const [runId, selectRun] = useState('');

  useEffect(() => {
    const c = new AbortController();
    let timer: number;
    let reading = false;
    async function load() {
      if (reading || document.hidden) return;
      reading = true;
      let live = active(job.status);
      try {
        const result = await readMatchPage(job.id, offset, PAGE_LIMIT, c.signal);
        if (!c.signal.aborted) {
          setPage(result);
          setError('');
          live = active(result.job.status);
        }
      } catch (e) {
        if (!c.signal.aborted) setError((e as Error).message);
      } finally {
        reading = false;
        if (live && !c.signal.aborted && !document.hidden) timer = window.setTimeout(load, 2000);
      }
    }
    const visibility = () => {
      window.clearTimeout(timer);
      if (!document.hidden) void load();
    };
    void load();
    document.addEventListener('visibilitychange', visibility);
    return () => {
      c.abort();
      window.clearTimeout(timer);
      document.removeEventListener('visibilitychange', visibility);
    };
  }, [job.id, job.status, offset, attempt]);

  const currentJob = page?.job ?? job;
  const selected = page?.runs.find(r => r.id === runId) ?? page?.runs[0];

  return (
    <div className="space-y-3 font-mono-code text-xs">
      <div className="flex flex-wrap items-start justify-between gap-3 border border-black bg-[#151813] p-3">
        <MatchJobProgress job={currentJob} syncJobs={syncJobs} />
        {cancellableMatch(currentJob.status) && cancelControl(currentJob)}
      </div>

      <div className="text-[11px] text-[#717d6b] break-all">任务 ID：{job.id}</div>

      {error && (
        <div role="alert" className="border border-[#6b2b2b] bg-[#2a1717] px-3 py-2 text-[#ff8585] flex items-center justify-between gap-2">
          <span>读取任务详情失败：{error}</span>
          <button type="button" className="mc-btn mc-btn-gray ui-btn ui-btn-sm" onClick={() => retry(n => n + 1)}>
            重试
          </button>
        </div>
      )}
      {!page && !error && <p role="status" className="py-4 text-center text-[#8e9988]">正在读取任务详情…</p>}

      {page && (
        <div className="space-y-3">
          <div className="flex items-center justify-between gap-2">
            <h3 className="ui-panel-title">验证尝试（{page.total_runs}）</h3>
            {(offset > 0 || offset + PAGE_LIMIT < page.total_runs) && (
              <div className="flex items-center gap-1.5 text-xs">
                <button
                  type="button"
                  className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                  disabled={!offset}
                  onClick={() => setOffset(Math.max(0, offset - PAGE_LIMIT))}
                >
                  <ChevronLeft size={12} /> 上一页
                </button>
                <span className="text-[#a4ad9f] tabular-nums">
                  {1 + Math.floor(offset / PAGE_LIMIT)} / {Math.max(1, Math.ceil(page.total_runs / PAGE_LIMIT))}
                </span>
                <button
                  type="button"
                  className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                  disabled={offset + PAGE_LIMIT >= page.total_runs}
                  onClick={() => setOffset(offset + PAGE_LIMIT)}
                >
                  下一页 <ChevronRight size={12} />
                </button>
              </div>
            )}
          </div>

          {selected ? (
            <div className="space-y-2.5">
              <div
                role="listbox"
                aria-label="选择尝试与日志"
                className="max-h-40 overflow-y-auto mc-scrollbar divide-y divide-[#242b20] border border-black bg-[#121510]"
              >
                {page.runs.map(r => {
                  const isSel = r.id === selected.id;
                  const st = statusMeta(r.status);
                  return (
                    <button
                      key={r.id}
                      type="button"
                      role="option"
                      aria-selected={isSel}
                      onClick={() => selectRun(r.id)}
                      className={`ui-choice w-full px-2.5 py-1.5 text-left flex items-center justify-between gap-2 ${
                        isSel ? 'active' : ''
                      }`}
                    >
                      <span className="min-w-0 truncate text-[#e8ece1]">
                        MC {r.mc_version} · {loaderName(r.loader)} {r.loader_version} ·{' '}
                        <span className="text-[#a4ad9f]">{r.file}</span>
                      </span>
                      <span className={`shrink-0 border px-1.5 py-0.2 text-[10px] ${st.cls}`}>
                        {validationLabel(r.status)}
                      </span>
                    </button>
                  );
                })}
              </div>
              <RunDetail key={selected.id} run={selected} capabilities={capabilities} />
            </div>
          ) : (
            <p className="py-4 text-center text-[#8e9988]">暂无验证尝试。</p>
          )}
        </div>
      )}
    </div>
  );
}

export function AutoMatchPanel({
  jobs,
  syncJobs = [],
  capabilities,
}: {
  jobs: MatchJob[];
  syncJobs?: SyncJob[];
  capabilities: Capability[];
}) {
  const [selectedId, setSelectedId] = useState('');
  const [offset, setOffset] = useState(0);
  const cancel = useBridgeCancel('auto-match');
  const renderCancel = (job: MatchJob) => cancellableMatch(job.status) && cancel.renderButton(job.id);
  const selectedJob = jobs.find(j => j.id === selectedId);

  return (
    <section aria-label="自动匹配任务" className="border-2 border-black bg-[#1b1f19]">
      <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center justify-between gap-2">
        <h3 className="ui-panel-title">自动匹配任务</h3>
        <span className="text-xs font-mono-code text-[#8e9988]">{jobs.length} 条</span>
      </div>
      <div className="p-3">
        {jobs.length ? (
          <ul className="max-h-[52vh] overflow-y-auto mc-scrollbar divide-y divide-[#2a3124]">
            {jobs.map(j => (
              <li key={j.id} className="flex flex-wrap items-center justify-between gap-3 py-2.5 first:pt-0 last:pb-0">
                <MatchJobProgress job={j} syncJobs={syncJobs} />
                <div className="flex items-center gap-2 shrink-0">
                  {renderCancel(j)}
                  <button
                    type="button"
                    className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                    aria-label={`查看任务 ${j.id} 的详情与日志`}
                    onClick={() => {
                      setSelectedId(j.id);
                      setOffset(0);
                    }}
                  >
                    详情与日志
                  </button>
                </div>
              </li>
            ))}
          </ul>
        ) : (
          <p className="text-xs font-mono-code text-[#8e9988] py-4 text-center">暂无自动匹配任务。</p>
        )}
      </div>

      {selectedJob && (
        <WorkspaceDialog title="自动匹配任务详情" onClose={() => setSelectedId('')} wide>
          <Attempts
            key={`${selectedJob.id}:${offset}`}
            job={selectedJob}
            syncJobs={syncJobs}
            capabilities={capabilities}
            cancelControl={renderCancel}
            offset={offset}
            setOffset={setOffset}
          />
        </WorkspaceDialog>
      )}
      {cancel.dialog}
    </section>
  );
}
