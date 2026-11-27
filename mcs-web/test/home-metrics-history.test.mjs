import test from 'node:test';
import assert from 'node:assert/strict';
import {
  normalizeMetricsHistory,
  normalizeBridgeStatus,
} from '../src/components/workspace/home/types.ts';
import {
  buildSeriesSegments,
  computeYDomain,
  dimensionIcon,
  dimensionLabel,
  dimensionStat,
  findNearestPointIndex,
  formatAxisTime,
  formatBytes,
  formatBytesAxis,
  formatHistoryState,
  formatReadoutTime,
  segmentToAreaPath,
  segmentToLinePath,
  splitDimensions,
  summarizeSeries,
  tpsHint,
} from '../src/components/workspace/home/metricsFormat.ts';

test('normalizeMetricsHistory parses backend schema, sorts ascending, and preserves nulls', () => {
  const raw = {
    instance_id: 'inst-1',
    window: '1h',
    resolution_ms: 30000,
    from_ms: 1700000000000,
    to_ms: 1700003600000,
    points: [
      {
        timestamp_ms: 1700000060000,
        state: 'running',
        bridge_connected: false,
        tps: null,
        mspt: null,
        online_players: null,
        heap_used_bytes: null,
        heap_max_bytes: null,
        rss_bytes: 1073741824,
        sample_count: 1,
      },
      {
        timestamp_ms: 1700000030000,
        state: 'running',
        bridge_connected: true,
        tps: 19.95,
        mspt: 4.2,
        online_players: 3,
        heap_used_bytes: 536870912,
        heap_max_bytes: 2147483648,
        rss_bytes: 1073741824,
        sample_count: 2,
      },
    ],
  };

  const parsed = normalizeMetricsHistory(raw);
  assert.ok(parsed);
  assert.equal(parsed.instance_id, 'inst-1');
  assert.equal(parsed.window, '1h');
  assert.equal(parsed.resolution_ms, 30000);
  assert.equal(parsed.points.length, 2);
  assert.equal(parsed.points[0].timestamp_ms, 1700000030000);
  assert.equal(parsed.points[0].tps, 19.95);
  assert.equal(parsed.points[0].bridge_connected, true);
  assert.equal(parsed.points[0].sample_count, 2);
  assert.equal(parsed.points[1].timestamp_ms, 1700000060000);
  assert.equal(parsed.points[1].tps, null);
  assert.equal(parsed.points[1].bridge_connected, false);
  assert.equal(parsed.points[1].rss_bytes, 1073741824);
});

test('normalizeMetricsHistory rejects malformed payloads', () => {
  assert.equal(normalizeMetricsHistory(null), null);
  assert.equal(normalizeMetricsHistory({}), null);
  assert.equal(
    normalizeMetricsHistory({ instance_id: 'a', window: '1h', from_ms: 1, to_ms: 2 }),
    null,
  );
});

test('normalizeBridgeStatus coerces booleans and trims strings', () => {
  const status = normalizeBridgeStatus({
    installed: true,
    enabled: true,
    artifact_id: '  fabric-bridge  ',
    bridge_version: '0.2.0',
    compatible: true,
    reason: '  ',
  });
  assert.ok(status);
  assert.equal(status.artifact_id, 'fabric-bridge');
  assert.equal(status.reason, null);
  assert.equal(normalizeBridgeStatus('invalid'), null);
});

test('byte and TPS formatting helpers handle edge cases', () => {
  assert.equal(formatBytes(null), null);
  assert.equal(formatBytes(-1), null);
  assert.equal(formatBytes(512 * 1024 * 1024), '512.0 MB');
  assert.equal(formatBytes(2 * 1024 * 1024 * 1024), '2.00 GB');

  assert.equal(formatBytesAxis(0), '0');
  assert.equal(formatBytesAxis(512 * 1024 * 1024), '512M');
  assert.equal(formatBytesAxis(2.5 * 1024 * 1024 * 1024), '2.5G');
  assert.equal(formatBytesAxis(16 * 1024 * 1024 * 1024), '16G');

  assert.equal(tpsHint(20), '流畅');
  assert.equal(tpsHint(18), '尚可');
  assert.equal(tpsHint(12), '偏慢');
  assert.equal(tpsHint(7.5), '卡顿');
});

test('dimension helpers split vanilla in canonical order and format stats honestly', () => {
  const dims = [
    { id: 'twilightforest:twilight_forest', known: false, loaded_chunks: 120, entities: 40, players: 1 },
    { id: 'minecraft:the_end', key: 'the_end', known: true, loaded_chunks: 0, entities: 0, players: 0 },
    { id: 'minecraft:overworld', key: 'overworld', known: true, label: '主世界', icon: 'grass_block', loaded_chunks: 1234, entities: null, players: 2 },
  ];
  const { vanilla, other } = splitDimensions(dims);
  assert.deepEqual(vanilla.map((d) => d.key), ['overworld', 'the_end']);
  assert.equal(other.length, 1);
  assert.equal(dimensionLabel(vanilla[0]), '主世界');
  assert.equal(dimensionLabel(vanilla[1]), '末地');
  assert.equal(dimensionIcon(vanilla[1]), 'end_stone');
  assert.equal(dimensionLabel(other[0]), 'twilightforest:twilight_forest');
  assert.equal(dimensionIcon(other[0]), null);
  assert.equal(dimensionStat(1234), '1,234');
  assert.equal(dimensionStat(null), '—');
});

test('computeYDomain handles fixed bounds, all-null, flat values, and integer ticks', () => {
  const fixed = computeYDomain([19.8, 20.0], { min: 0, max: 20 });
  assert.equal(fixed.min, 0);
  assert.equal(fixed.max, 20);
  assert.equal(fixed.ticks.length, 4);
  assert.equal(fixed.ticks[0], 0);
  assert.equal(fixed.ticks[3], 20);

  const empty = computeYDomain([null, null], { floorZero: true, minSpan: 50 });
  assert.equal(empty.min, 0);
  assert.equal(empty.max, 50);

  const players = computeYDomain([0, 1, 2], { floorZero: true, minSpan: 3, integer: true });
  assert.equal(players.min, 0);
  assert.ok(players.max >= 3);
  for (const t of players.ticks) {
    assert.ok(Number.isInteger(t));
  }
});

test('buildSeriesSegments splits on null values and large time gaps', () => {
  const mkPt = (ts, tps) => ({
    timestamp_ms: ts,
    state: 'running',
    bridge_connected: tps !== null,
    tps,
    mspt: null,
    online_players: null,
    heap_used_bytes: null,
    heap_max_bytes: null,
    rss_bytes: null,
    sample_count: 1,
  });

  const points = [
    mkPt(0, 20),
    mkPt(30_000, 19.5),
    mkPt(60_000, null), // bridge offline
    mkPt(90_000, 19.0),
    mkPt(300_000, 18.5), // big time gap (> 75s)
    mkPt(330_000, 19.8),
  ];

  const segments = buildSeriesSegments(
    points,
    (p) => p.tps,
    (ts) => ts / 1000,
    (v) => 100 - v,
    75_000,
  );

  assert.equal(segments.length, 3);
  assert.deepEqual(segments[0].map((c) => c.index), [0, 1]);
  assert.deepEqual(segments[1].map((c) => c.index), [3]);
  assert.deepEqual(segments[2].map((c) => c.index), [4, 5]);

  assert.equal(segmentToLinePath(segments[0]), 'M0.0 80.0 L30.0 80.5');
  assert.equal(segmentToLinePath(segments[0], true), 'M0.0 80.0 H30.0 V80.5');
  assert.equal(segmentToAreaPath(segments[1], 100), '');
  assert.equal(
    segmentToAreaPath(segments[0], 100),
    'M0.0 80.0 L30.0 80.5 L30.0 100.0 L0.0 100.0 Z',
  );
});

test('findNearestPointIndex snaps to closest timestamp', () => {
  const pts = [1000, 2000, 5000, 9000].map((timestamp_ms) => ({
    timestamp_ms,
    state: 'running',
    bridge_connected: true,
    tps: 20,
    mspt: 5,
    online_players: 0,
    heap_used_bytes: 0,
    heap_max_bytes: 0,
    rss_bytes: 0,
    sample_count: 1,
  }));

  assert.equal(findNearestPointIndex([], 1000), null);
  assert.equal(findNearestPointIndex(pts, 500), 0);
  assert.equal(findNearestPointIndex(pts, 1499), 0);
  assert.equal(findNearestPointIndex(pts, 1501), 1);
  assert.equal(findNearestPointIndex(pts, 4000), 2);
  assert.equal(findNearestPointIndex(pts, 99999), 3);
});

test('summarizeSeries computes min/max/avg/latest and handles empty series', () => {
  assert.deepEqual(summarizeSeries([null, undefined]), {
    count: 0,
    min: null,
    max: null,
    avg: null,
    latest: null,
  });

  const s = summarizeSeries([18, null, 20, 19]);
  assert.equal(s.count, 3);
  assert.equal(s.min, 18);
  assert.equal(s.max, 20);
  assert.equal(s.avg, 19);
  assert.equal(s.latest, 19);
});

test('time and state formatters produce stable readable output', () => {
  const ts = new Date(2026, 4, 15, 9, 5, 7).getTime();
  assert.equal(formatAxisTime(ts, '15m'), '09:05:07');
  assert.equal(formatAxisTime(ts, '1h'), '09:05');
  assert.equal(formatReadoutTime(ts), '05-15 09:05:07');
  assert.equal(formatHistoryState('running'), '运行中');
  assert.equal(formatHistoryState('starting'), '启动中');
  assert.equal(formatHistoryState('stopped'), '已停止');
  assert.equal(formatHistoryState('crashed'), '已崩溃');
});
