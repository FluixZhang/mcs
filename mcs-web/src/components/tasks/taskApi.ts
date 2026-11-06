import type { TaskRecord } from './taskTypes';

/**
 * Reads the durable background-task list. Tasks are user-scoped and newest
 * entries are sorted client-side; the endpoint is read-only so no CSRF header
 * is required, but credentials are always included.
 */
export async function fetchTasks(signal?: AbortSignal): Promise<TaskRecord[]> {
  const response = await fetch('/api/tasks', {
    method: 'GET',
    headers: { Accept: 'application/json' },
    credentials: 'include',
    signal,
  });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  const data: unknown = await response.json().catch(() => null);
  const record = data && typeof data === 'object' ? (data as { tasks?: unknown }) : null;
  const list = Array.isArray(record?.tasks)
    ? record?.tasks
    : Array.isArray(data)
    ? data
    : [];
  return (list ?? []) as TaskRecord[];
}

/**
 * Same-origin live task socket. The backend enforces the exact Origin, so the
 * browser's own `ws(s)://<host>/api/tasks/stream` is the only correct target.
 */
export function taskStreamUrl(): string {
  const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  return `${protocol}//${window.location.host}/api/tasks/stream`;
}
