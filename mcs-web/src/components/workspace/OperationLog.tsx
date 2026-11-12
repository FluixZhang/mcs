import React, { useEffect, useRef, useState } from 'react';
import { RefreshCw } from 'lucide-react';

export const OperationLog: React.FC<{ instanceId: string; logId: string; live?: boolean }> = ({ instanceId, logId, live = false }) => {
  const [lines, setLines] = useState<string[]>([]);
  const [error, setError] = useState('');
  const [truncated, setTruncated] = useState(false);
  const [loading, setLoading] = useState(true);
  const [revision, setRevision] = useState(0);
  const [autoFollow, setAutoFollow] = useState(true);
  const end = useRef<HTMLDivElement>(null);
  const following = useRef(true);
  useEffect(() => { following.current = true; setAutoFollow(true); }, [instanceId, logId]);
  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    let missing = false;
    setLines([]); setError(''); setTruncated(false); setLoading(true);
    const load = async () => {
      try {
        const response = await fetch(`/api/instances/${encodeURIComponent(instanceId)}/mod-scans/${encodeURIComponent(logId)}/log?tail=2000`, { credentials: 'same-origin', signal: controller.signal });
        if (response.status === 404) missing = true;
        const body = await response.json();
        if (!response.ok) throw new Error(body.message || '日志读取失败');
        if (!Array.isArray(body.lines)) throw new Error('日志内容格式无法识别，请重试');
        if (!controller.signal.aborted) { setLines(body.lines.map(String)); setTruncated(!!body.truncated); setError(''); }
      } catch (error) {
        if (!controller.signal.aborted) setError(error instanceof Error ? error.message : '日志读取失败');
      } finally {
        if (!controller.signal.aborted) setLoading(false);
        if (live && !missing && !controller.signal.aborted) timer = setTimeout(load, 1000);
      }
    };
    void load();
    return () => { controller.abort(); if (timer) clearTimeout(timer); };
  }, [instanceId, logId, live, revision]);
  useEffect(() => { if (following.current && end.current) end.current.scrollTop = end.current.scrollHeight; }, [lines]);
  return <div className="overflow-hidden border-2 border-black bg-[#0d100c]">
    <div className="flex flex-wrap items-center justify-between gap-3 border-b border-black bg-[#1a1e18] px-3 py-2 text-xs text-[#a5b69c]">
      <span className="truncate">操作日志 {live && <span className="text-[#8ed16c]">· 实时</span>}{truncated && ' · 仅显示最近记录'}</span>
      <div className="flex shrink-0 gap-2"><button type="button" aria-pressed={autoFollow} className="mc-btn mc-btn-gray !px-2 !py-1 !text-[9px]" onClick={() => { following.current = !autoFollow; setAutoFollow(!autoFollow); if (!autoFollow && end.current) end.current.scrollTop = end.current.scrollHeight; }}>{autoFollow ? '自动跟随' : '恢复跟随'}</button><button type="button" className="mc-btn mc-btn-gray !px-2 !py-1" aria-label="刷新操作日志" onClick={() => setRevision(value => value + 1)} title="刷新日志"><RefreshCw size={13} /></button></div>
    </div>
    {error && <div role="alert" className="border-b border-[#684333] bg-[#2b211a] px-3 py-2 text-xs text-[#edb49a]">{error}</div>}
    <div ref={end} className="mc-scrollbar max-h-96 min-h-32 overflow-auto p-3" onScroll={event => { const node = event.currentTarget; following.current = node.scrollHeight - node.scrollTop - node.clientHeight < 60; setAutoFollow(following.current); }}>
      <pre className="whitespace-pre-wrap break-words font-mono-code text-[11px] leading-5 text-[#b6c5ae]">{lines.length ? lines.join('\n') : error ? '' : loading ? '正在读取日志…' : live ? '等待日志…' : '暂无日志内容'}</pre>
    </div>
  </div>;
};
