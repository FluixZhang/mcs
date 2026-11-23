import { useEffect, useState } from 'react';
import { FileFailure } from '../files/api';

/** Map and dimension IDs are opaque, not file paths. */
export type MapMeta = {
  min_zoom: number;
  max_zoom: number;
  default_zoom?: number;
  extra_zoom?: number;
  spawn_x: number;
  spawn_z: number;
};
export type Dimension = { id: string; disk_path: string | null; map_name: string | null };
export type Overview = {
  published_at_ms?: number | null;
  instance_state: string;
  world_root?: 'world' | null;
  installed: boolean | null;
  installation_state?: 'absent' | 'enabled' | 'disabled' | 'unknown';
  squaremap_running?: boolean | null;
  data_ready: boolean;
  runtime_evidence: string;
  dimensions: Dimension[];
  incomplete: boolean;
};
export type MapSettings = { worlds: { name: string; display_name?: string }[] };
export type WorldSettings = {
  zoom: { max: number; def: number; extra: number };
  spawn: { x: number; z: number };
  player_tracker?: {
    enabled: boolean;
    default_hidden?: boolean;
    update_interval?: number;
    nameplates?: { enabled: boolean };
  };
  marker_update_interval?: number;
};
export type RegionEntry = { path: string; revision: string };

type Result<T> = { data?: T; error?: string; status?: number };
export function useWorldRead<T>(
  url: string | null,
  poll = 0,
  keepDataDuringRetry = false,
): Result<T> & { retry: () => void } {
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<Result<T> & { key: string; url: string | null }>({
    key: '',
    url: null,
  });
  const key = `${url}:${attempt}`;
  useEffect(() => {
    if (!url) return;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function load() {
      try {
        const res = await fetch(url!, {
          signal: controller.signal,
          cache: 'no-store',
          credentials: 'same-origin',
          headers: { 'X-MCS-Request': '1' },
        });
        if (!res.ok)
          throw new FileFailure(
            res.status,
            (await res.json().catch(() => null))?.message || `读取失败 (${res.status})`,
          );
        const data: T = await res.json();
        if (!controller.signal.aborted) setResult({ key, url, data });
      } catch (e) {
        if (!controller.signal.aborted)
          setResult(previous => ({
            ...(keepDataDuringRetry && previous.url === url ? { data: previous.data } : {}),
            key,
            url,
            status: e instanceof FileFailure ? e.status : undefined,
            error: e instanceof Error ? e.message : '读取失败',
          }));
      } finally {
        if (poll && !controller.signal.aborted) timer = setTimeout(load, poll);
      }
    }
    void load();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [url, key, poll, keepDataDuringRetry]);
  const retained = keepDataDuringRetry && result.url === url ? { data: result.data } : {};
  return { ...(result.key === key ? result : retained), retry: () => setAttempt((n) => n + 1) };
}
