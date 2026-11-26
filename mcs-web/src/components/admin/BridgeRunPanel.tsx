import { useState } from 'react';
import { CheckCircle2, Clock, MinusCircle, XCircle } from 'lucide-react';
import { useBridgeCancel } from './useBridgeCancel';
import { BridgeRunLogs } from './BridgeRunLogs';
import {
  active,
  formatDurationMs,
  loaderName,
  validationLabel,
  type Capability,
  type Run,
} from './bridgeValidation';

type PanelProps = {
  autoRunIds?: string[];
  parentJobByRunId?: ReadonlyMap<string, string>;
  runs: Run[];
  mcVersion?: string;
  capabilities: Capability[];
};

const isActive = (run: Run) => active(run.status);
const targetLabel = (run: Run) => `MC ${run.mc_version} · ${loaderName(run.loader)} ${run.loader_version}`;
const statusText = (run: Run) => validationLabel(run.status);

function runStatusMeta(st: string): { badge: string; dot: string; pulse: boolean } {
  if (st === 'cancelling') {
    return { badge: 'mc-pill-warning', dot: 'bg-[#e8c252]', pulse: true };
  }
  if (st === 'queued' || st === 'pending') {
    return { badge: 'mc-pill-neutral', dot: 'bg-[#9aa695]', pulse: false };
  }
  if (active(st)) {
    return { badge: 'mc-pill-running', dot: 'bg-[#5fd4f0]', pulse: true };
  }
  if (st === 'passed' || st === 'completed') {
    return { badge: 'mc-pill-success', dot: 'bg-[#7be068]', pulse: false };
  }
  if (st === 'failed') {
    return { badge: 'mc-pill-danger', dot: 'bg-[#ff7373]', pulse: false };
  }
  return { badge: 'mc-pill-warning', dot: 'bg-[#e8c252]', pulse: false };
}

export function RunDetail({
  run,
  capabilities,
  parentJobId,
}: {
  run: Run;
  capabilities: Capability[];
  parentJobId?: string | null;
}) {
  const running = isActive(run);
  const meta = runStatusMeta(run.status);
  const resolvedParentId = run.parent_task_id || parentJobId || null;
  const currentCheck = (cap: Capability) =>
    run.checks.find(c => c.capability === cap.id && c.revision === cap.revision);
  const missing = capabilities.filter(cap => !currentCheck(cap));
  const passed = capabilities.filter(cap => currentCheck(cap)?.status === 'passed').length;
  const failed = run.checks.filter(c => c.status === 'failed').length;
  const skipped = capabilities.filter(cap => currentCheck(cap)?.status === 'skipped').length;

  return (
    <article
      aria-label={`运行 ${run.id}`}
      className="min-w-0 space-y-2.5 border-2 border-black bg-[#151813] p-3 text-xs font-mono-code [overflow-wrap:anywhere]"
    >
      {/* Header matching OperationDetailView */}
      <header className="flex flex-wrap items-center justify-between gap-2 pb-2 border-b border-[#242b20]">
        <div className="flex flex-wrap items-center gap-2 min-w-0">
          <span className={`inline-flex items-center gap-1.5 border px-1.5 py-0.5 text-[11px] ${meta.badge}`}>
            <span className={`w-1.5 h-1.5 ${meta.dot} ${meta.pulse ? 'animate-pulse' : ''}`} />
            {statusText(run)}
          </span>
          <strong className="text-[#e8ece1]">{targetLabel(run)}</strong>
          {run.phase && (
            <span className="border border-[#364030] bg-[#1a1f17] px-1.5 py-0.5 text-[11px] text-[#a4ad9f]">
              {validationLabel(run.phase)}
            </span>
          )}
          {resolvedParentId && (
            <span
              className="mc-pill mc-pill-neutral !py-0 !text-[10px]"
              title={`由自动匹配任务 ${resolvedParentId} 触发`}
            >
              所属任务 {resolvedParentId}
            </span>
          )}
        </div>
        <span className="text-[11px] text-[#717d6b]">{run.id}</span>
      </header>

      {/* Compact Meta Strip */}
      <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-[11px] text-[#a4ad9f]">
        <span className="text-[#dce5d6]">
          JAR: <strong className="text-[#e8ece1]">{run.file}</strong>{' '}
          <span className="text-[#7f8a78]">({run.artifact_id})</span>
        </span>
        {run.elapsed_ms != null && (
          <span className="inline-flex items-center gap-1 tabular-nums">
            <Clock size={11} className="text-[#717d6b]" />
            {formatDurationMs(run.elapsed_ms)}
          </span>
        )}
        {(!running || run.exit_code != null) && (
          <span className="tabular-nums">退出码 {run.exit_code ?? '—'}</span>
        )}
        {run.started_at_ms != null && (
          <span className="text-[#7f8a78] tabular-nums">
            {new Date(run.started_at_ms).toLocaleString('zh-CN', { hour12: false })}
          </span>
        )}
      </div>

      {run.summary && (
        <div className="border-l-2 border-[#38a8c9] bg-[#191e16] px-2.5 py-1.5 text-[#d4dcd0]">
          {run.summary}
        </div>
      )}

      {/* Capability Pill Grid */}
      {(capabilities.length > 0 || run.checks.length > 0) && (
        <div className="space-y-1.5">
          <div className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-[#a4ad9f]">
            <span>
              能力检查：<strong className="text-[#8fdf76]">{passed}</strong>/{capabilities.length} 通过
              {failed > 0 && (
                <>
                  {' '}· <strong className="text-[#ff8585]">{failed}</strong> 失败
                </>
              )}
              {missing.length + skipped > 0 && ` · ${missing.length + skipped} 未检查`}
            </span>
          </div>
          <div className="flex flex-wrap gap-1.5">
            {capabilities.map(cap => {
              const check = currentCheck(cap);
              const st = check?.status ?? 'missing';
              const cls =
                st === 'passed'
                  ? 'border-[#2b5924] bg-[#162613] text-[#8fdf76]'
                  : st === 'failed'
                    ? 'border-[#6b2b2b] bg-[#2a1717] text-[#ff8585]'
                    : 'border-[#2e352a] bg-[#121510] text-[#7f8a78]';
              return (
                <span
                  key={cap.id}
                  title={check ? `${cap.label} (r${cap.revision}): ${validationLabel(check.status)} — ${check.detail}` : `${cap.label} (r${cap.revision}): 未检查`}
                  className={`inline-flex items-center gap-1 border px-1.5 py-0.5 text-[11px] ${cls}`}
                >
                  {st === 'passed' ? (
                    <CheckCircle2 size={10} />
                  ) : st === 'failed' ? (
                    <XCircle size={10} />
                  ) : (
                    <MinusCircle size={10} />
                  )}
                  <span>{cap.label}</span>
                </span>
              );
            })}
          </div>

          <details className="border border-[#242b20] bg-[#111410] px-2.5 py-1.5">
            <summary className="cursor-pointer text-[11px] text-[#a4ad9f] hover:text-white">
              能力检查明细
            </summary>
            <ul className="mt-1.5 space-y-1 border-t border-[#1e241b] pt-1.5 text-[11px]">
              {run.checks.map((c, i) => (
                <li key={i} className={c.status === 'failed' ? 'text-[#ffa99c]' : 'text-[#c7cec2]'}>
                  {capabilities.find(cap => cap.id === c.capability)?.label ?? c.capability}
                  {c.revision !== undefined && `（修订 ${c.revision}）`} · {validationLabel(c.status)}：{c.detail}
                </li>
              ))}
              {missing.map(cap => (
                <li key={cap.id} className="text-[#7f8a78]">
                  {cap.label}（修订 {cap.revision}）· 未检查
                </li>
              ))}
            </ul>
          </details>
        </div>
      )}

      {run.sha256 && (
        <div className="text-[10px] text-[#6f7a68] truncate" title={`SHA-256: ${run.sha256}`}>
          SHA-256: {run.sha256}
        </div>
      )}

      <BridgeRunLogs run={run} live={running} />
    </article>
  );
}

function RunHistory({ runs, capabilities }: { runs: Run[]; capabilities: Capability[] }) {
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const selected = runs.find(run => run.id === selectedId) ?? runs[0];

  if (!selected) {
    return <p className="text-xs font-mono-code text-[#8e9988] py-4 text-center">暂无历史验证记录。</p>;
  }

  return (
    <div className="space-y-3">
      <div
        role="listbox"
        aria-label="历史验证列表"
        className="max-h-44 overflow-y-auto mc-scrollbar divide-y divide-[#242b20] border border-black bg-[#121510]"
      >
        {runs.map(run => {
          const isSelected = run.id === selected.id;
          const meta = runStatusMeta(run.status);
          return (
            <button
              key={run.id}
              type="button"
              role="option"
              aria-selected={isSelected}
              onClick={() => setSelectedId(run.id)}
              className={`ui-choice w-full px-2.5 py-1.5 text-left text-xs font-mono-code flex items-center justify-between gap-2 ${
                isSelected ? 'active' : ''
              }`}
            >
              <div className="flex items-center gap-2 min-w-0">
                <span className={`w-1.5 h-1.5 shrink-0 ${meta.dot}`} />
                <span className="truncate text-[#e8ece1]">{targetLabel(run)}</span>
                <span className="truncate text-[#8e9988]">{run.file}</span>
              </div>
              <div className="flex items-center gap-1.5 shrink-0">
                {run.elapsed_ms != null && (
                  <span className="text-[10px] text-[#717d6b] tabular-nums">
                    {formatDurationMs(run.elapsed_ms)}
                  </span>
                )}
                <span className={`border px-1.5 py-0.2 text-[10px] ${meta.badge}`}>
                  {statusText(run)}
                </span>
              </div>
            </button>
          );
        })}
      </div>
      <RunDetail key={selected.id} run={selected} capabilities={capabilities} />
    </div>
  );
}

export function BridgeRunPanel({ runs, mcVersion, capabilities, autoRunIds = [], parentJobByRunId }: PanelProps) {
  const cancelControl = useBridgeCancel('runs');
  const activeRuns = runs.filter(isActive);
  const scoped = mcVersion && mcVersion !== 'all';
  const history = runs.filter(run => !isActive(run) && (!scoped || run.mc_version === mcVersion));

  return (
    <aside aria-label="Bridge 验证运行" className="min-w-0 space-y-3">
      <section aria-label="活动验证实例" className="border-2 border-black bg-[#1b1f19]">
        <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center justify-between gap-2">
          <h3 className="ui-panel-title">
            活动验证运行
            {activeRuns.length > 0 && (
              <span className="w-2 h-2 bg-[#5fd4f0] animate-pulse inline-block" />
            )}
          </h3>
          <span className="text-xs font-mono-code text-[#8e9988]">{activeRuns.length} 运行中</span>
        </div>
        <div className="p-3 space-y-3">
          {activeRuns.length ? (
            activeRuns.map(run => (
              <div key={run.id} className="space-y-2">
                <RunDetail run={run} capabilities={capabilities} parentJobId={parentJobByRunId?.get(run.id)} />
                {run.status === 'running' && run.phase !== 'publishing' && !autoRunIds.includes(run.id) && (
                  <div className="flex justify-end">{cancelControl.renderButton(run.id)}</div>
                )}
              </div>
            ))
          ) : (
            <p className="text-xs font-mono-code text-[#8e9988] py-2">当前无活动验证运行。</p>
          )}
        </div>
      </section>

      <section aria-label="历史执行" className="border-2 border-black bg-[#1b1f19]">
        <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center justify-between gap-2">
          <h3 className="ui-panel-title">
            历史执行{scoped ? ` · MC ${mcVersion}` : ''}
          </h3>
          <span className="text-xs font-mono-code text-[#8e9988]">{history.length} 条</span>
        </div>
        <div className="p-3">
          <RunHistory key={mcVersion ?? 'all'} runs={history} capabilities={capabilities} />
        </div>
      </section>
      {cancelControl.dialog}
    </aside>
  );
}
