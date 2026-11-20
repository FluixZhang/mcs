import { useMemo } from 'react';
import type { Point } from './geometry';
import { useWorldRead, type WorldSettings } from './worldApi';

type Marker = {
  type: string;
  tooltip?: string;
  point?: Point;
  center?: Point;
  points?: unknown;
  radius?: number;
  radiusX?: number;
  radiusZ?: number;
  color?: string;
  fillColor?: string;
};
type Layer = { id: string; name: string; hide?: boolean; markers: Record<string, Marker> };
type Player = Point & { name: string; uuid: string; world: string; yaw?: number };
const point = (p: unknown): p is Point =>
  !!p && typeof p === 'object' && 'x' in p && 'z' in p && Number.isFinite(p.x) && Number.isFinite(p.z);
const label = (v: unknown) =>
  typeof v === 'string'
    ? v
        .slice(0, 480)
        .replace(/<[^>]*>/g, '')
        .slice(0, 80)
    : '';
const color = (v: unknown, fallback: string) =>
  typeof v === 'string' && /^#[0-9a-f]{3,8}$/i.test(v) ? v : fallback;
const number = (n: unknown): n is number => typeof n === 'number' && Number.isFinite(n) && n >= 0;
const cadence = (seconds: number | undefined) =>
  Math.max(2, Math.min(300, Number.isFinite(seconds) ? seconds! : 5)) * 1000;
/** Marker geometry is trusted only as bounded numeric data; never mount squaremap HTML, icon URLs, or arbitrary SVG attributes. */
function shape(m: Marker, title: string, scale: number) {
  if (!m || typeof m !== 'object') return null;
  const props = {
    stroke: color(m.color, '#ffcb70'),
    fill: color(m.fillColor, '#f2b652'),
    fillOpacity: 0.2,
    strokeWidth: 2,
    vectorEffect: 'non-scaling-stroke',
  };
  if (m.type === 'icon' && point(m.point))
    return (
      <g transform={`translate(${m.point.x} ${m.point.z})`}>
        <title>{title}</title>
        <g transform={`scale(${1 / scale})`} className="world-pin">
          <circle r="4" stroke="#302717" fill="#ffe18a" />
          <text x="8" y="4">
            {title}
          </text>
        </g>
      </g>
    );
  if ((m.type === 'circle' || m.type === 'ellipse') && point(m.center)) {
    const rx = m.type === 'circle' ? m.radius : m.radiusX,
      rz = m.type === 'circle' ? m.radius : m.radiusZ;
    if (number(rx) && number(rz))
      return (
        <ellipse {...props} cx={m.center.x} cy={m.center.z} rx={rx} ry={rz}>
          <title>{title}</title>
        </ellipse>
      );
  }
  if (!Array.isArray(m.points)) return null;
  if (m.type === 'rectangle' && point(m.points[0]) && point(m.points[1])) {
    const [a, b] = m.points;
    return (
      <rect
        {...props}
        x={Math.min(a.x, b.x)}
        y={Math.min(a.z, b.z)}
        width={Math.abs(a.x - b.x)}
        height={Math.abs(a.z - b.z)}
      >
        <title>{title}</title>
      </rect>
    );
  }
  if (m.type !== 'polyline' && m.type !== 'polygon') return null;
  const paths: string[] = [];
  let budget = 10000;
  function walk(list: unknown[], depth: number) {
    if (depth > 3 || !budget) return;
    const line: string[] = [];
    for (const p of list) {
      if (!budget) break;
      budget--;
      if (point(p)) line.push(`${line.length ? 'L' : 'M'}${p.x} ${p.z}`);
      else if (Array.isArray(p)) walk(p, depth + 1);
    }
    if (line.length) paths.push(line.join(' ') + (m.type === 'polygon' ? ' Z' : ''));
  }
  walk(m.points, 0);
  return (
    <path
      {...props}
      d={paths.join(' ')}
      fill={m.type === 'polyline' ? 'none' : props.fill}
      fillRule="evenodd"
    >
      <title>{title}</title>
    </path>
  );
}
export function MapOverlays({
  base,
  map,
  settings,
  scale,
  left,
  top,
  w,
  h,
  live,
}: {
  base: string;
  map: string;
  settings: WorldSettings;
  scale: number;
  left: number;
  top: number;
  w: number;
  h: number;
  live: boolean;
}) {
  const layers = useWorldRead<Layer[]>(
    `${base}/${encodeURIComponent(map)}/markers`,
    live ? cadence(settings.marker_update_interval) : 0,
  );
  const tracker = settings.player_tracker;
  const players = useWorldRead<{ players: Player[] }>(
    live && tracker?.enabled === true && !tracker.default_hidden ? `${base}/players` : null,
    cadence(tracker?.update_interval),
  );
  const markers = useMemo(() => {
    const visible: React.ReactElement[] = [];
    if (!Array.isArray(layers.data)) return visible;
    for (const l of layers.data.slice(0, 64)) {
      if (!l || l.hide || !l.markers || typeof l.markers !== 'object') continue;
      for (const [id, m] of Object.entries(l.markers)) {
        if (visible.length >= 2000) return visible;
        const element = shape(m, label(m?.tooltip) || label(l.name) || label(id), scale);
        if (element) visible.push(<g key={`${l.id}:${id}`}>{element}</g>);
      }
    }
    return visible;
  }, [layers.data, scale]);
  return (
    <>
      <g className="world-markers" transform={`scale(${scale}) translate(${-left} ${-top})`}>
        {markers}
      </g>
      {Array.isArray(players.data?.players) &&
        players.data.players.slice(0, 2048).map((p, i) => {
          if (!point(p) || p.world !== map) return null;
          const x = (p.x - left) * scale,
            y = (p.z - top) * scale;
          if (x < -100 || x > w + 100 || y < -30 || y > h + 30) return null;
          return (
            <g key={p.uuid || i} className="world-pin" transform={`translate(${x} ${y})`}>
              <path
                d="M0 7 L-5 -4 L0 -2 L5 -4 Z"
                transform={`rotate(${Number.isFinite(p.yaw) ? p.yaw : 0})`}
                stroke="#162123"
                fill="#7eefff"
              />
              {tracker?.nameplates?.enabled !== false && (
                <text x="8" y="4">
                  {label(p.name)}
                </text>
              )}
            </g>
          );
        })}
      {(layers.error || players.error) && (
        <text x="8" y="20" fill="#ffc879" fontSize="12">
          覆盖层读取失败
        </text>
      )}
    </>
  );
}
