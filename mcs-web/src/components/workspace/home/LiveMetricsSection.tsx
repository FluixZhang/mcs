import React from 'react';
import { Activity, AlertCircle, Cpu, Loader2, MemoryStick } from 'lucide-react';
import { OnlinePlayers } from '../OnlinePlayers';
import { DimensionsCompact } from './DimensionsCompact';
import { formatBytes, tpsHint } from './metricsFormat';
import type { MetricsResponse } from './types';

interface LiveMetricsSectionProps {
  instanceId: string;
  metrics: MetricsResponse | null;
  metricsError: boolean;
}

export const LiveMetricsSection: React.FC<LiveMetricsSectionProps> = ({
  instanceId,
  metrics,
  metricsError,
}) => {
  const telemetry = metrics?.telemetry ?? null;
  const dimensions = Array.isArray(telemetry?.dimensions) ? telemetry.dimensions : [];

  const tpsValue = typeof telemetry?.tps === 'number' ? telemetry.tps : null;
  const msptValue = typeof telemetry?.mspt === 'number' ? telemetry.mspt : null;
  const tpsText = tpsValue !== null ? tpsValue.toFixed(2) : null;
  const msptText = msptValue !== null ? `${msptValue.toFixed(1)} ms` : null;

  // JVM heap comes from the in-process bridge only (never RSS). `heap_max` may
  // be absent; fall back to the committed figure for the bar denominator.
  const heapUsedBytes =
    typeof telemetry?.jvm?.heap_used_bytes === 'number' ? telemetry.jvm.heap_used_bytes : null;
  const heapMaxBytes =
    typeof telemetry?.jvm?.heap_max_bytes === 'number'
      ? telemetry.jvm.heap_max_bytes
      : typeof telemetry?.jvm?.heap_committed_bytes === 'number'
        ? telemetry.jvm.heap_committed_bytes
        : null;
  const heapUsedText = formatBytes(heapUsedBytes);
  const heapMaxText = formatBytes(heapMaxBytes);
  const heapPercent =
    heapUsedBytes !== null && heapMaxBytes !== null && heapMaxBytes > 0
      ? Math.max(0, Math.min(100, (heapUsedBytes / heapMaxBytes) * 100))
      : null;

  const rssText = formatBytes(metrics?.memory?.rss_bytes);

  return (
    <section className="mc-panel p-4 sm:p-5">
      <div className="flex items-center justify-between gap-2 flex-wrap">
        <div className="flex items-center gap-2 flex-wrap">
          <h2 className="ui-panel-title">
            <Activity aria-hidden="true" />
            服务指标
          </h2>
        </div>
        {metrics?.bridge && (
          <span
            className={`mc-pill ${
              metrics.bridge.stale
                ? 'mc-pill-warning'
                : metrics.bridge.connected
                  ? 'mc-pill-success'
                  : 'mc-pill-neutral'
            }`}
          >
            {metrics.bridge.stale
              ? '遥测已过期'
              : metrics.bridge.connected
                ? '桥接已连接'
                : '桥接未连接'}
          </span>
        )}
      </div>

      {metricsError ? (
        <div className="mt-4 flex items-center gap-2 text-sm text-[#f0b0b0]">
          <AlertCircle size={14} className="text-[#ff6b6b]" /> 指标不可用
        </div>
      ) : !metrics ? (
        <div className="mt-4 flex items-center gap-2 text-sm text-[#8e9988]">
          <Loader2 size={14} className="animate-spin" /> 正在获取运行指标…
        </div>
      ) : (
        <>
          {metrics.bridge?.stale && (
            <p className="mt-3 text-sm text-[#e5c158]">
              遥测数据已过期，以下指标和玩家名单为上次采样。
            </p>
          )}

          {/* Row 1: TPS/MSPT + JVM Heap (+ optional Process RSS) */}
          <div
            className={`mt-4 grid grid-cols-1 gap-3 ${
              rssText ? 'sm:grid-cols-3' : 'sm:grid-cols-2'
            }`}
          >
            <div className="mc-stat-card min-w-0">
              <div className="flex flex-wrap items-baseline gap-2">
                <span className="text-sm font-semibold text-[#717d6b]">TPS</span>
                <span className="text-xl font-mono-code tabular-nums font-bold text-[#7be068]">
                  {tpsText ?? '暂无'}
                </span>
                {tpsValue !== null && (
                  <span className="text-xs text-[#8e9988]">{tpsHint(tpsValue)}</span>
                )}
              </div>
              <div className="mt-1 text-xs text-[#a4ad9f]">
                MSPT{' '}
                <span className="font-mono-code tabular-nums text-[#e2e8dd]">
                  {msptText ?? '暂无'}
                </span>
              </div>
            </div>

            <div className="mc-stat-card min-w-0">
              <div className="mb-1.5 flex items-center gap-2 text-sm font-semibold text-[#cdd6c6]">
                <MemoryStick size={12} className="text-[#8fdf76]" /> JVM 堆内存
              </div>
              {heapUsedText && heapMaxText && heapPercent !== null ? (
                <div>
                  <div className="flex flex-wrap items-baseline justify-between gap-2 text-sm text-[#e2e8dd]">
                    <span>
                      堆 {heapUsedText} / {heapMaxText}
                    </span>
                    <span className="text-[#8e9988]">{heapPercent.toFixed(0)}%</span>
                  </div>
                  <div
                    className="mt-1.5 mc-progress-bar mc-progress-bar-sm w-full"
                    role="progressbar"
                    aria-label="JVM 堆内存使用率"
                    aria-valuemin={0}
                    aria-valuemax={100}
                    aria-valuenow={Math.round(heapPercent)}
                  >
                    <div
                      className={
                        heapPercent >= 90
                          ? 'mc-progress-fill-danger'
                          : heapPercent >= 75
                            ? 'mc-progress-fill-warning'
                            : 'mc-progress-fill-success'
                      }
                      style={{ width: `${heapPercent}%` }}
                    />
                  </div>
                </div>
              ) : (
                <div className="text-sm text-[#8e9988]">暂无 JVM 数据</div>
              )}
            </div>

            {rssText && (
              <div className="mc-stat-card min-w-0">
                <div className="mb-1 flex items-center gap-2 text-sm font-semibold text-[#cdd6c6]">
                  <Cpu size={12} className="text-[#e5c158]" /> 进程常驻内存
                </div>
                <div className="text-lg font-mono-code tabular-nums font-bold text-[#e5c158]">
                  {rssText}
                </div>
                <div className="text-[11px] text-[#8e9988]">RSS (操作系统采样)</div>
              </div>
            )}
          </div>

          <OnlinePlayers
            instanceId={instanceId}
            count={telemetry?.online_players}
            players={telemetry?.players}
            truncated={telemetry?.players_truncated}
          />

          <DimensionsCompact
            dimensions={dimensions}
            truncated={telemetry?.dimensions_truncated}
          />
        </>
      )}
    </section>
  );
};
