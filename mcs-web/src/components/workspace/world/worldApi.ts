import { useEffect, useState } from 'react';
import { FileFailure } from '../files/api';

/** All paths under /api/instances/:id/world are read-only. IDs are opaque, not file paths. */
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
  installed: boolean | null;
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
export function useWorldRead<T>(url: string | null, poll = 0) {
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<Result<T> & { key: string }>({ key: '' });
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
        if (!controller.signal.aborted) setResult({ key, data });
      } catch (e) {
        if (!controller.signal.aborted)
          setResult({
            key,
            status: e instanceof FileFailure ? e.status : undefined,
            error: e instanceof Error ? e.message : '读取失败',
          });
      } finally {
        if (poll && !controller.signal.aborted) timer = setTimeout(load, poll);
      }
    }
    void load();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [url, key, poll]);
  return { ...(result.key === key ? result : {}), retry: () => setAttempt((n) => n + 1) };
}
