import type {
  MetricsDimension,
  MetricsHistoryPoint,
  MetricsHistoryWindow,
} from './types.ts';

/** Canonical display order for the three vanilla dimensions. */
export const VANILLA_ORDER = ['overworld', 'the_nether', 'the_end'] as const;
export type VanillaKey = (typeof VANILLA_ORDER)[number];

/** Fallback labels/icons in case the backend omitted them for a known key. */
export const VANILLA_META: Record<VanillaKey, { label: string; icon: string }> = {
  overworld: { label: '主世界', icon: 'grass_block' },
  the_nether: { label: '下界', icon: 'netherrack' },
  the_end: { label: '末地', icon: 'end_stone' },
};

export interface MetricsWindowMeta {
  id: MetricsHistoryWindow;
  label: string;
  durationMs: number;
}

export const METRICS_WINDOWS: readonly MetricsWindowMeta[] = [
  { id: '15m', label: '15 分钟', durationMs: 15 * 60_000 },
  { id: '1h', label: '1 小时', durationMs: 60 * 60_000 },
  { id: '6h', label: '6 小时', durationMs: 6 * 60 * 60_000 },
  { id: '24h', label: '24 小时', durationMs: 24 * 60 * 60_000 },
] as const;

/** Formats a byte count as MB/GB; returns null when the value is unusable. */
export function formatBytes(bytes: number | null | undefined): string | null {
  if (typeof bytes !== 'number' || !Number.isFinite(bytes) || bytes < 0) return null;
  const mb = bytes / (1024 * 1024);
  if (mb >= 1024) return `${(mb / 1024).toFixed(2)} GB`;
  return `${mb.toFixed(1)} MB`;
}

/** Compact axis label for memory values (bytes -> "512M" or "2.0G"). */
export function formatBytesAxis(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0';
  const mb = bytes / (1024 * 1024);
  if (mb >= 1024) {
    const gb = mb / 1024;
    return gb >= 10 ? `${gb.toFixed(0)}G` : `${gb.toFixed(1)}G`;
  }
  return `${Math.round(mb)}M`;
}

/** Short qualitative reading of TPS, shown only alongside the real number. */
export function tpsHint(tps: number): string {
  if (tps >= 19.5) return '流畅';
  if (tps >= 15) return '尚可';
  if (tps >= 10) return '偏慢';
  return '卡顿';
}

/** Formats a reported stat, or an honest em dash when the bridge omitted it. */
export function dimensionStat(value: number | null | undefined): string {
  return typeof value === 'number' && Number.isFinite(value)
    ? value.toLocaleString('en-US')
    : '—';
}

/** Resolves a display label, falling back to the raw id — never invented. */
export function dimensionLabel(dimension: MetricsDimension): string {
  if (dimension.known === true && typeof dimension.label === 'string' && dimension.label) {
    return dimension.label;
  }
  if (dimension.known === true && dimension.key && dimension.key in VANILLA_META) {
    return VANILLA_META[dimension.key as VanillaKey].label;
  }
  return dimension.id || '未知维度';
}

/** Resolves an icon key for a known dimension, else null (no icon). */
export function dimensionIcon(dimension: MetricsDimension): string | null {
  if (dimension.known === true && typeof dimension.icon === 'string' && dimension.icon) {
    return dimension.icon;
  }
  if (dimension.known === true && dimension.key && dimension.key in VANILLA_META) {
    return VANILLA_META[dimension.key as VanillaKey].icon;
  }
  return null;
}

/** Splits reported dimensions into canonical vanilla order + everything else. */
export function splitDimensions(dimensions: MetricsDimension[]): {
  vanilla: MetricsDimension[];
  other: MetricsDimension[];
} {
  const picked = new Set<MetricsDimension>();
  const vanilla = VANILLA_ORDER.map((key) => {
    // Prefer canonical `minecraft:` id if multiple dimensions ever claim the same vanilla key.
    const matches = dimensions.filter((dim) => dim.known === true && dim.key === key);
    const chosen =
      matches.find((dim) => (dim.id ?? '').trim().toLowerCase().startsWith('minecraft:')) ??
      matches[0];
    if (chosen) picked.add(chosen);
    return chosen;
  }).filter((dim): dim is MetricsDimension => Boolean(dim));
  const other = dimensions.filter((dim) => !picked.has(dim));
  return { vanilla, other };
}

function pad2(n: number): string {
  return n < 10 ? `0${n}` : `${n}`;
}

/** Formats an axis timestamp for the selected history window (local time). */
export function formatAxisTime(tsMs: number, window: MetricsHistoryWindow): string {
  const d = new Date(tsMs);
  if (Number.isNaN(d.getTime())) return '—';
  const hh = pad2(d.getHours());
  const mm = pad2(d.getMinutes());
  if (window === '15m') {
    const ss = pad2(d.getSeconds());
    return `${hh}:${mm}:${ss}`;
  }
  return `${hh}:${mm}`;
}

/** Formats a full readout timestamp for hover inspection (MM-DD HH:mm:ss). */
export function formatReadoutTime(tsMs: number): string {
  const d = new Date(tsMs);
  if (Number.isNaN(d.getTime())) return '—';
  return `${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
}

/** Human label for canonical snake_case instance state from history points. */
export function formatHistoryState(state: string): string {
  switch (state.toLowerCase()) {
    case 'running':
      return '运行中';
    case 'starting':
      return '启动中';
    case 'stopping':
      return '停止中';
    case 'stopped':
      return '已停止';
    case 'crashed':
      return '已崩溃';
    default:
      return state || '未知';
  }
}

export interface YDomainOptions {
  min?: number;
  max?: number;
  floorZero?: boolean;
  minSpan?: number;
  headroomRatio?: number;
  integer?: boolean;
}

export interface YDomain {
  min: number;
  max: number;
  ticks: number[];
}

/**
 * Computes a clean Y-axis domain and 4 evenly spaced tick values.
 * Handles empty, all-null, flat, and fixed-bound series gracefully.
 */
export function computeYDomain(
  values: Array<number | null | undefined>,
  options: YDomainOptions = {},
): YDomain {
  const {
    min: fixedMin,
    max: fixedMax,
    floorZero = true,
    minSpan = 1,
    headroomRatio = 0.12,
    integer = false,
  } = options;

  const valid = values.filter((v): v is number => typeof v === 'number' && Number.isFinite(v));

  let lo = fixedMin !== undefined ? fixedMin : valid.length > 0 ? Math.min(...valid) : 0;
  let hi = fixedMax !== undefined ? fixedMax : valid.length > 0 ? Math.max(...valid) : minSpan;

  if (floorZero && fixedMin === undefined) {
    lo = Math.min(0, lo);
  }

  if (fixedMax === undefined) {
    if (valid.length === 0) {
      hi = Math.max(lo + minSpan, minSpan);
    } else if (hi - lo < minSpan) {
      hi = lo + minSpan;
    } else {
      hi = hi + (hi - lo) * headroomRatio;
    }
    if (integer) {
      hi = Math.max(lo + Math.max(1, Math.ceil(minSpan)), Math.ceil(hi));
    }
  }

  if (hi <= lo) {
    hi = lo + Math.max(minSpan, 1);
  }

  const step = (hi - lo) / 3;
  const ticks = [lo, lo + step, lo + step * 2, hi].map((t) =>
    integer ? Math.round(t) : Number(t.toFixed(4)),
  );

  return { min: lo, max: hi, ticks };
}

export interface ChartPointCoord {
  index: number;
  x: number;
  y: number;
  value: number;
}

/**
 * Maps a series of points into continuous SVG coordinate segments.
 * Splits whenever a value is null/non-finite OR the gap between adjacent samples
 * exceeds `gapThresholdMs`, preventing misleading lines across offline periods.
 */
export function buildSeriesSegments(
  points: readonly MetricsHistoryPoint[],
  getValue: (p: MetricsHistoryPoint) => number | null | undefined,
  xScale: (tsMs: number) => number,
  yScale: (val: number) => number,
  gapThresholdMs: number,
): ChartPointCoord[][] {
  const segments: ChartPointCoord[][] = [];
  let current: ChartPointCoord[] = [];
  let prevTs: number | null = null;

  for (let i = 0; i < points.length; i += 1) {
    const point = points[i];
    const value = getValue(point);
    if (typeof value !== 'number' || !Number.isFinite(value)) {
      if (current.length > 0) {
        segments.push(current);
        current = [];
      }
      prevTs = null;
      continue;
    }

    if (prevTs !== null && gapThresholdMs > 0 && point.timestamp_ms - prevTs > gapThresholdMs) {
      if (current.length > 0) {
        segments.push(current);
        current = [];
      }
    }

    current.push({
      index: i,
      x: xScale(point.timestamp_ms),
      y: yScale(value),
      value,
    });
    prevTs = point.timestamp_ms;
  }

  if (current.length > 0) {
    segments.push(current);
  }

  return segments;
}

/** Converts a coordinate segment into an SVG path `d` attribute string. */
export function segmentToLinePath(segment: readonly ChartPointCoord[], step = false): string {
  if (segment.length === 0) return '';
  if (segment.length === 1) {
    const p = segment[0];
    return `M${p.x.toFixed(1)} ${p.y.toFixed(1)}`;
  }
  const parts: string[] = [`M${segment[0].x.toFixed(1)} ${segment[0].y.toFixed(1)}`];
  for (let i = 1; i < segment.length; i += 1) {
    const prev = segment[i - 1];
    const curr = segment[i];
    if (step) {
      parts.push(`H${curr.x.toFixed(1)} V${curr.y.toFixed(1)}`);
    } else {
      parts.push(`L${curr.x.toFixed(1)} ${curr.y.toFixed(1)}`);
    }
    void prev;
  }
  return parts.join(' ');
}

/** Converts a coordinate segment (>= 2 points) into a closed area fill path. */
export function segmentToAreaPath(
  segment: readonly ChartPointCoord[],
  baselineY: number,
  step = false,
): string {
  if (segment.length < 2) return '';
  const line = segmentToLinePath(segment, step);
  const first = segment[0];
  const last = segment[segment.length - 1];
  return `${line} L${last.x.toFixed(1)} ${baselineY.toFixed(1)} L${first.x.toFixed(1)} ${baselineY.toFixed(1)} Z`;
}

/**
 * Finds the index of the history point whose timestamp is closest to `targetTsMs`.
 * Returns null if `points` is empty.
 */
export function findNearestPointIndex(
  points: readonly MetricsHistoryPoint[],
  targetTsMs: number,
): number | null {
  if (points.length === 0 || !Number.isFinite(targetTsMs)) return null;
  if (points.length === 1) return 0;

  let lo = 0;
  let hi = points.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (points[mid].timestamp_ms < targetTsMs) {
      lo = mid + 1;
    } else {
      hi = mid;
    }
  }

  if (lo === 0) return 0;
  const prev = points[lo - 1];
  const curr = points[lo];
  return Math.abs(targetTsMs - prev.timestamp_ms) <= Math.abs(curr.timestamp_ms - targetTsMs)
    ? lo - 1
    : lo;
}

export interface SeriesSummary {
  count: number;
  min: number | null;
  max: number | null;
  avg: number | null;
  latest: number | null;
}

/** Computes min / max / avg / latest for a nullable numeric series. */
export function summarizeSeries(values: Array<number | null | undefined>): SeriesSummary {
  let count = 0;
  let min = Infinity;
  let max = -Infinity;
  let sum = 0;
  let latest: number | null = null;

  for (const v of values) {
    if (typeof v !== 'number' || !Number.isFinite(v)) continue;
    count += 1;
    if (v < min) min = v;
    if (v > max) max = v;
    sum += v;
    latest = v;
  }

  if (count === 0) {
    return { count: 0, min: null, max: null, avg: null, latest: null };
  }
  return {
    count,
    min,
    max,
    avg: sum / count,
    latest,
  };
}
