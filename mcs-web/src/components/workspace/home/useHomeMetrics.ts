import { useCallback, useEffect, useState } from 'react';
import {
  normalizeMetricsHistory,
  type MetricsHistoryResponse,
  type MetricsHistoryWindow,
  type MetricsResponse,
} from './types';

/**
 * Polls `GET /api/instances/:id/metrics` every 5s while the instance is a
 * running modded server and the Home tab is visible.
 */
export function useLiveMetrics(
  instanceId: string,
  running: boolean,
  isVanilla: boolean,
  metricsVisible: boolean,
) {
  const [metrics, setMetrics] = useState<MetricsResponse | null>(null);
  const [metricsError, setMetricsError] = useState(false);

  useEffect(() => {
    setMetrics(null);
    setMetricsError(false);
    if (!running || isVanilla || !metricsVisible) return;
    let timer: number | undefined;
    let controller: AbortController | null = null;
    const stop = () => {
      clearTimeout(timer);
      controller?.abort();
    };
    const load = async () => {
      if (document.hidden) return;
      controller = new AbortController();
      const { signal } = controller;
      try {
        const response = await fetch(
          `/api/instances/${encodeURIComponent(instanceId)}/metrics`,
          { signal, credentials: 'include' },
        );
        if (!response.ok) throw Error();
        const data = await response.json();
        if (!data || typeof data !== 'object') throw Error();
        if (!signal.aborted) {
          setMetrics(data);
          setMetricsError(false);
        }
      } catch {
        if (!signal.aborted) {
          setMetrics(null);
          setMetricsError(true);
        }
      } finally {
        if (!signal.aborted && !document.hidden) {
          timer = window.setTimeout(load, 5000);
        }
      }
    };
    const visibility = () => {
      stop();
      if (!document.hidden) void load();
    };
    visibility();
    document.addEventListener('visibilitychange', visibility);
    return () => {
      stop();
      document.removeEventListener('visibilitychange', visibility);
    };
  }, [instanceId, running, isVanilla, metricsVisible]);

  return { metrics, metricsError };
}

/**
 * Fetches `GET /api/instances/:id/metrics/history?window=...` and refreshes
 * periodically while running and visible.
 */
export function useMetricsHistory(
  instanceId: string,
  windowRange: MetricsHistoryWindow,
  running: boolean,
  metricsVisible: boolean,
) {
  const [history, setHistory] = useState<MetricsHistoryResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reloadNonce, setReloadNonce] = useState(0);

  const refresh = useCallback(() => {
    setReloadNonce((n) => n + 1);
  }, []);

  useEffect(() => {
    setHistory(null);
    setLoading(true);
    setError(null);
  }, [instanceId, windowRange]);

  useEffect(() => {
    if (!metricsVisible) return;
    let timer: number | undefined;
    let controller: AbortController | null = null;

    const stop = () => {
      clearTimeout(timer);
      controller?.abort();
    };

    const load = async (isInitial: boolean) => {
      if (document.hidden) return;
      controller = new AbortController();
      const { signal } = controller;
      if (isInitial) {
        setLoading(true);
      } else {
        setRefreshing(true);
      }
      try {
        const response = await fetch(
          `/api/instances/${encodeURIComponent(instanceId)}/metrics/history?window=${encodeURIComponent(windowRange)}`,
          {
            signal,
            credentials: 'include',
            headers: { Accept: 'application/json' },
          },
        );
        if (!response.ok) {
          throw new Error(`HTTP ${response.status}`);
        }
        const raw = await response.json().catch(() => null);
        const normalized = normalizeMetricsHistory(raw);
        if (!normalized) {
          throw new Error('历史指标响应格式无效');
        }
        if (!signal.aborted) {
          setHistory(normalized);
          setError(null);
        }
      } catch (err) {
        if (!signal.aborted) {
          setError(err instanceof Error ? err.message : '加载历史指标失败');
        }
      } finally {
        if (!signal.aborted) {
          setLoading(false);
          setRefreshing(false);
          if (running && !document.hidden) {
            const pollMs = windowRange === '15m' ? 15_000 : 30_000;
            timer = window.setTimeout(() => void load(false), pollMs);
          }
        }
      }
    };

    const onVisibility = () => {
      stop();
      if (!document.hidden) {
        void load(reloadNonce === 0);
      }
    };

    onVisibility();
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      stop();
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, [instanceId, windowRange, running, metricsVisible, reloadNonce]);

  return { history, loading, refreshing, error, refresh };
}
