import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Crosshair, Maximize2, Minus, Plus } from 'lucide-react';
import { coords, limit, projection, type Camera, type Point } from './geometry';
import type { Dimension, MapMeta, WorldSettings } from './worldApi';
import { RegionMask, type RegionIndexSummary } from './RegionMask';
import { fitRegionsCamera, visibleRegionBounds } from './occupancy';
import { TileLayer, tileUrl } from './TileLayer';
import { MapOverlays } from './MapOverlays';

const BORDER = 30_000_000;
function saneZoom(value: number | undefined, fallback: number) {
  return Number.isFinite(value) ? limit(Math.floor(value!), 0, 30) : fallback;
}
const within = (n: number) => (Number.isFinite(n) ? limit(n, -BORDER, BORDER) : 0);
function MapSwitch({
  label,
  checked,
  onChange,
}: {
  label: string;
  checked: boolean;
  onChange: (value: boolean) => void;
}) {
  return (
    <label className="inline-flex cursor-pointer gap-2 items-center self-center font-bold">
      <span className="relative inline-flex">
        <input
          role="switch"
          className="peer absolute inset-0 z-10 size-full cursor-pointer opacity-0"
          type="checkbox"
          checked={checked}
          onChange={(e) => onChange(e.target.checked)}
        />
        <span className="h-6 w-11 border-2 border-black bg-[#464c40] peer-checked:bg-[#548a3f] peer-focus-visible:outline-2 peer-focus-visible:outline-white" />
        <span className="pointer-events-none absolute left-1 top-1 size-4 bg-[#e3eadb] transition-transform peer-checked:translate-x-5" />
      </span>
      {label}
    </label>
  );
}
export function WorldMap({
  base,
  dim,
  map,
  settings,
  live,
  meta,
  selected,
  onSelect,
  toolsHost,
  tileEpoch,
}: {
  base: string;
  dim: Dimension;
  map: string | null;
  settings?: WorldSettings;
  live: boolean;
  meta: MapMeta | null;
  selected: Point | null;
  toolsHost: HTMLDivElement | null;
  tileEpoch: number;
  onSelect: (p: Point) => void;
}) {
  const mapBase = `${base}/map`;
  const [coverage, setCoverage] = useState(!map && Boolean(dim.disk_path));
  const tileBase = `${mapBase}/${encodeURIComponent(map || '')}/tiles`;
  const [missing, setMissing] = useState<Set<string>>(() => new Set());
  useEffect(() => {
    setMissing(new Set());
  }, [tileEpoch, map]);
  const onMissing = useCallback((url: string, absent: boolean) => {
    setMissing((previous) => {
      const next = new Set(previous);
      if (absent) next.add(url);
      else next.delete(url);
      return next;
    });
  }, []);
  const min = meta ? saneZoom(meta.min_zoom, 0) : -3,
    max = Math.max(0, saneZoom(meta?.max_zoom, 4));
  const ceiling = max + Math.min(saneZoom(meta?.extra_zoom, 2), 8);
  const spawn = {
    x: within(meta?.spawn_x ?? 0),
    z: within(meta?.spawn_z ?? 0),
    zoom: limit(saneZoom(meta?.default_zoom, max), min, ceiling),
  };
  const [camera, setCamera] = useState<Camera>(spawn),
    [size, setSize] = useState({ w: 0, h: 0 });
  const [hover, setHover] = useState<Point | null>(null),
    [grid, setGrid] = useState(true);
  const [regionSummary, setRegionSummary] = useState<RegionIndexSummary | null>(null);
  const ref = useRef<HTMLDivElement>(null),
    drag = useRef<{ id: number; x: number; y: number; camera: Camera; moved: boolean } | null>(null);
  const patternId = useId(),
    g = useMemo(() => projection(camera, max, size.w, size.h), [camera, max, size]);
  const bounds = useMemo(
    () => visibleRegionBounds(g.left, g.top, size.w, size.h, g.scale),
    [g.left, g.top, size.w, size.h, g.scale],
  );
  const regionsPerTile = 2 ** (max - g.native);
  const isTileAbsent = useCallback(
    (rx: number, rz: number) =>
      !map ||
      missing.has(
        tileUrl(
          tileBase,
          g.native,
          Math.floor(rx / regionsPerTile),
          Math.floor(rz / regionsPerTile),
          tileEpoch,
        ),
      ),
    [map, missing, tileBase, g.native, regionsPerTile, tileEpoch],
  );
  useEffect(() => {
    if (!coverage || !dim.disk_path) setRegionSummary(null);
  }, [coverage, dim.disk_path]);
  // Start at a legible detail level (at least 8px per chunk) without overriding
  // subsequent wheel zoom.
  function spawnCamera() {
    let zoom = spawn.zoom;
    while (zoom < ceiling && 2 ** (zoom - max) < 0.5) {
      zoom++;
    }
    return { ...spawn, zoom };
  }
  useLayoutEffect(() => {
    const view = ref.current!;
    let framed = false;
    const update = () => {
      const w = view.clientWidth,
        h = view.clientHeight;
      setSize({ w, h });
      if (!framed && w > 0 && h > 0) {
        framed = true;
        setCamera(spawnCamera());
      }
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(view);
    return () => observer.disconnect();
  }, []);
  // Anchor wheel zoom at the pointer. Native non-passive handler keeps scrolling inside the map.
  useEffect(() => {
    const view = ref.current!;
    function wheel(e: WheelEvent) {
      e.preventDefault();
      if (!e.deltaY) return;
      const rect = view.getBoundingClientRect(),
        dx = e.clientX - rect.left - view.clientWidth / 2,
        dz = e.clientY - rect.top - view.clientHeight / 2;
      setCamera((c) => {
        const zoom = limit(c.zoom - Math.sign(e.deltaY), min, ceiling);
        const change = 2 ** (max - c.zoom) - 2 ** (max - zoom);
        return { zoom, x: within(c.x + dx * change), z: within(c.z + dz * change) };
      });
    }
    view.addEventListener('wheel', wheel, { passive: false });
    return () => view.removeEventListener('wheel', wheel);
  }, [max, min, ceiling]);
  const worldAt = (e: React.PointerEvent) => {
    const r = ref.current!.getBoundingClientRect();
    const p = g.world(e.clientX - r.left, e.clientY - r.top);
    return { x: within(p.x), z: within(p.z) };
  };
  const zoomBy = (d: number) => setCamera((c) => ({ ...c, zoom: limit(c.zoom + d, min, ceiling) }));
  const cur = coords(hover || camera),
    sel = selected && coords(selected);
  function gridLayer(step: number, color: string) {
    const pixels = step * g.scale;
    if (pixels < (step === 512 ? 5 : 9)) return null;
    const id = `${patternId}-${step}`;
    return (
      <g key={step}>
        <defs>
          <pattern
            id={id}
            x={(-g.left * g.scale) % pixels}
            y={(-g.top * g.scale) % pixels}
            width={pixels}
            height={pixels}
            patternUnits="userSpaceOnUse"
          >
            <path
              d={`M0 ${pixels} V0 H${pixels}`}
              fill="none"
              stroke={color}
              strokeWidth={step === 512 ? (pixels < 16 ? 1 : 2) : 1}
            />
          </pattern>
        </defs>
        <rect width="100%" height="100%" fill={`url(#${id})`} />
      </g>
    );
  }
  return (
    <section className="world-map-shell mc-panel-sub">
      {toolsHost &&
        createPortal(
          <div className="world-map-tools">
            <MapSwitch label="网格" checked={grid} onChange={setGrid} />
            <MapSwitch label="区块分布" checked={coverage} onChange={setCoverage} />
            <button
              type="button"
              aria-label="出生点"
              title="回到出生点"
              className="ui-btn ui-btn-sm ui-btn-icon"
              onClick={() => setCamera(spawnCamera())}
            >
              <Crosshair size={14} />
            </button>
            {regionSummary?.extent && (
              <button
                type="button"
                aria-label="适配已保存区域"
                title={`适配全部 ${regionSummary.extent.count} 个已保存区域`}
                className="ui-btn ui-btn-sm ui-btn-icon"
                onClick={() => {
                  if (!regionSummary.extent || size.w <= 0 || size.h <= 0) return;
                  const next = fitRegionsCamera(
                    regionSummary.extent,
                    size.w,
                    size.h,
                    min,
                    max,
                    ceiling,
                  );
                  setCamera({ x: within(next.x), z: within(next.z), zoom: next.zoom });
                }}
              >
                <Maximize2 size={14} />
              </button>
            )}
            <button
              type="button"
              aria-label="缩小"
              title="缩小 (-)"
              className="ui-btn ui-btn-sm ui-btn-icon"
              disabled={camera.zoom === min}
              onClick={() => zoomBy(-1)}
            >
              <Minus size={14} />
            </button>
            <button
              type="button"
              aria-label="放大"
              title="放大 (+)"
              className="ui-btn ui-btn-sm ui-btn-icon"
              disabled={camera.zoom === ceiling}
              onClick={() => zoomBy(1)}
            >
              <Plus size={14} />
            </button>
          </div>,
          toolsHost,
        )}
      <div
        className="world-map"
        ref={ref}
        tabIndex={0}
        role="region"
        aria-label="维度地图"
        title="拖动平移，滚轮缩放；方向键平移，Enter 选择中心区块"
        onKeyDown={(e) => {
          const step = 64 / g.scale,
            moves: Record<string, [number, number]> = {
              ArrowUp: [0, -step],
              ArrowDown: [0, step],
              ArrowLeft: [-step, 0],
              ArrowRight: [step, 0],
            };
          if (e.key === 'Enter') onSelect(camera);
          else if (e.key === '+' || e.key === '=') zoomBy(1);
          else if (e.key === '-') zoomBy(-1);
          else if (moves[e.key]) {
            const [dx, dz] = moves[e.key];
            setCamera((c) => ({ ...c, x: within(c.x + dx), z: within(c.z + dz) }));
            setHover(null);
          } else return;
          e.preventDefault();
        }}
        onPointerDown={(e) => {
          if (!e.isPrimary || e.button !== 0) return;
          e.currentTarget.focus();
          e.currentTarget.setPointerCapture(e.pointerId);
          drag.current = { id: e.pointerId, x: e.clientX, y: e.clientY, camera, moved: false };
        }}
        onPointerMove={(e) => {
          const d = drag.current;
          if (d?.id === e.pointerId) {
            const dx = e.clientX - d.x,
              dy = e.clientY - d.y;
            d.moved ||= Math.hypot(dx, dy) > 3;
            if (d.moved) {
              setCamera({
                ...d.camera,
                x: within(d.camera.x - dx / g.scale),
                z: within(d.camera.z - dy / g.scale),
              });
              setHover(null);
              return;
            }
          }
          setHover(worldAt(e));
        }}
        onPointerUp={(e) => {
          const d = drag.current;
          if (d?.id !== e.pointerId) return;
          drag.current = null;
          if (!d.moved) onSelect(worldAt(e));
        }}
        onLostPointerCapture={() => {
          drag.current = null;
        }}
        onPointerLeave={() => setHover(null)}
      >
        {meta && map && size.w > 0 && size.h > 0 && (
          <TileLayer
            coverage={coverage}
            base={tileBase}
            g={g}
            tileEpoch={tileEpoch}
            live={live}
            onMissing={onMissing}
          />
        )}
        {coverage && dim.disk_path && bounds.active && (
          <RegionMask
            key={`${dim.id}:${tileEpoch}`}
            base={base}
            id={dim.id}
            left={g.left}
            top={g.top}
            scale={g.scale}
            {...size}
            bounds={bounds}
            hasMap={Boolean(map)}
            isTileAbsent={isTileAbsent}
            onSummary={setRegionSummary}
          />
        )}
        {coverage && !dim.disk_path && <div className="world-unknown" />}
        <svg aria-hidden="true" width="100%" height="100%">
          {grid && (
            <>
              {gridLayer(16, '#c9f4ed80')}
              {gridLayer(512, '#f6ca74c0')}
            </>
          )}
          {sel && (
            <rect
              x={g.pixel({ x: sel.cx * 16, z: sel.cz * 16 }).x}
              y={g.pixel({ x: sel.cx * 16, z: sel.cz * 16 }).y}
              width={Math.max(2, 16 * g.scale)}
              height={Math.max(2, 16 * g.scale)}
              fill="none"
              stroke="#8dff78"
              strokeWidth="2"
            />
          )}
          {settings && map && (
            <MapOverlays
              base={mapBase}
              map={map}
              settings={settings}
              scale={g.scale}
              left={g.left}
              top={g.top}
              w={size.w}
              h={size.h}
              live={live}
            />
          )}
        </svg>
      </div>
      {!map && <small className="world-map-caption">暂无 squaremap 瓦片</small>}
      {coverage && (
        <aside className="world-coverage-key" aria-label="区块分布图例">
          <span data-kind="saved">已保存区块</span>
          <span data-kind="present">仅有存档</span>
          <span data-kind="empty" title="有瓦片时暗化，无瓦片时显示背景">
            无已保存区块
          </span>
          {dim.disk_path && regionSummary?.state === 'ready' && (
            <small>
              {regionSummary.extent
                ? `已发现 ${regionSummary.extent.count} 个区域文件${regionSummary.truncated ? '（已达索引上限）' : ''}`
                : '暂无已保存区域'}
            </small>
          )}
          {dim.disk_path && regionSummary?.state === 'error' && (
            <small role="status">区域目录读取失败，分布未知</small>
          )}
          {!dim.disk_path && <small>无关联存档，区块分布未知</small>}
          <details>
            <summary>其他状态</summary>
            <div className="world-coverage-states">
              <span data-kind="unknown">分布未知</span>
              <span data-kind="invalid">槽位无效</span>
              <span data-kind="loading">瓦片读取中</span>
              <span data-kind="unavailable">瓦片不可用</span>
            </div>
          </details>
        </aside>
      )}
      <footer className="world-coords">
        <span title={hover ? '指针坐标' : '中心坐标'}>
          坐标 {cur.x}, {cur.z}
        </span>
        <span>
          Chunk: {cur.cx}, {cur.cz}
        </span>
        <span>
          Region {cur.rx}, {cur.rz}
        </span>
      </footer>
    </section>
  );
}
