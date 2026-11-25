import { useCallback, useEffect, useRef } from 'react';
import type { ActivitySummary, Operation } from './operationsTypes';

export interface WorkspaceSnapshot {
  instances: unknown[];
  selected_instance_id: string | null;
  global_activity: ActivitySummary;
  instance_activity: ActivitySummary | null;
  recent_operations: Operation[];
  lifecycle_operation: Operation | null;
}

function valid(data: WorkspaceSnapshot): boolean {
  return !!data && Array.isArray(data.instances) && Array.isArray(data.recent_operations) &&
    (data.selected_instance_id === null || typeof data.selected_instance_id === 'string') &&
    !!data.global_activity && 'instance_activity' in data && 'lifecycle_operation' in data;
}

/** A subscription owns its requests, timers and socket. A WS frame supersedes any pending GET. */
export function useWorkspaceStream(id: string, receive: (data: WorkspaceSnapshot, requested: string) => void,
  unavailable: () => void, signedOut: () => void) {
  const refresh = useRef<() => Promise<void>>(async () => {});
  useEffect(() => {
    const query = `?instance_id=${encodeURIComponent(id)}`;
    let disposed = false, live = false, attempts = 0;
    let socket: WebSocket | null = null;
    let request: AbortController | null = null;
    let poll: number | undefined, retry: number | undefined, handshake: number | undefined;
    const active = () => !disposed && !document.hidden;
    const load = async () => {
      if (!active()) return;
      clearTimeout(poll); poll = undefined;
      request?.abort();
      const controller = new AbortController();
      request = controller;
      let failed = false;
      // A hung proxy must not indefinitely suppress the degraded HTTP feed.
      const timeout = window.setTimeout(() => { failed = true; controller.abort(); }, 12000);
      try {
        const res = await fetch(`/api/workspace/snapshot${query}`, { credentials: 'same-origin', cache: 'no-store', signal: controller.signal });
        if (controller.signal.aborted) return;
        if (res.status === 401) { signedOut(); return; }
        if (!res.ok) throw Error();
        const data = await res.json();
        if (!valid(data)) throw Error();
        if (active() && !controller.signal.aborted) receive(data, id);
      } catch {
        failed ||= !controller.signal.aborted;
        if (request === controller && active() && failed) unavailable();
      }
      finally {
        clearTimeout(timeout);
        if (request === controller) {
          request = null;
          if (active() && (!live || failed)) poll = window.setTimeout(load, 5000);
        }
      }
    };
    function reconnect() {
      if (!active()) return;
      retry = window.setTimeout(connect, Math.min(30000, 1000 * 2 ** attempts++));
    }
    function connect() {
      if (!active()) return;
      let ws: WebSocket;
      try { ws = new WebSocket(`${location.protocol === 'https:' ? 'wss:' : 'ws:'}//${location.host}/api/workspace/stream${query}`); }
      catch { reconnect(); return; }
      socket = ws;
      handshake = window.setTimeout(() => ws.close(), 10000);
      ws.onmessage = event => {
        if (socket !== ws || !active()) return;
        try {
          const data = JSON.parse(event.data);
          if (!valid(data)) throw Error();
          clearTimeout(handshake); clearTimeout(poll); poll = undefined; live = true; attempts = 0;
          request?.abort(); request = null; receive(data, id);
        } catch { ws.close(); }
      };
      ws.onerror = () => ws.close();
      ws.onclose = () => {
        if (socket !== ws) return;
        clearTimeout(handshake); socket = null; live = false;
        if (!request && poll === undefined) void load();
        reconnect();
      };
    }
    const stop = () => {
      clearTimeout(handshake); clearTimeout(poll); clearTimeout(retry);
      request?.abort(); request = null;
      const old = socket; socket = null; old?.close(); live = false;
    };
    const visibility = () => {
      stop();
      if (active()) { void load(); connect(); }
    };
    refresh.current = load;
    // React StrictMode replays mount effects; do not open a discarded subscription.
    queueMicrotask(() => { if (!disposed) visibility(); });
    document.addEventListener('visibilitychange', visibility);
    return () => { disposed = true; stop(); refresh.current = async () => {}; document.removeEventListener('visibilitychange', visibility); };
  }, [id, receive, unavailable, signedOut]);
  return useCallback(() => refresh.current(), []);
}
