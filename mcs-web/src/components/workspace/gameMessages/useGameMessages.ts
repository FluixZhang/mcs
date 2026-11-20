import { useCallback, useLayoutEffect, useRef, useState } from 'react';
import { messageEndpoint, messageRequest, messageRows, mergeMessageRows, parseMessageSnapshot, type MessageRow, type MessageStatus } from './messageApi';

export const HISTORY_BATCH_LIMIT = 5;
export function useGameMessages(instanceId: string, selectedRun: string | null | undefined, revision: number, archiveSize?: number) {
  const [rows, setRows] = useState<MessageRow[]>([]);
  const [status, setStatus] = useState<MessageStatus | null>(null);
  const [runId, setRunId] = useState<string | null>(null);
  const [nextAfter, setNextAfter] = useState(0);
  const [hasMore, setHasMore] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [connection, setConnection] = useState('连接中');
  const [batchDropped, setBatchDropped] = useState(0);
  const loadMoreRef = useRef<() => void>(() => {});
  const loadMore = useCallback(() => loadMoreRef.current(), []);

  // Teardown and reset before painting a different run/mode: its rows, cursor
  // and send capability must never be presented under the new selection.
  useLayoutEffect(() => {
    setRows([]); setStatus(null); setRunId(null); setNextAfter(0); setHasMore(false);
    setError(''); setLoading(selectedRun !== undefined); setBatchDropped(0);
    setConnection(selectedRun === null ? '连接中' : '历史记录');
    loadMoreRef.current = () => {};
    // undefined waits for the archive index; only null means live transport.
    if (selectedRun === undefined) return;
    const controller = new AbortController();
    let disposed = false;
    let socket: WebSocket | null = null;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let poll: ReturnType<typeof setTimeout> | undefined;
    let cursor = 0;
    let more = false;
    let knownRun: string | null | undefined;
    let attempts = 0;
    let reading = false;
    let streamVersion = 0;
    const base = messageEndpoint(instanceId);
    const query = () => {
      const params = new URLSearchParams({ after: String(cursor), limit: String(selectedRun === null ? 100 : HISTORY_BATCH_LIMIT) });
      if (selectedRun !== null) params.set('run_id', selectedRun);
      return params;
    };

    const apply = (raw: unknown) => {
      const snapshot = parseMessageSnapshot(raw, instanceId, selectedRun);
      if (disposed) return;
      const changed = knownRun !== snapshot.run_id;
      knownRun = snapshot.run_id;
      const previousCursor = cursor;
      cursor = snapshot.next_after;
      // Live transport can replay batches; archive continuation is strictly after its cursor.
      const batches = selectedRun === null ? snapshot.batches : snapshot.batches.filter(batch => batch.sequence > previousCursor);
      const incoming = messageRows(batches);
      if (incoming.length || changed || selectedRun !== null) setRows(previous => selectedRun !== null ? [...(changed ? [] : previous), ...incoming] : mergeMessageRows(changed ? [] : previous, incoming));
      setStatus(snapshot.status); setRunId(snapshot.run_id); setNextAfter(cursor);
      more = snapshot.batches.length === HISTORY_BATCH_LIMIT && cursor > previousCursor;
      setHasMore(more);
      if (selectedRun !== null) setBatchDropped(previous => (changed ? 0 : previous) + batches.reduce((sum, batch) => sum + batch.dropped, 0));
      setError(''); setLoading(false);
    };
    const read = async () => {
      if (reading || disposed) return;
      reading = true;
      if (selectedRun !== null) setLoading(true);
      const version = streamVersion;
      try {
        let raw = await messageRequest<unknown>(`${base}?${query()}`, { signal: controller.signal });
        if (disposed || version !== streamVersion) return;
        const parsed = parseMessageSnapshot(raw, instanceId, selectedRun);
        if (selectedRun === null && knownRun !== undefined && knownRun !== parsed.run_id && cursor > 0) {
          cursor = 0;
          raw = await messageRequest<unknown>(`${base}?${query()}`, { signal: controller.signal });
        }
        if (disposed || version !== streamVersion) return;
        apply(raw);
      } catch (reason) {
        if (!disposed && version === streamVersion) { setError(reason instanceof Error ? reason.message : '游戏消息加载失败。'); setLoading(false); }
      } finally { reading = false; }
    };
    loadMoreRef.current = () => { if (selectedRun !== null && more) void read(); };
    const schedulePoll = () => {
      if (disposed || selectedRun !== null || poll !== undefined) return;
      poll = setTimeout(async () => {
        poll = undefined;
        await read();
        if (!disposed && socket?.readyState !== WebSocket.OPEN) schedulePoll();
      }, 2000);
    };
    const connect = () => {
      if (disposed || selectedRun !== null) return;
      const url = new URL(`${base}/ws?${query()}`, window.location.href);
      url.protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      const reconnect = () => {
        if (disposed) return;
        setConnection('连接中断，正在重连 / 轮询');
        schedulePoll();
        retry = setTimeout(connect, Math.min(30000, 1000 * 2 ** Math.min(attempts++, 5)));
      };
      try { socket = new WebSocket(url); }
      catch { reconnect(); return; }
      const activeSocket = socket;
      activeSocket.onmessage = event => {
        if (disposed) return;
        try {
          const raw = JSON.parse(String(event.data));
          if (raw?.type === 'error') throw new Error('实时消息暂不可用，正在重试。');
          const parsed = parseMessageSnapshot(raw, instanceId, selectedRun);
          streamVersion += 1;
          if (knownRun !== undefined && knownRun !== parsed.run_id && cursor > 0) {
            // A reconnect may arrive after a restart; never carry an old run's cursor into the new run.
            cursor = 0; knownRun = parsed.run_id; setRows([]);
            activeSocket.close();
            return;
          }
          apply(raw);
          attempts = 0;
          setConnection('实时连接');
          if (poll !== undefined) { clearTimeout(poll); poll = undefined; }
        } catch (reason) {
          setError(reason instanceof Error ? reason.message : '实时消息格式错误。');
          activeSocket.close();
        }
      };
      activeSocket.onerror = () => activeSocket.close();
      activeSocket.onclose = reconnect;
    };
    void read().then(() => { if (!disposed && selectedRun === null) connect(); });
    return () => {
      disposed = true;
      loadMoreRef.current = () => {};
      controller.abort();
      if (retry !== undefined) clearTimeout(retry);
      if (poll !== undefined) clearTimeout(poll);
      if (socket) { socket.onmessage = null; socket.onclose = null; socket.onerror = null; socket.close(); }
    };
  }, [instanceId, selectedRun, revision, archiveSize]);
  return { rows, status, runId, nextAfter, hasMore, loading, error, connection, batchDropped, loadMore };
}
