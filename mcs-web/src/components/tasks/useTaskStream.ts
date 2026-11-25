import { useEffect, useState } from 'react';
import type { TaskRecord, TaskStreamFrame } from './taskTypes';
import { fetchTasks, taskStreamUrl } from './taskApi';
import { sortTasksNewestFirst } from './taskStatus';

export type TaskStreamMode = 'connecting' | 'live' | 'polling';

const isTaskRecord = (value: unknown): value is TaskRecord =>
  !!value && typeof value === 'object' && typeof (value as { id?: unknown }).id === 'string';

/** One actor-scoped feed for the drawer and all installation wizards. */
export function useTaskStream(): { tasks: TaskRecord[]; mode: TaskStreamMode } {
  const [tasks, setTasks] = useState<TaskRecord[]>([]);
  const [mode, setMode] = useState<TaskStreamMode>('connecting');

  useEffect(() => {
    let disposed = false, live = false, attempt = 0;
    let socket: WebSocket | null = null;
    let request: AbortController | null = null;
    let poll: number | undefined, retry: number | undefined, handshake: number | undefined;

    const stopPolling = () => {
      clearTimeout(poll); poll = undefined;
      request?.abort(); request = null;
    };
    const startPolling = async () => {
      if (disposed || live || request || poll !== undefined) return;
      setMode('polling');
      const controller = new AbortController();
      request = controller;
      const timeout = window.setTimeout(() => controller.abort(), 10000);
      try {
        const list = await fetchTasks(controller.signal);
        if (!controller.signal.aborted && !disposed && !live) setTasks(sortTasksNewestFirst(list));
      } catch { /* Keep the previous snapshot and try again. */ }
      finally {
        clearTimeout(timeout);
        if (request === controller) {
          request = null;
          // A terminal (or empty) list does not mean no new job can be submitted.
          if (!disposed && !live) poll = window.setTimeout(() => { poll = undefined; void startPolling(); }, 2000);
        }
      }
    };
    const reconnect = () => {
      void startPolling();
      retry = window.setTimeout(connect, Math.min(15000, 1000 * 2 ** attempt++));
    };
    function connect() {
      if (disposed) return;
      let ws: WebSocket;
      try { ws = new WebSocket(taskStreamUrl()); } catch { reconnect(); return; }
      socket = ws;
      const disconnect = () => {
        if (disposed || socket !== ws) return;
        socket = null; live = false; clearTimeout(handshake);
        ws.close(); reconnect();
      };
      // OPEN is not a usable stream until its authoritative initial snapshot.
      handshake = window.setTimeout(disconnect, 5000);
      ws.onerror = ws.onclose = disconnect;
      ws.onmessage = ({ data }) => {
        if (disposed || socket !== ws) return;
        try {
          const frame = JSON.parse(data) as TaskStreamFrame;
          if (frame.type === 'snapshot' && Array.isArray(frame.tasks) && frame.tasks.every(isTaskRecord)) {
            clearTimeout(handshake); live = true; attempt = 0; stopPolling();
            setTasks(sortTasksNewestFirst(frame.tasks)); setMode('live');
          } else if (!live) {
            disconnect(); // A delta cannot fill gaps from before the reconnect.
          } else if (frame.type === 'task' && isTaskRecord(frame.task)) {
            const task = frame.task;
            setTasks(prev => sortTasksNewestFirst([task, ...prev.filter(item => item.id !== task.id)]));
          } else if (frame.type === 'removed' && typeof frame.id === 'string') {
            setTasks(prev => prev.filter(task => task.id !== frame.id));
          } else disconnect();
        } catch { disconnect(); }
      };
    }
    connect();
    return () => {
      disposed = true; clearTimeout(retry); clearTimeout(handshake); stopPolling(); socket?.close();
    };
  }, []);

  return { tasks, mode };
}
