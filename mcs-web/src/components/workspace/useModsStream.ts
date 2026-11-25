import { useEffect, useState } from 'react';

const domains = ['sync', 'tasks', 'batch', 'mutations', 'upgrade', 'inventory'] as const;
type Domain = typeof domains[number];
type Revisions = Record<Domain, number>;
const zero: Revisions = { sync: 0, tasks: 0, batch: 0, mutations: 0, upgrade: 0, inventory: 0 };

/** Connection-scoped invalidations; a reconnect always fences off the old
 * revisions, even if the backend restarted with identical counters. */
export function useModsStream(id: string, visible: boolean) {
  const [documentVisible, setDocumentVisible] = useState(() => !document.hidden);
  useEffect(() => {
    const changed = () => setDocumentVisible(!document.hidden);
    document.addEventListener('visibilitychange', changed); changed();
    return () => document.removeEventListener('visibilitychange', changed);
  }, []);
  const enabled = documentVisible && visible;
  const [state, setState] = useState({ id, generation: 0, ready: false, live: false, revisions: zero });
  useEffect(() => {
    let disposed = false, attempts = 0;
    let socket: WebSocket | undefined, retry: ReturnType<typeof setTimeout>, handshake: ReturnType<typeof setTimeout>;
    const active = () => !disposed && enabled && !document.hidden;
    // Usually the first frame is available immediately. Give it a short head
    // start so that a healthy entry needs just one authoritative inventory GET.
    // A slow handshake must not block the page: start HTTP on error or expiry.
    let grace: ReturnType<typeof setTimeout>;
    const allowHttp = () => {
      clearTimeout(grace);
      if (active()) setState(old => old.ready ? old : { ...old, ready: true });
    };
    const reconnect = () => { if (active()) retry = setTimeout(connect, Math.min(30000, 1000 * 2 ** attempts++)); };
    function connect() {
      if (!active()) return;
      let ws: WebSocket;
      try { ws = new WebSocket(`${location.protocol === 'https:' ? 'wss:' : 'ws:'}//${location.host}/api/instances/${encodeURIComponent(id)}/mods/status/stream`); }
      catch { allowHttp(); reconnect(); return; }
      socket = ws;
      let first = true;
      handshake = setTimeout(() => ws.close(), 10000);
      ws.onmessage = event => {
        if (socket !== ws || !active()) return;
        try {
          const frame = JSON.parse(event.data);
          if (frame.type !== 'mods_status' || !domains.every(key => Number.isSafeInteger(frame.revisions?.[key]) && frame.revisions[key] >= 0)) throw Error();
          clearTimeout(grace); clearTimeout(handshake); attempts = 0;
          const newConnection = first; first = false;
          setState(old => ({ id, generation: old.generation + Number(newConnection), ready: true, live: true, revisions: frame.revisions }));
        } catch { ws.close(); }
      };
      ws.onerror = () => ws.close();
      ws.onclose = () => {
        if (!active() || socket !== ws) return;
        socket = undefined; clearTimeout(handshake); allowHttp();
        setState(old => old.live ? { ...old, generation: old.generation + 1, live: false } : old);
        reconnect();
      };
    }
    setState(old => ({ ...old, id, ready: false, live: false, revisions: zero }));
    if (enabled) { grace = setTimeout(allowHttp, 250); queueMicrotask(connect); }
    return () => { disposed = true; clearTimeout(grace); clearTimeout(retry); clearTimeout(handshake); socket?.close(); };
  }, [id, enabled]);
  return { enabled: enabled && state.id === id && state.ready, live: enabled && state.id === id && state.live,
    token: (domain: Domain) => `${state.generation}/${state.revisions[domain]}` };
}
export type ModsStream = ReturnType<typeof useModsStream>;
