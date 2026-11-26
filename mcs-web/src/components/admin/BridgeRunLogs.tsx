import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Check, Copy, Terminal } from 'lucide-react';
import { LogFullscreen } from '../workspace/LogFullscreen';
import { validationLabel, type Run } from './bridgeValidation';

const stageTime = new Intl.DateTimeFormat('zh-CN', {
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hourCycle: 'h23',
});

type LogLevel = 'ERROR' | 'WARN' | 'INFO';

function inferLevel(line: string): LogLevel {
  const upper = line.toUpperCase();
  if (/\b(FATAL|ERROR|SEVERE|EXCEPTION)\b/.test(upper)) return 'ERROR';
  if (/\b(WARN|WARNING)\b/.test(upper)) return 'WARN';
  return 'INFO';
}

const LEVEL_CLS: Record<LogLevel, string> = {
  ERROR: 'text-[#ff6b6b] font-semibold',
  WARN: 'text-[#e5c158]',
  INFO: 'text-[#b9c2b4]',
};

function selectingInside(node: HTMLElement | null): boolean {
  const sel = window.getSelection();
  return Boolean(
    node &&
    sel &&
    !sel.isCollapsed &&
    (node.contains(sel.anchorNode) || node.contains(sel.focusNode)),
  );
}

export function BridgeRunLogs({ run, live }: { run: Run; live: boolean }) {
  const containerRef = useRef<HTMLDivElement>(null);
  const viewportRef = useRef<HTMLDivElement>(null);
  const [follow, setFollow] = useState(live);
  const [activeTab, setActiveTab] = useState<string>('all');
  const [copied, setCopied] = useState(false);

  const stages = run.stage_logs ?? [];
  const hasStages = stages.length > 0;
  const legacyTail = !hasStages && Boolean(run.log_tail);
  const showRawOption = hasStages && Boolean(run.log_tail);

  // Reset tab if selected phase no longer exists
  const resolvedTab = useMemo(() => {
    if (activeTab === 'raw' && showRawOption) return 'raw';
    if (activeTab === 'all') return 'all';
    const idx = Number(activeTab);
    if (Number.isInteger(idx) && idx >= 0 && idx < stages.length) return activeTab;
    return 'all';
  }, [activeTab, showRawOption, stages.length]);

  const copyText = useMemo(() => {
    if (legacyTail || resolvedTab === 'raw') return run.log_tail ?? '';
    if (resolvedTab !== 'all') {
      const stage = stages[Number(resolvedTab)];
      return stage ? stage.lines.join('\n') : '';
    }
    const stageText = stages
      .map(s => `=== ${validationLabel(s.phase)}${s.started_at_ms != null ? ` (${stageTime.format(s.started_at_ms)})` : ''} ===\n${s.lines.join('\n')}`)
      .join('\n\n');
    return run.log_tail
      ? `${stageText}\n\n=== 服务端日志 ===\n${run.log_tail}`
      : stageText;
  }, [legacyTail, resolvedTab, run.log_tail, stages]);

  useLayoutEffect(() => {
    if (live && follow && viewportRef.current && !selectingInside(viewportRef.current)) {
      viewportRef.current.scrollTop = viewportRef.current.scrollHeight;
    }
  }, [live, follow, run.stage_logs, run.log_tail, resolvedTab]);

  const handleCopy = async () => {
    if (!copyText) return;
    try {
      await navigator.clipboard.writeText(copyText);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1800);
    } catch {
      // ignore clipboard refusal
    }
  };

  const renderLines = (lines: string[]) => (
    <div className="space-y-0.5">
      {lines.map((line, idx) => (
        <div key={idx} className="flex items-start gap-2 hover:bg-[#151913] px-1">
          <span className="text-[#4a5245] shrink-0 select-none tabular-nums w-7 text-right">
            {idx + 1}
          </span>
          <span className={`whitespace-pre-wrap break-all ${LEVEL_CLS[inferLevel(line)]}`}>
            {line}
          </span>
        </div>
      ))}
    </div>
  );

  return (
    <div
      ref={containerRef}
      className="mc-operation-log flex flex-col overflow-hidden border-2 border-black bg-[#0c0e0b]"
    >
      {/* Toolbar matching OperationLog.tsx */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-black bg-[#1a1e18] px-2.5 py-1.5 text-xs font-mono-code text-[#a5b69c]">
        <div className="flex items-center gap-2 min-w-0">
          <Terminal size={13} className="shrink-0 text-[#5fd4f0]" />
          <span className="truncate font-semibold text-[#d7dfd1]">
            {legacyTail ? '服务端日志末尾' : '验证日志'}
          </span>
          {live && (
            <span className="mc-pill mc-pill-running !py-0 !text-[10px]">
              <span className="w-1.5 h-1.5 bg-[#5fd4f0] animate-pulse" />
              实时
            </span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          <button
            type="button"
            disabled={!copyText}
            onClick={() => void handleCopy()}
            title={!copyText ? '暂无可复制的日志内容' : '复制日志'}
            className="mc-btn mc-btn-gray !px-2 !py-1 !text-[10px] flex items-center gap-1 disabled:opacity-40"
          >
            {copied ? <Check size={11} className="text-[#7be068]" /> : <Copy size={11} />}
            <span>{copied ? '已复制' : '复制'}</span>
          </button>
          {live && (
            <button
              type="button"
              aria-pressed={follow}
              title={follow ? '点击暂停自动滚动' : '恢复自动滚动到最新日志'}
              onClick={() => {
                const next = !follow;
                setFollow(next);
                if (next && viewportRef.current) {
                  viewportRef.current.scrollTop = viewportRef.current.scrollHeight;
                }
              }}
              className={`mc-btn !px-2 !py-1 !text-[10px] ${follow ? 'mc-btn-toggle-active' : 'mc-btn-gray'}`}
            >
              {follow ? '自动跟随' : '恢复跟随'}
            </button>
          )}
          <LogFullscreen target={containerRef} />
        </div>
      </div>

      {/* Phase & Raw Filter Bar */}
      {(hasStages || showRawOption) && (
        <div
          role="tablist"
          aria-label="日志阶段筛选"
          className="flex items-center gap-1 overflow-x-auto border-b border-[#22281f] bg-[#141711] px-2 py-1 text-[11px] font-mono-code mc-scrollbar"
        >
          <button
            type="button"
            role="tab"
            aria-selected={resolvedTab === 'all'}
            onClick={() => setActiveTab('all')}
            className={`shrink-0 border px-2 py-0.5 transition-colors ${
              resolvedTab === 'all'
                ? 'border-[#5fd4f0] bg-[#0f232b] text-[#5fd4f0]'
                : 'border-[#262d22] bg-[#11140f] text-[#9aa694] hover:text-white'
            }`}
          >
            全部阶段 ({stages.length})
          </button>
          {showRawOption && (
            <button
              type="button"
              role="tab"
              aria-selected={resolvedTab === 'raw'}
              onClick={() => setActiveTab('raw')}
              className={`shrink-0 border px-2 py-0.5 transition-colors ${
                resolvedTab === 'raw'
                  ? 'border-[#e5c158] bg-[#2a2312] text-[#e5c158]'
                  : run.status === 'failed'
                    ? 'border-[#6b2b2b] bg-[#241414] text-[#ff8585] hover:text-white'
                    : 'border-[#3a4234] bg-[#171c15] text-[#d0dacb] hover:text-white'
              }`}
            >
              原始服务端日志
            </button>
          )}
          {stages.map((s, idx) => {
            const key = String(idx);
            const active = resolvedTab === key;
            return (
              <button
                key={`${idx}:${s.phase}`}
                type="button"
                role="tab"
                aria-selected={active}
                onClick={() => setActiveTab(key)}
                className={`shrink-0 border px-2 py-0.5 transition-colors ${
                  active
                    ? 'border-[#5fd4f0] bg-[#0f232b] text-[#5fd4f0]'
                    : 'border-[#262d22] bg-[#11140f] text-[#9aa694] hover:text-white'
                }`}
              >
                {validationLabel(s.phase)}
                {s.started_at_ms != null && (
                  <span className="ml-1 text-[10px] text-[#717d6b] tabular-nums">
                    {stageTime.format(s.started_at_ms)}
                  </span>
                )}
              </button>
            );
          })}
        </div>
      )}

      {/* Viewport */}
      {legacyTail || hasStages ? (
        <div
          ref={viewportRef}
          role="region"
          tabIndex={0}
          aria-label={`${run.id} 运行日志`}
          className="mc-log-output mc-scrollbar max-h-72 min-h-32 overflow-auto p-2.5 font-mono-code text-[11px] leading-5 select-text"
          onScroll={e => {
            const el = e.currentTarget;
            if (follow && el.scrollHeight - el.scrollTop - el.clientHeight > 8) {
              setFollow(false);
            }
          }}
        >
          {legacyTail || resolvedTab === 'raw' ? (
            renderLines((run.log_tail ?? '').split('\n'))
          ) : resolvedTab !== 'all' ? (
            (() => {
              const stage = stages[Number(resolvedTab)];
              if (!stage) return null;
              return stage.lines.length ? (
                renderLines(stage.lines)
              ) : (
                <p className="text-[#5f6958] italic px-1">此阶段暂无输出。</p>
              );
            })()
          ) : (
            <div className="space-y-3">
              {stages.map((s, idx) => (
                <section key={`${idx}:${s.phase}`}>
                  <h5 className="mb-1 flex items-center gap-2 border-b border-[#1e241b] pb-0.5 text-[11px] font-semibold text-[#5fd4f0]">
                    <span>{validationLabel(s.phase)}</span>
                    {s.started_at_ms != null && (
                      <span className="text-[10px] font-normal text-[#717d6b] tabular-nums" title="阶段开始时间">
                        {stageTime.format(s.started_at_ms)}
                      </span>
                    )}
                  </h5>
                  {s.lines.length ? (
                    renderLines(s.lines)
                  ) : (
                    <p className="text-[#5f6958] italic px-1">此阶段暂无输出。</p>
                  )}
                </section>
              ))}
              {run.log_tail && (
                <section>
                  <h5 className="mb-1 flex items-center gap-2 border-b border-[#2a2518] pb-0.5 text-[11px] font-semibold text-[#e5c158]">
                    <span>服务端进程日志</span>
                  </h5>
                  {renderLines(run.log_tail.split('\n'))}
                </section>
              )}
            </div>
          )}
        </div>
      ) : (
        <div className="px-3 py-6 text-center font-mono-code text-xs italic text-[#5f6958]">
          {live ? '正在等待日志输出…' : '暂无日志记录'}
        </div>
      )}
    </div>
  );
}
