import { useState } from 'react';
import { useBridgeCancel } from './useBridgeCancel';
import { BridgeRunLogs } from './BridgeRunLogs';
import { active, validationLabel, loaderName, type Capability, type Run } from './bridgeValidation';

type RecordedRun = Run & {
  started_at_ms?: number | null; finished_at_ms?: number | null;
  elapsed_ms?: number | null; exit_code?: number | null; phase?: string | null;
};
type PanelProps = { autoRunIds?: string[]; runs: Run[]; mcVersion: string; capabilities: Capability[] };
const isActive = (run: Run) => active(run.status);
const target = (run: Run) => `MC ${run.mc_version} · ${loaderName(run.loader)} ${run.loader_version}`;
const status = (run: Run) => validationLabel(run.status);

function runBadgeCls(st: string): string {
  if (active(st)) return 'bg-[#183014] text-[#55ff55] border-[#2b5924]';
  if (st === 'passed' || st === 'completed') return 'bg-[#1a2b16] text-[#8fdf76] border-[#356329]';
  if (st === 'failed') return 'bg-[#2a1717] text-[#ff8585] border-[#6b2b2b]';
  return 'bg-[#241f18] text-[#e5c158] border-[#5a4a20]';
}

export function RunDetail({ run, capabilities }: { run: RecordedRun; capabilities: Capability[] }) {
  const running = isActive(run);
  const current = (cap: Capability) => run.checks.find(c => c.capability === cap.id && c.revision === cap.revision);
  const missing = capabilities.filter(cap => !current(cap));
  const passed = capabilities.filter(cap => current(cap)?.status === 'passed').length;
  const failed = run.checks.filter(c => c.status === 'failed').length;
  const skipped = capabilities.filter(cap => current(cap)?.status === 'skipped').length;
  return (
    <article aria-label={`运行 ${run.id}`} className="min-w-0 space-y-2 border-l-2 border-[#4f7f3c] bg-[#151813] p-3 text-xs font-mono-code [overflow-wrap:anywhere]">
      <header className="flex flex-wrap items-center justify-between gap-2">
        <p className="font-semibold text-[#e8ece1]">{target(run)} · {status(run)}</p>
        <span className={`px-1.5 py-0.5 border text-[11px] ${runBadgeCls(run.status)}`}>{status(run)}</span>
      </header>
      <p className="text-[#8e9988]">运行：{run.id}</p>
      <p className="text-[#c7cec2]">Bridge JAR：{run.file}（{run.artifact_id}）</p>
      {run.sha256 && <p className="text-[11px] text-[#7f8a78]">SHA-256：{run.sha256}</p>}
      {run.phase && <p className="text-[#a4ad9f]">阶段：{validationLabel(run.phase)}</p>}
      {run.summary && <p className="text-[#d4dcd0]">摘要：{run.summary}</p>}
      <div className="flex flex-wrap gap-x-3 gap-y-1 text-[11px] text-[#8e9988]">
        {run.started_at_ms != null && <span>开始：{new Date(run.started_at_ms).toLocaleString()}</span>}
        {run.finished_at_ms != null && <span>结束：{new Date(run.finished_at_ms).toLocaleString()}</span>}
        {run.elapsed_ms != null && <span>耗时：{run.elapsed_ms} ms</span>}
        {(!running || run.exit_code != null) && <span>退出码：{run.exit_code ?? '未记录'}</span>}
      </div>
      <p className="text-[#c7cec2]">
        能力目录：<span className="text-[#8fdf76]">{passed}</span> / {capabilities.length} 项通过 ·{' '}
        <span className={failed > 0 ? 'text-[#ff8585]' : ''}>{failed}</span> 项失败 · {missing.length + skipped} 项未检查
      </p>
      <details className="border border-[#2a3124] bg-[#111410] p-2">
        <summary className="cursor-pointer text-[#e5c158]">能力检查明细</summary>
        <ul className="my-1.5 list-disc pl-5 space-y-0.5">
          {run.checks.map((c, i) => (
            <li key={i} className={c.status === 'failed' ? 'text-[#ffa99c]' : 'text-[#c7cec2]'}>
              {capabilities.find(cap => cap.id === c.capability)?.label ?? c.capability}
              {c.revision !== undefined && `（修订 ${c.revision}）`} · {validationLabel(c.status)}：{c.detail}
            </li>
          ))}
          {missing.map(cap => <li key={cap.id} className="text-[#7f8a78]">{cap.label}（修订 {cap.revision}）· 未检查</li>)}
        </ul>
        {!run.checks.length && !missing.length && <p className="text-[#7f8a78]">暂无能力检查记录。</p>}
      </details>
      <BridgeRunLogs run={run} live={running} />
    </article>
  );
}

function RunHistory({ runs, capabilities }: Pick<PanelProps, 'runs' | 'capabilities'>) {
  const [id, setId] = useState<string | null>(null);
  const selected = runs.find(run => run.id === id) ?? runs[0];
  if (id !== null && selected?.id !== id) setId(null);
  if (!selected) return <p className="text-xs font-mono-code text-[#8e9988]">此 MC 版本暂无历史执行。</p>;
  return (
    <div className="space-y-2.5">
      <label className="block text-xs font-mono-code text-[#a4ad9f] space-y-1">
        <span>选择历史执行（{runs.length}）</span>
        <select className="mc-select block w-full min-w-0 !py-1" value={selected.id} onChange={e => setId(e.target.value)}>
          {runs.map(run => <option key={run.id} value={run.id}>{status(run)} · {target(run)} · {run.file} · {run.id}</option>)}
        </select>
      </label>
      <RunDetail key={selected.id} run={selected} capabilities={capabilities} />
    </div>
  );
}

export function BridgeRunPanel({ runs, mcVersion, capabilities, autoRunIds = [] }: PanelProps) {
  const cancelControl = useBridgeCancel('runs');
  const activeRuns = runs.filter(isActive);
  const history = runs.filter(run => !isActive(run) && run.mc_version === mcVersion);
  return (
    <aside aria-label="Bridge 验证运行" className="min-w-0 space-y-4">
      <section aria-label="活动验证实例" className="border-2 border-black bg-[#1b1f19]">
        <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black">
          <h3 className="ui-panel-title">活动验证实例 · 全部 MC 版本（{activeRuns.length}）</h3>
        </div>
        <div className="p-3 space-y-3">
          {activeRuns.length ? activeRuns.map(run => (
            <div key={run.id} className="space-y-2">
              <RunDetail run={run} capabilities={capabilities} />
              {run.status === 'running' && run.phase !== 'publishing' && !autoRunIds.includes(run.id) && cancelControl(run.id)}
            </div>
          )) : <p className="text-xs font-mono-code text-[#8e9988]">当前没有活动验证实例。</p>}
        </div>
      </section>
      <section aria-label="历史执行" className="border-2 border-black bg-[#1b1f19]">
        <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black">
          <h3 className="ui-panel-title">历史执行 · {mcVersion ? `MC ${mcVersion}` : '未选择 MC 版本'}</h3>
        </div>
        <div className="p-3">
          {mcVersion ? <RunHistory key={mcVersion} runs={history} capabilities={capabilities} /> : <p className="text-xs font-mono-code text-[#8e9988]">选择 MC 版本以查看历史执行。</p>}
        </div>
      </section>
    </aside>
  );
}
