import { useState } from 'react';
import { Earth, RefreshCw } from 'lucide-react';
import { runtimeLabel, statusInterval } from './runtime';
import { WorldMap } from './WorldMap';
import { ChunkDetails } from './ChunkDetails';
import { coords, type Point } from './geometry';
import {
  useWorldRead,
  type Dimension,
  type Overview,
  type MapSettings,
  type WorldSettings,
} from './worldApi';
import '../files/files.css';
import './world.css';

const names: Record<string, string> = {
  'minecraft:overworld': '主世界',
  'minecraft:the_nether': '下界',
  'minecraft:the_end': '末地',
};
function DimensionView({
  base,
  files,
  dim,
  live,
  selected,
  onSelect,
  onClose, toolsHost, tileEpoch,
}: {
  base: string;
  files: string;
  dim: Dimension;
  live: boolean;
  selected: Point | null;
  onSelect: (point: Point) => void;
  onClose: () => void;
  toolsHost: HTMLDivElement | null;
  tileEpoch: number;
}) {
  const mapBase = `${base}/map`,
    map = dim.map_name;
  const settings = useWorldRead<WorldSettings>(
    map ? `${mapBase}/${encodeURIComponent(map)}/settings` : null,
    live ? 30000 : 0,
  );
  const raw = settings.data;
  const meta =
    raw &&
    Number.isInteger(raw.zoom?.max) &&
    raw.zoom.max >= 0 &&
    raw.zoom.max <= 30 &&
    Number.isFinite(raw.spawn?.x) &&
    Number.isFinite(raw.spawn?.z)
      ? {
          min_zoom: 0,
          max_zoom: raw.zoom.max,
          default_zoom: raw.zoom.def,
          extra_zoom: raw.zoom.extra,
          spawn_x: raw.spawn.x,
          spawn_z: raw.spawn.z,
        }
      : null;
  const c = selected && coords(selected);
  return (
    <>
      {(settings.error || (raw !== undefined && !meta)) && (
        <p role="alert">
          {settings.error || '地图元数据无效'} <button onClick={settings.retry}>重试</button>
        </p>
      )}
      <div className="world-map-layout">
      {map && raw === undefined && !settings.error ? (
        <p role="status">读取地图…</p>
      ) : (
        <WorldMap
          key={JSON.stringify(meta)}
          toolsHost={toolsHost}
          tileEpoch={tileEpoch}
          base={mapBase}
          map={map}
          meta={meta}
          settings={meta ? raw : undefined}
          live={live}
          selected={selected}
          onSelect={onSelect}
        />
      )}
      {c ? (
        <ChunkDetails base={base} key={`${c.rx}:${c.rz}`} files={files} dim={dim} selection={c} onClose={onClose} />
      ) : (
        <section className="world-detail mc-panel-sub" aria-label="区块详情">
          <h3 className="font-pixel">区块详情</h3>
          <div className="world-detail-empty">
            <p>尚未选择区块</p>
            <p>点击地图上的区块，查看它的坐标、所属 Region 和存档记录。</p>
            <p>也可以聚焦地图，用方向键平移，按 Enter 选择中心区块。</p>
          </div>
        </section>
      )}
      </div>
    </>
  );
}
function Workspace({ instanceId, instanceState }: { instanceId: string; instanceState?: string }) {
  const instance = `/api/instances/${encodeURIComponent(instanceId)}`,
    base = `${instance}/world`,
    files = `${instance}/files`;
  const status = useWorldRead<Overview>(`${base}/status`, statusInterval(instanceState)),
    data = status.data;
  const [wanted, setWanted] = useState('');
  const [selection, select] = useState<{ dimension: string; point: Point } | null>(null);
  const [toolsHost, setToolsHost] = useState<HTMLDivElement | null>(null);
  const [tileEpoch, refreshTiles] = useState(0);
  const dims = Array.isArray(data?.dimensions) ? data.dimensions : [];
  const dim =
    dims.find((d) => d.id === wanted) || dims.find((d) => d.id === 'minecraft:overworld') || dims[0];
  const settings = useWorldRead<MapSettings>(dims.some((d) => !!d.map_name) ? `${base}/map/settings` : null);
  const label = (d: Dimension) => {
    const display = Array.isArray(settings.data?.worlds)
      ? settings.data.worlds.find((w) => w?.name === d.map_name)?.display_name
      : undefined;
    return names[d.id] || (typeof display === 'string' && display.slice(0, 120)) || d.id;
  };
  const runtime = data && runtimeLabel(data, instanceState);
  return (
    <section className="world-workspace mc-panel">
      <header className="ui-page-header world-header">
        <h2 className="ui-panel-title"><Earth size={19} />世界管理</h2>
        {dim && <label className="world-dimension">
          维度 <select aria-label="维度" className="mc-input" value={dim.id} onChange={(e) => { select(null); setWanted(e.target.value); }}>
            {dims.map(d => <option key={d.id} value={d.id}>{label(d)}</option>)}
          </select>
          <code>{dim.id}</code>
        </label>}
        <div className="world-actions">
          <div ref={setToolsHost} />
          <button className="mc-btn mc-btn-gray ui-btn ui-btn-icon" aria-label="刷新世界和地图" title="刷新世界和地图" onClick={() => { status.retry(); refreshTiles(Date.now()); }}>
            <RefreshCw size={15} />
          </button>
        </div>
      </header>
      <div className="world-content">
        {!data ? <p role={status.error ? 'alert' : 'status'}>{status.error || '读取中…'}</p> : dim ? (
          <DimensionView key={dim.id} base={base} files={files} dim={dim}
            selected={selection?.dimension === dim.id ? selection.point : null}
            onSelect={point => select({ dimension: dim.id, point })} onClose={() => select(null)}
            toolsHost={toolsHost} tileEpoch={tileEpoch} live={runtime === '运行中' || runtime === '本次已发布'} />
        ) : <p>未发现维度</p>}
        {data?.incomplete && <small>发现结果不完整</small>}
      </div>
    </section>
  );
}
export default function WorldPanel({
  instanceId,
  version,
  instanceState,
}: {
  instanceId: string;
  version: string;
  instanceState?: string;
}) {
  const v = /^(\d+)\.(\d+)(?:\.\d+)?$/.exec(version || '');
  if (!v || Number(v[1]) < 1 || (Number(v[1]) === 1 && Number(v[2]) < 20))
    return (
      <section className="mc-panel world-workspace">
        <header className="ui-page-header"><h2 className="ui-panel-title"><Earth size={19} />世界管理</h2></header>
        <div className="world-content" role="status">
          {!v ? '未识别稳定版游戏版本' : `需要 Minecraft Java 1.20 或以上（当前 ${version}）`}
        </div>
      </section>
    );
  return (
    <Workspace key={`${instanceId}:${instanceState}`} instanceId={instanceId} instanceState={instanceState} />
  );
}
