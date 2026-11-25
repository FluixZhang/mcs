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
    cache: 'no-store',
    signal,
  });
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  const data: unknown = await response.json();
  const list = Array.isArray(data) ? data : (data as { tasks?: unknown } | null)?.tasks;
  // A malformed response is not an authoritative removal of all tasks.
  if (!Array.isArray(list) || !list.every(task => typeof task?.id === 'string')) {
    throw new Error('无效的任务列表');
  }
  return list as TaskRecord[];
}

/**
 * Same-origin live task socket. The backend enforces the exact Origin, so the
 * browser's own `ws(s)://<host>/api/tasks/stream` is the only correct target.
 */
export function taskStreamUrl(): string {
  const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  return `${protocol}//${window.location.host}/api/tasks/stream`;
}
