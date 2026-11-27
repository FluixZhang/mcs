import React, { useMemo } from 'react';
import {
  buildSeriesSegments,
  computeYDomain,
  findNearestPointIndex,
  formatAxisTime,
  segmentToAreaPath,
  segmentToLinePath,
  type YDomainOptions,
} from './metricsFormat';
import type { MetricsHistoryPoint, MetricsHistoryWindow } from './types';

export interface ChartSeriesSpec {
  id: string;
  label: string;
  color: string;
  getValue: (p: MetricsHistoryPoint) => number | null;
  axis?: 'left' | 'right';
  dashed?: boolean;
  areaFill?: string;
  step?: boolean;
}

interface MetricsSvgChartProps {
  title: string;
  subtitle?: string;
  points: readonly MetricsHistoryPoint[];
  fromMs: number;
  toMs: number;
  resolutionMs: number;
  windowRange: MetricsHistoryWindow;
  series: readonly ChartSeriesSpec[];
  leftDomainOptions?: YDomainOptions;
  rightDomainOptions?: YDomainOptions;
  formatLeftTick: (v: number) => string;
  formatRightTick?: (v: number) => string;
  hoveredIndex: number | null;
  onHoverIndex: (index: number | null) => void;
  emptyHint: string;
  headerRight?: React.ReactNode;
}

const VIEW_WIDTH = 560;
const VIEW_HEIGHT = 152;
const PAD_TOP = 14;
const PAD_BOTTOM = 24;
const PAD_LEFT = 46;

export const MetricsSvgChart: React.FC<MetricsSvgChartProps> = ({
  title,
  subtitle,
  points,
  fromMs,
  toMs,
  resolutionMs,
  windowRange,
  series,
  leftDomainOptions,
  rightDomainOptions,
  formatLeftTick,
  formatRightTick,
  hoveredIndex,
  onHoverIndex,
  emptyHint,
  headerRight,
}) => {
  const hasRightAxis = series.some((s) => s.axis === 'right');
  const padRight = hasRightAxis ? 46 : 12;
  const plotWidth = VIEW_WIDTH - PAD_LEFT - padRight;
  const plotHeight = VIEW_HEIGHT - PAD_TOP - PAD_BOTTOM;
  const baselineY = PAD_TOP + plotHeight;

  const timeSpan = Math.max(toMs - fromMs, 1);
  const gapThresholdMs = Math.max(resolutionMs * 2.5, 45_000);

  const xScale = (tsMs: number) => {
    const ratio = (tsMs - fromMs) / timeSpan;
    const clamped = Math.max(0, Math.min(1, ratio));
    return PAD_LEFT + clamped * plotWidth;
  };

  const { leftDomain, rightDomain, renderedSeries, hasAnyData } = useMemo(() => {
    const leftValues: Array<number | null> = [];
    const rightValues: Array<number | null> = [];

    for (const spec of series) {
      for (const p of points) {
        const v = spec.getValue(p);
        if (spec.axis === 'right') {
          rightValues.push(v);
        } else {
          leftValues.push(v);
        }
      }
    }

    const lDomain = computeYDomain(leftValues, leftDomainOptions);
    const rDomain = hasRightAxis ? computeYDomain(rightValues, rightDomainOptions) : null;

    const scaleY = (val: number, domain: { min: number; max: number }) => {
      const ratio = (val - domain.min) / Math.max(domain.max - domain.min, 1e-6);
      const clamped = Math.max(0, Math.min(1, ratio));
      return PAD_TOP + plotHeight * (1 - clamped);
    };

    let anyData = false;
    const built = series.map((spec) => {
      const domain = spec.axis === 'right' && rDomain ? rDomain : lDomain;
      const segments = buildSeriesSegments(
        points,
        spec.getValue,
        xScale,
        (v) => scaleY(v, domain),
        gapThresholdMs,
      );
      if (segments.length > 0) anyData = true;
      return { spec, domain, segments };
    });

    return {
      leftDomain: lDomain,
      rightDomain: rDomain,
      renderedSeries: built,
      hasAnyData: anyData,
    };
  }, [points, series, leftDomainOptions, rightDomainOptions, hasRightAxis, fromMs, toMs, gapThresholdMs, plotWidth, plotHeight]);

  const xTicks = useMemo(() => {
    const ratios = [0, 1 / 3, 2 / 3, 1];
    return ratios.map((r) => ({
      x: PAD_LEFT + r * plotWidth,
      label: formatAxisTime(fromMs + r * timeSpan, windowRange),
    }));
  }, [fromMs, timeSpan, windowRange, plotWidth]);

  const hoveredPoint =
    hoveredIndex !== null && hoveredIndex >= 0 && hoveredIndex < points.length
      ? points[hoveredIndex]
      : null;
  const hoverX = hoveredPoint ? xScale(hoveredPoint.timestamp_ms) : null;

  const handlePointerMove = (event: React.PointerEvent<SVGSVGElement>) => {
    if (points.length === 0) return;
    const rect = event.currentTarget.getBoundingClientRect();
    if (rect.width <= 0) return;
    const svgX = ((event.clientX - rect.left) / rect.width) * VIEW_WIDTH;
    const ratio = Math.max(0, Math.min(1, (svgX - PAD_LEFT) / plotWidth));
    const targetTs = fromMs + ratio * timeSpan;
    const nearest = findNearestPointIndex(points, targetTs);
    onHoverIndex(nearest);
  };

  return (
    <div className="mc-panel-sub p-3 flex flex-col gap-2 min-w-0">
      <div className="flex items-start justify-between gap-2 flex-wrap">
        <div className="min-w-0">
          <div className="flex items-center gap-2 flex-wrap">
            <h3 className="text-xs font-semibold text-[#e8ece1]">{title}</h3>
            {subtitle && (
              <span className="text-[10px] font-mono-code text-[#8e9988]">{subtitle}</span>
            )}
          </div>
          <div className="mt-1 flex items-center gap-3 flex-wrap text-[10px] font-mono-code text-[#a4ad9f]">
            {series.map((s) => (
              <span key={s.id} className="inline-flex items-center gap-1.5">
                <span
                  className="inline-block w-2.5 h-0.5"
                  style={{
                    backgroundColor: s.dashed ? 'transparent' : s.color,
                    borderTop: s.dashed ? `2px dashed ${s.color}` : undefined,
                  }}
                />
                <span>{s.label}</span>
              </span>
            ))}
          </div>
        </div>
        {headerRight && (
          <div className="text-[10px] font-mono-code tabular-nums text-[#cad8c2] text-right">
            {headerRight}
          </div>
        )}
      </div>

      <div className="relative border border-black bg-[#121510]">
        <svg
          viewBox={`0 0 ${VIEW_WIDTH} ${VIEW_HEIGHT}`}
          className="block w-full h-auto select-none touch-none"
          role="img"
          aria-label={title}
          onPointerMove={handlePointerMove}
          onPointerLeave={() => onHoverIndex(null)}
        >
          {/* Horizontal gridlines + Y-axis labels */}
          {leftDomain.ticks.map((tickVal, idx) => {
            const ratio = idx / (leftDomain.ticks.length - 1);
            const y = PAD_TOP + plotHeight * (1 - ratio);
            const rightTickVal = rightDomain ? rightDomain.ticks[idx] : null;
            return (
              <g key={`grid-${idx}`}>
                <line
                  x1={PAD_LEFT}
                  x2={VIEW_WIDTH - padRight}
                  y1={y}
                  y2={y}
                  stroke={idx === 0 ? '#323a2e' : '#222820'}
                  strokeWidth={1}
                  strokeDasharray={idx === 0 ? undefined : '2 3'}
                />
                <text
                  x={PAD_LEFT - 6}
                  y={y + 3}
                  textAnchor="end"
                  fill="#8e9988"
                  fontSize={9}
                  fontFamily="JetBrains Mono, monospace"
                >
                  {formatLeftTick(tickVal)}
                </text>
                {hasRightAxis && rightTickVal !== null && formatRightTick && (
                  <text
                    x={VIEW_WIDTH - padRight + 6}
                    y={y + 3}
                    textAnchor="start"
                    fill="#9e8c57"
                    fontSize={9}
                    fontFamily="JetBrains Mono, monospace"
                  >
                    {formatRightTick(rightTickVal)}
                  </text>
                )}
              </g>
            );
          })}

          {/* X-axis labels */}
          {xTicks.map((tick, idx) => (
            <text
              key={`xtick-${idx}`}
              x={tick.x}
              y={VIEW_HEIGHT - 6}
              textAnchor={idx === 0 ? 'start' : idx === xTicks.length - 1 ? 'end' : 'middle'}
              fill="#788374"
              fontSize={9}
              fontFamily="JetBrains Mono, monospace"
            >
              {tick.label}
            </text>
          ))}

          {/* Series areas & lines */}
          {renderedSeries.map(({ spec, segments }) => (
            <g key={spec.id}>
              {spec.areaFill &&
                segments.map((seg, segIdx) => {
                  const areaD = segmentToAreaPath(seg, baselineY, spec.step);
                  return areaD ? (
                    <path
                      key={`${spec.id}-area-${segIdx}`}
                      d={areaD}
                      fill={spec.areaFill}
                      stroke="none"
                    />
                  ) : null;
                })}
              {segments.map((seg, segIdx) =>
                seg.length === 1 ? (
                  <rect
                    key={`${spec.id}-pt-${segIdx}`}
                    x={seg[0].x - 2}
                    y={seg[0].y - 2}
                    width={4}
                    height={4}
                    fill={spec.color}
                  />
                ) : (
                  <path
                    key={`${spec.id}-line-${segIdx}`}
                    d={segmentToLinePath(seg, spec.step)}
                    fill="none"
                    stroke={spec.color}
                    strokeWidth={spec.dashed ? 1.25 : 1.75}
                    strokeDasharray={spec.dashed ? '4 3' : undefined}
                    strokeLinejoin="miter"
                  />
                ),
              )}
            </g>
          ))}

          {/* Interactive hover crosshair & active markers */}
          {hoverX !== null && hoveredPoint && (
            <g pointerEvents="none">
              <line
                x1={hoverX}
                x2={hoverX}
                y1={PAD_TOP}
                y2={baselineY}
                stroke="#5fd4f0"
                strokeWidth={1}
                strokeDasharray="3 2"
                opacity={0.75}
              />
              {renderedSeries.map(({ spec, domain }) => {
                const v = spec.getValue(hoveredPoint);
                if (typeof v !== 'number' || !Number.isFinite(v)) return null;
                const ratio = (v - domain.min) / Math.max(domain.max - domain.min, 1e-6);
                const y = PAD_TOP + plotHeight * (1 - Math.max(0, Math.min(1, ratio)));
                return (
                  <rect
                    key={`hover-dot-${spec.id}`}
                    x={hoverX - 3}
                    y={y - 3}
                    width={6}
                    height={6}
                    fill={spec.color}
                    stroke="#10120f"
                    strokeWidth={1.5}
                  />
                );
              })}
            </g>
          )}
        </svg>

        {!hasAnyData && (
          <div className="pointer-events-none absolute inset-0 flex items-center justify-center bg-[#121510]/80 px-3 text-center text-[11px] font-mono-code text-[#8e9988]">
            {emptyHint}
          </div>
        )}
      </div>
    </div>
  );
};
