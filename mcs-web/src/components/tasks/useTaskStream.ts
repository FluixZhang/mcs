import { useEffect, useRef, useState } from 'react';
import type { TaskRecord, TaskStreamFrame } from './taskTypes';
import { fetchTasks, taskStreamUrl } from './taskApi';
import { isActivePhase, normalizePhase, sortTasksNewestFirst } from './taskStatus';

export type TaskStreamMode = 'connecting' | 'live' | 'polling';

const POLL_INTERVAL_MS = 2000;
const RECONNECT_BASE_MS = 1000;
const RECONNECT_MAX_MS = 15000;

const isTaskRecord = (value: unknown): value is TaskRecord =>
  !!value && typeof value === 'object' && typeof (value as { id?: unknown }).id === 'string';

/**
 * Live task feed driven by `ws(s)://<origin>/api/tasks/stream`.
 *
 * - Maintains tasks newest-first from the three socket frames
 *   (`snapshot` / `task` / `removed`).
 * - Falls back to polling `GET /api/tasks` every ~2s only when the socket
 *   cannot connect or errors. Polling stops once every known task is terminal.
 * - Reconnects the socket with exponential backoff.
 *
 * The hook is meant to stay mounted for the whole session so the drawer keeps
 * receiving frames even while collapsed.
 */
export function useTaskStream(): { tasks: TaskRecord[]; mode: TaskStreamMode } {
  const [tasks, setTasks] = useState<TaskRecord[]>([]);
  const [mode, setMode] = useState<TaskStreamMode>('connecting');

  const socketRef = useRef<WebSocket | null>(null);
  const pollTimerRef = useRef<number | null>(null);
  const reconnectTimerRef = useRef<number | null>(null);
  const attemptRef = useRef(0);
  const disposedRef = useRef(false);

  useEffect(() => {
    disposedRef.current = false;

    const upsert = (task: TaskRecord) => {
      setTasks((prev) => {
        const next = prev.some((item) => item.id === task.id)
          ? prev.map((item) => (item.id === task.id ? task : item))
          : [task, ...prev];
        return sortTasksNewestFirst(next);
      });
    };

    const remove = (id: string) => {
      setTasks((prev) => prev.filter((item) => item.id !== id));
    };

    const handleFrame = (raw: string) => {
      let frame: TaskStreamFrame | null = null;
      try {
        frame = JSON.parse(raw) as TaskStreamFrame;
      } catch {
        return;
      }
      if (!frame || typeof frame !== 'object') return;
      if (frame.type === 'snapshot') {
        const list = Array.isArray(frame.tasks) ? frame.tasks.filter(isTaskRecord) : [];
        setTasks(sortTasksNewestFirst(list));
      } else if (frame.type === 'task') {
        if (isTaskRecord(frame.task)) upsert(frame.task);
      } else if (frame.type === 'removed') {
        if (typeof frame.id === 'string') remove(frame.id);
      }
    };

    const stopPolling = () => {
      if (pollTimerRef.current !== null) {
        window.clearInterval(pollTimerRef.current);
        pollTimerRef.current = null;
      }
    };

    const startPolling = () => {
      if (disposedRef.current || pollTimerRef.current !== null) return;
      setMode('polling');
      const tick = async () => {
        try {
          const list = await fetchTasks();
          if (disposedRef.current) return;
          const sorted = sortTasksNewestFirst(list);
          setTasks(sorted);
          // Once at least one task is known and every one is terminal there is
          // nothing left to watch, so stop polling until the socket reconnects.
          // An empty list keeps polling so newly created tasks are still seen.
          if (sorted.length > 0 && sorted.every((task) => !isActivePhase(normalizePhase(task.status)))) {
            stopPolling();
            setMode('connecting');
          }
        } catch {
          /* Transient REST errors keep the poll loop alive. */
        }
      };
      void tick();
      pollTimerRef.current = window.setInterval(() => void tick(), POLL_INTERVAL_MS);
    };

    const scheduleReconnect = () => {
      if (disposedRef.current || reconnectTimerRef.current !== null) return;
      const delay = Math.min(RECONNECT_MAX_MS, RECONNECT_BASE_MS * 2 ** attemptRef.current);
      attemptRef.current += 1;
      reconnectTimerRef.current = window.setTimeout(() => {
        reconnectTimerRef.current = null;
        connect();
      }, delay);
    };

    function connect() {
      if (disposedRef.current) return;
      let socket: WebSocket;
      try {
        socket = new WebSocket(taskStreamUrl());
      } catch {
        startPolling();
        scheduleReconnect();
        return;
      }
      socketRef.current = socket;
      socket.onopen = () => {
        if (disposedRef.current) return;
        attemptRef.current = 0;
        stopPolling();
        setMode('live');
      };
      socket.onmessage = (event) => {
        if (disposedRef.current) return;
        if (typeof event.data === 'string') handleFrame(event.data);
      };
      socket.onerror = () => {
        /* `onclose` follows and drives the fallback. */
      };
      socket.onclose = () => {
        if (socketRef.current === socket) socketRef.current = null;
        if (disposedRef.current) return;
        startPolling();
        scheduleReconnect();
      };
    }

    connect();

    return () => {
      disposedRef.current = true;
      stopPolling();
      if (reconnectTimerRef.current !== null) {
        window.clearTimeout(reconnectTimerRef.current);
        reconnectTimerRef.current = null;
      }
      socketRef.current?.close();
      socketRef.current = null;
    };
  }, []);

  return { tasks, mode };
}
