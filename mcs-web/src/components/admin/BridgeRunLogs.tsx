import { useLayoutEffect, useRef, useState } from 'react';
import { validationLabel, type Run } from './bridgeValidation';

const stageTime = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' });

export function BridgeRunLogs({ run, live }: { run: Run; live: boolean }) {
  const viewport = useRef<HTMLDivElement>(null);
  const [follow, setFollow] = useState(live);
  const [rawOpen, setRawOpen] = useState(false);
  const stages = run.stage_logs ?? [];
  const legacy = !stages.length && run.log_tail;
  useLayoutEffect(() => {
    if (live && follow && viewport.current) viewport.current.scrollTop = viewport.current.scrollHeight;
  }, [live, follow, run.stage_logs, legacy]);
  return <div>
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h4 className="font-semibold">{legacy ? '日志末尾' : '分阶段日志'}</h4>
      {live && <label className="text-xs"><input type="checkbox" checked={follow} onChange={e => setFollow(e.target.checked)}/> 跟随最新日志</label>}
    </div>
    {legacy || stages.length ? <div ref={viewport} role="region" tabIndex={0} aria-label={`${run.id} 运行日志`}
      className="mt-1 max-h-64 overflow-auto space-y-2 bg-black/30 p-2 text-xs"
      onScroll={e => {
        const el = e.currentTarget;
        if (follow && el.scrollHeight - el.scrollTop - el.clientHeight > 4) setFollow(false);
      }}>
      {legacy ? <pre className="whitespace-pre-wrap break-all">{legacy}</pre> : stages.map(({ phase, lines, started_at_ms }, i) => <section key={`${i}:${phase}`}>
        <h5 className="font-semibold text-[#bdcbb4]">{validationLabel(phase)}
          {started_at_ms != null && <span className="ml-2 font-normal tabular-nums" title="阶段开始时间">{stageTime.format(started_at_ms)}</span>}
        </h5>
        {lines.length ? <pre className="whitespace-pre-wrap break-all">{lines.join('\n')}</pre> : <p>此阶段暂无输出。</p>}
      </section>)}
    </div> : <p className="text-xs">{live ? '正在等待日志输出…' : '此记录没有日志。'}</p>}
    {stages.length > 0 && run.log_tail && <details className="mt-2" onToggle={e => setRawOpen(e.currentTarget.open)}>
      <summary className="cursor-pointer">原始服务端日志（末尾）</summary>
      {rawOpen && <pre tabIndex={0} aria-label={`${run.id} 原始日志末尾`}
        className="mt-1 max-h-64 overflow-auto whitespace-pre-wrap break-all bg-black/30 p-2 text-xs">{run.log_tail}</pre>}
    </details>}
  </div>;
}
