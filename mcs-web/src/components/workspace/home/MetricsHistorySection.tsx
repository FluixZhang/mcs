import React, { useEffect, useMemo, useState } from 'react';
import {
  AlertCircle,
  Clock,
  Info,
  LineChart,
  Loader2,
  RefreshCw,
} from 'lucide-react';
import {
  METRICS_WINDOWS,
  formatBytes,
  formatBytesAxis,
  formatHistoryState,
  formatReadoutTime,
  summarizeSeries,
} from './metricsFormat';
import { MetricsSvgChart, type ChartSeriesSpec } from './MetricsSvgChart';
import { useMetricsHistory } from './useHomeMetrics';
import type { MetricsHistoryPoint, MetricsHistoryWindow } from './types';

interface MetricsHistorySectionProps {
  instanceId: string;
  running: boolean;
  isVanilla: boolean;
  metricsVisible: boolean;
}

const TPS_MSPT_SERIES: readonly ChartSeriesSpec[] = [
  {
    id: 'tps',
    label: 'TPS (左轴)',
    color: '#7be068',
    areaFill: 'rgba(123, 224, 104, 0.12)',
    getValue: (p) => p.tps,
    axis: 'left',
  },
  {
    id: 'mspt',
    label: 'MSPT ms (右轴)',
    color: '#e5c158',
    getValue: (p) => p.mspt,
    axis: 'right',
  },
];

const MEMORY_SERIES: readonly ChartSeriesSpec[] = [
  {
    id: 'heap_used',
    label: 'JVM 已用堆',
    color: '#5fd4f0',
    areaFill: 'rgba(95, 212, 240, 0.14)',
    getValue: (p) => p.heap_used_bytes,
  },
  {
    id: 'heap_max',
    label: 'JVM 最大堆',
    color: '#38a8c9',
    dashed: true,
    getValue: (p) => p.heap_max_bytes,
  },
  {
    id: 'rss',
    label: '进程 RSS',
    color: '#e5c158',
    getValue: (p) => p.rss_bytes,
  },
];

const PLAYERS_SERIES: readonly ChartSeriesSpec[] = [
  {
    id: 'players',
    label: '在线人数',
    color: '#a6d58a',
    areaFill: 'rgba(166, 213, 138, 0.16)',
    step: true,
    getValue: (p) => p.online_players,
  },
];

export const MetricsHistorySection: React.FC<MetricsHistorySectionProps> = ({
  instanceId,
  running,
  isVanilla,
  metricsVisible,
}) => {
  const [windowRange, setWindowRange] = useState<MetricsHistoryWindow>('1h');
  const [hoveredIndex, setHoveredIndex] = useState<number | null>(null);

  const { history, loading, refreshing, error, refresh } = useMetricsHistory(
    instanceId,
    windowRange,
    running,
    metricsVisible,
  );

  // Reset hover selection whenever instance, window, or data set changes.
  useEffect(() => {
    setHoveredIndex(null);
  }, [instanceId, windowRange, history]);

  const points = history?.points ?? [];

  const summaries = useMemo(() => {
    return {
      tps: summarizeSeries(points.map((p) => p.tps)),
      mspt: summarizeSeries(points.map((p) => p.mspt)),
      heapUsed: summarizeSeries(points.map((p) => p.heap_used_bytes)),
      rss: summarizeSeries(points.map((p) => p.rss_bytes)),
      players: summarizeSeries(points.map((p) => p.online_players)),
    };
  }, [points]);

  const bridgeOfflineCount = useMemo(
    () => points.filter((p) => !p.bridge_connected).length,
    [points],
  );
  const allBridgeOffline = points.length > 0 && bridgeOfflineCount === points.length;
  const someBridgeOffline = points.length > 0 && bridgeOfflineCount > 0 && !allBridgeOffline;

  const activePoint: MetricsHistoryPoint | null =
    hoveredIndex !== null && hoveredIndex >= 0 && hoveredIndex < points.length
      ? points[hoveredIndex]
      : null;

  const fromMs = history?.from_ms ?? Date.now() - 3_600_000;
  const toMs = history?.to_ms ?? Date.now();
  const resolutionMs = history?.resolution_ms ?? 30_000;

  return (
    <section className="mc-panel p-4 sm:p-5" data-testid="home-metrics-history">
      {/* Header + Window tabs */}
      <div className="flex flex-wrap items-center justify-between gap-2.5">
        <div className="flex items-center gap-2 flex-wrap">
          <h2 className="ui-panel-title">
            <LineChart aria-hidden="true" />
            历史指标趋势
          </h2>
          {history && points.length > 0 && (
            <span className="text-[11px] font-mono-code text-[#8e9988]">
              {points.length} 个采样点 · {Math.round(resolutionMs / 1000)}s 粒度
            </span>
          )}
        </div>

        <div className="flex items-center gap-1.5 flex-wrap">
          <div
            role="tablist"
            aria-label="历史指标时间窗口"
            className="inline-flex items-center border-2 border-black bg-[#141711]"
          >
            {METRICS_WINDOWS.map((win) => {
              const selected = windowRange === win.id;
              return (
                <button
                  key={win.id}
                  type="button"
                  role="tab"
                  aria-selected={selected}
                  data-testid={`metrics-window-${win.id}`}
                  onClick={() => setWindowRange(win.id)}
                  className={`px-2.5 py-1 text-[11px] font-mono-code font-semibold transition-colors cursor-pointer ${
                    selected
                      ? 'bg-[#18323b] text-[#d7f5fc] shadow-[inset_0_-2px_0_#5fd4f0]'
                      : 'text-[#a4ad9f] hover:bg-[#1f251d] hover:text-[#e8ece1]'
                  }`}
                >
                  {win.id}
                </button>
              );
            })}
          </div>

          <button
            type="button"
            onClick={refresh}
            disabled={loading || refreshing}
            title="刷新历史指标"
            className="mc-btn mc-btn-gray !px-2 !py-1 !text-[11px]"
          >
            <RefreshCw size={12} className={loading || refreshing ? 'animate-spin' : ''} />
          </button>
        </div>
      </div>

      {/* Content states */}
      {loading && !history ? (
        <div className="mt-4 py-8 flex items-center justify-center gap-2 text-xs font-mono-code text-[#8e9988]">
          <Loader2 size={14} className="animate-spin text-[#8fdf76]" />
          正在加载历史指标…
        </div>
      ) : error && !history ? (
        <div className="mt-4 border-2 border-[#5c1f1f] bg-[#2a1212] px-3 py-3 text-xs font-mono-code text-[#ffb0b0] flex items-center justify-between gap-3 flex-wrap">
          <div className="flex items-center gap-2">
            <AlertCircle size={14} className="text-[#ff6b6b] shrink-0" />
            <span>历史指标加载失败：{error}</span>
          </div>
          <button
            type="button"
            onClick={refresh}
            className="mc-btn mc-btn-gray !px-2.5 !py-1 !text-[11px]"
          >
            重试
          </button>
        </div>
      ) : points.length === 0 ? (
        <div className="mt-4 mc-empty-state border-2 border-black bg-[#141711] py-7">
          <Clock size={18} className="text-[#717d6b]" />
          <div className="text-[#cad8c2]">所选时间窗口（{windowRange}）内暂无历史指标样本</div>
          <div className="text-[11px] text-[#8e9988]">
            {running
              ? '后台采样器会定期记录运行中的实例指标，请稍后刷新查看。'
              : '实例启动并运行后将自动采集历史趋势数据，也可切换更大时间窗口查看过往记录。'}
          </div>
        </div>
      ) : (
        <div className="mt-3 space-y-3">
          {/* Bridge offline notice when relevant */}
          {(allBridgeOffline || someBridgeOffline) && (
            <div className="border border-[#5a4a1e] bg-[#241f10] px-3 py-1.5 text-[11px] font-mono-code text-[#e5c158] flex items-center gap-2">
              <Info size={13} className="shrink-0" />
              <span>
                {isVanilla
                  ? '原版实例未启用桥接模组，仅记录进程 RSS 内存趋势；TPS / MSPT / JVM 堆 / 玩家曲线需模组加载器与桥接支持。'
                  : allBridgeOffline
                    ? '所选时段内桥接均未连接，TPS / MSPT / JVM 堆与在线玩家暂无数据，进程 RSS 仍正常记录。'
                    : '部分采样时段桥接未连接，对应区间的 TPS / MSPT / JVM 堆与玩家曲线已留空断开。'}
              </span>
            </div>
          )}

          {/* Synchronized hover readout bar */}
          <div
            data-testid="metrics-history-readout"
            className="border-2 border-black bg-[#141711] px-3 py-2 text-[11px] font-mono-code flex flex-wrap items-center justify-between gap-x-4 gap-y-1.5"
          >
            {activePoint ? (
              <>
                <div className="flex items-center gap-2 flex-wrap">
                  <span className="font-semibold text-[#5fd4f0] tabular-nums">
                    {formatReadoutTime(activePoint.timestamp_ms)}
                  </span>
                  <span className="border border-[#30372d] bg-[#1a1e18] px-1.5 py-0.5 text-[10px] text-[#cad8c2]">
                    {formatHistoryState(activePoint.state)}
                  </span>
                  <span
                    className={`border px-1.5 py-0.5 text-[10px] ${
                      activePoint.bridge_connected
                        ? 'border-[#2d5a2b] bg-[#142614] text-[#7be068]'
                        : 'border-[#6e541c] bg-[#29210f] text-[#e8c252]'
                    }`}
                  >
                    {activePoint.bridge_connected ? '桥接在线' : '桥接离线'}
                  </span>
                  {activePoint.sample_count > 1 && (
                    <span className="text-[10px] text-[#8e9988]">
                      ({activePoint.sample_count} 次采样均值)
                    </span>
                  )}
                </div>
                <div className="flex flex-wrap items-center gap-x-3 gap-y-1 tabular-nums">
                  <span>
                    <span className="text-[#8e9988]">TPS </span>
                    <strong className="text-[#7be068]">
                      {activePoint.tps !== null ? activePoint.tps.toFixed(2) : '—'}
                    </strong>
                  </span>
                  <span>
                    <span className="text-[#8e9988]">MSPT </span>
                    <strong className="text-[#e5c158]">
                      {activePoint.mspt !== null ? `${activePoint.mspt.toFixed(1)} ms` : '—'}
                    </strong>
                  </span>
                  <span>
                    <span className="text-[#8e9988]">堆 </span>
                    <strong className="text-[#5fd4f0]">
                      {formatBytes(activePoint.heap_used_bytes) ?? '—'}
                    </strong>
                    {activePoint.heap_max_bytes !== null && (
                      <span className="text-[#8e9988]">
                        {' / '}
                        {formatBytes(activePoint.heap_max_bytes)}
                      </span>
                    )}
                  </span>
                  <span>
                    <span className="text-[#8e9988]">RSS </span>
                    <strong className="text-[#e5c158]">
                      {formatBytes(activePoint.rss_bytes) ?? '—'}
                    </strong>
                  </span>
                  <span>
                    <span className="text-[#8e9988]">玩家 </span>
                    <strong className="text-[#a6d58a]">
                      {activePoint.online_players !== null ? activePoint.online_players : '—'}
                    </strong>
                  </span>
                </div>
              </>
            ) : (
              <>
                <span className="text-[#8e9988]">
                  悬停下方任意曲线可联动查看精确时间点与全部指标读数
                </span>
                <span className="text-[#9aa695] tabular-nums">
                  范围：{formatReadoutTime(fromMs)} ~ {formatReadoutTime(toMs)}
                </span>
              </>
            )}
          </div>

          {/* Charts grid */}
          <div className="grid grid-cols-1 xl:grid-cols-2 gap-3">
            <MetricsSvgChart
              title="TPS & MSPT"
              points={points}
              fromMs={fromMs}
              toMs={toMs}
              resolutionMs={resolutionMs}
              windowRange={windowRange}
              series={TPS_MSPT_SERIES}
              leftDomainOptions={{ min: 0, max: 20 }}
              rightDomainOptions={{ floorZero: true, minSpan: 50 }}
              formatLeftTick={(v) => v.toFixed(0)}
              formatRightTick={(v) => `${Math.round(v)}ms`}
              hoveredIndex={hoveredIndex}
              onHoverIndex={setHoveredIndex}
              emptyHint="所选时段暂无 TPS / MSPT 数据（需桥接连接）"
              headerRight={
                summaries.tps.count > 0 || summaries.mspt.count > 0 ? (
                  <div className="flex flex-wrap justify-end gap-x-2.5">
                    {summaries.tps.avg !== null && (
                      <span>
                        均 TPS <strong className="text-[#7be068]">{summaries.tps.avg.toFixed(2)}</strong>
                      </span>
                    )}
                    {summaries.mspt.avg !== null && (
                      <span>
                        均 MSPT{' '}
                        <strong className="text-[#e5c158]">{summaries.mspt.avg.toFixed(1)}ms</strong>
                      </span>
                    )}
                  </div>
                ) : null
              }
            />

            <MetricsSvgChart
              title="JVM 堆内存 & 进程 RSS"
              points={points}
              fromMs={fromMs}
              toMs={toMs}
              resolutionMs={resolutionMs}
              windowRange={windowRange}
              series={MEMORY_SERIES}
              leftDomainOptions={{ floorZero: true, minSpan: 64 * 1024 * 1024 }}
              formatLeftTick={formatBytesAxis}
              hoveredIndex={hoveredIndex}
              onHoverIndex={setHoveredIndex}
              emptyHint="所选时段暂无内存采样数据"
              headerRight={
                summaries.heapUsed.max !== null || summaries.rss.max !== null ? (
                  <div className="flex flex-wrap justify-end gap-x-2.5">
                    {summaries.heapUsed.max !== null && (
                      <span>
                        峰值堆{' '}
                        <strong className="text-[#5fd4f0]">
                          {formatBytes(summaries.heapUsed.max)}
                        </strong>
                      </span>
                    )}
                    {summaries.rss.max !== null && (
                      <span>
                        峰值 RSS{' '}
                        <strong className="text-[#e5c158]">
                          {formatBytes(summaries.rss.max)}
                        </strong>
                      </span>
                    )}
                  </div>
                ) : null
              }
            />

            <div className="xl:col-span-2">
              <MetricsSvgChart
                title="在线玩家"
                points={points}
                fromMs={fromMs}
                toMs={toMs}
                resolutionMs={resolutionMs}
                windowRange={windowRange}
                series={PLAYERS_SERIES}
                leftDomainOptions={{ floorZero: true, minSpan: 3, integer: true }}
                formatLeftTick={(v) => `${Math.round(v)}`}
                hoveredIndex={hoveredIndex}
                onHoverIndex={setHoveredIndex}
                emptyHint="所选时段暂无在线玩家数据（需桥接连接）"
                headerRight={
                  summaries.players.max !== null ? (
                    <div className="flex flex-wrap justify-end gap-x-2.5">
                      <span>
                        最高{' '}
                        <strong className="text-[#a6d58a]">{Math.round(summaries.players.max)} 人</strong>
                      </span>
                      {summaries.players.avg !== null && (
                        <span>
                          平均{' '}
                          <strong className="text-[#cad8c2]">
                            {summaries.players.avg.toFixed(1)} 人
                          </strong>
                        </span>
                      )}
                    </div>
                  ) : null
                }
              />
            </div>
          </div>
        </div>
      )}
    </section>
  );
};
