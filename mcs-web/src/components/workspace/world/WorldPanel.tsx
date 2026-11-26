import { useState } from 'react';
import { TerrainAction, type TerrainOpen } from './TerrainAction';
type TerrainProps = { loader?: string; initialDimension?: string; resumeAddition?: boolean; onTerrainOpen?: TerrainOpen; onManageMods?: () => void };
import { ArrowLeft, Box, Earth, FolderOpen, RefreshCw } from 'lucide-react';
import { runtimeLabel, statusInterval } from './runtime';
import { WorldMap } from './WorldMap';
import { ChunkDetails } from './ChunkDetails';
import { ChunkRenderAction } from './ChunkRenderAction';
import { coords, type Point } from './geometry';
import {
  useWorldRead,
  type Dimension,
  type Overview,
  type MapSettings,
  type WorldSettings,
} from './worldApi';
import { WorldTree } from './WorldTree';
import { WorldFileDetails } from './WorldFileDetails';
import { WorldGuardContext, useGuardRelay, type WorldGuardProps } from './WorldGuard';
import type { FileEntry } from '../files/api';
import '../files/files.css';
import './world.css';

const names: Record<string, string> = {
  'minecraft:overworld': '主世界',
  'minecraft:the_nether': '下界',
  'minecraft:the_end': '末地',
};
function EmptyWorld({ label = '暂无世界存档' }: { label?: string }) {
  return (
    <div className="world-empty" role="status">
      <Earth aria-hidden="true" size={32} />
      <span>{label}</span>
    </div>
  );
}
function DimensionView({
  base,
  files,
  dim,
  live,
  selected,
  onSelect,
  onClose,
  toolsHost,
  tileEpoch,
  onTilesUpdated,
  stopped,
  renderInstanceId,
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
  onTilesUpdated: () => void;
  stopped: boolean;
  renderInstanceId?: string;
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
        <p role="alert" className="mx-3 mt-2 flex items-center gap-2 border border-[#684333] bg-[#2b211a] px-3 py-1.5 text-xs text-[#edb49a]">
          {settings.error || '地图元数据无效'}
          <button type="button" className="ui-btn ui-btn-sm" onClick={settings.retry}>重试</button>
        </p>
      )}
      <div className="world-map-layout">
        {map && raw === undefined && !settings.error ? (
          <div className="world-empty" role="status">读取地图…</div>
        ) : (
          <WorldMap
            key={JSON.stringify(meta)}
            toolsHost={toolsHost}
            tileEpoch={tileEpoch}
            base={base}
            dim={dim}
            map={map}
            meta={meta}
            settings={meta ? raw : undefined}
            live={live}
            selected={selected}
            onSelect={onSelect}
          />
        )}
        {c ? (
          <ChunkDetails
            stopped={stopped}
            renderAction={renderInstanceId && (dim.disk_path
              ? <ChunkRenderAction instanceId={renderInstanceId} dimension={dim.id} cx={c.cx} cz={c.cz} onRendered={onTilesUpdated} />
              : <button type="button" className="ui-btn ui-btn-sm" disabled title="此地图未关联到已知存档维度">重新渲染区块</button>)}
            base={base}
            key={`${c.cx}:${c.cz}`}
            files={files}
            dim={dim}
            selection={c}
            onClose={onClose}
          />
        ) : (
          <section className="world-detail mc-panel-sub" aria-label="区块详情">
            <header>
              <h3 className="text-sm font-bold text-[#e5c158]">区块详情</h3>
            </header>
            <div className="world-detail-empty world-empty" role="status">
              <Box aria-hidden="true" size={24} />
              <span>尚未选择区块</span>
            </div>
          </section>
        )}
      </div>
    </>
  );
}
function Workspace({
  instanceId,
  instanceState,
  recoveryNeeded,
  mapProblem,
  version, loader, onTerrainOpen, onManageMods, initialDimension, resumeAddition, onGuard,
}: {
  instanceId: string;
  instanceState?: string;
  recoveryNeeded?: boolean;
  mapProblem: string;
  version: string;
} & TerrainProps & WorldGuardProps) {
  const instance = `/api/instances/${encodeURIComponent(instanceId)}`,
    base = `${instance}/world`,
    files = `${instance}/files`;
  const { register, leave } = useGuardRelay(onGuard);
  const [page, setPage] = useState<'map' | 'files'>('map');
  const status = useWorldRead<Overview>(
      mapProblem && page === 'map' ? null : `${base}/status`,
      statusInterval(instanceState),
      true,
    ),
    data = status.data;
  const [file, setFile] = useState<FileEntry>();
  const stopped =
    !recoveryNeeded &&
    !status.error &&
    data?.instance_state?.toLowerCase() === 'stopped' &&
    instanceState?.toLowerCase() === 'stopped';
  const [wanted, setWanted] = useState(initialDimension || '');
  const [selection, select] = useState<{ dimension: string; point: Point } | null>(null);
  const [toolsHost, setToolsHost] = useState<HTMLDivElement | null>(null);
  const [tileEpoch, refreshTiles] = useState(0);
  const dims = Array.isArray(data?.dimensions) ? data.dimensions : [];
  const dim =
    dims.find((d) => d.id === wanted) || dims.find((d) => d.id === 'minecraft:overworld') || dims[0];
  const settings = useWorldRead<MapSettings>(
    page === 'map' && dims.some((d) => !!d.map_name) ? `${base}/map/settings` : null,
  );
  const label = (d: Dimension) => {
    const display = Array.isArray(settings.data?.worlds)
      ? settings.data.worlds.find((w) => w?.name === d.map_name)?.display_name
      : undefined;
    return names[d.id] || (typeof display === 'string' && display.slice(0, 120)) || d.id;
  };
  const runtime = data && runtimeLabel(data, instanceState);
  return (
    <WorldGuardContext.Provider value={register}>
    <section className="world-workspace mc-panel">
      <header className="ui-page-header world-header">
        <h2 className="ui-panel-title">
          <Earth size={19} />
          世界管理
        </h2>
        {page === 'map' && dim && (
          <label className="world-dimension" title={dim.id}>
            <span className="text-xs text-[#9aa695]">维度</span>
            <select
              aria-label="维度"
              className="mc-select"
              value={dim.id}
              onChange={(e) => {
                const id = e.target.value;
                leave(() => { select(null); setWanted(id); });
              }}
            >
              {dims.map((d) => (
                <option key={d.id} value={d.id}>
                  {label(d)}
                </option>
              ))}
            </select>
          </label>
        )}
        <div className="world-actions">
          {page === 'map' && !mapProblem && data && !status.error && onTerrainOpen && onManageMods && (
            <TerrainAction instanceId={instanceId} loader={loader || ''} version={version} data={data}
              dimension={dim?.id || ''} hasMap={Boolean(dim?.map_name && data.data_ready)}
              blocked={recoveryNeeded ? '恢复实例后可启用底图' : ![instanceState, data.instance_state].every(s => ['stopped', 'crashed'].includes(s?.toLowerCase() || '')) ? '停服后可启用底图' : undefined}
              resume={resumeAddition} onOpen={onTerrainOpen} manage={onManageMods} />
          )}
          <div ref={setToolsHost} />
          <button
            className="mc-btn mc-btn-gray ui-btn ui-btn-icon"
            aria-label={page === 'map' ? '刷新世界和地图' : '刷新世界文件'}
            title={page === 'map' ? '刷新世界和地图' : '刷新世界文件'}
            onClick={() => leave(() => {
              status.retry();
              refreshTiles(Date.now());
              if (page === 'files') setFile(undefined);
            })}
          >
            <RefreshCw size={15} />
          </button>
          <button
            type="button"
            className="ui-btn world-page-switch"
            onClick={() => leave(() => setPage(page === 'map' ? 'files' : 'map'))}
          >
            {page === 'map' ? (
              <>
                <FolderOpen size={15} />
                其他数据管理
              </>
            ) : (
              <>
                <ArrowLeft size={15} />
                返回
              </>
            )}
          </button>
        </div>
      </header>
      <div className="world-content">
        {data && status.error && (
          <p role="alert">
            {status.error} <button onClick={status.retry}>重试</button>
          </p>
        )}
        {mapProblem && page === 'map' ? (
          <div className="world-empty" role="status">
            {mapProblem}
          </div>
        ) : !data ? (
          <p role={status.error ? 'alert' : 'status'}>{status.error || '读取中…'}</p>
        ) : page === 'files' ? (
          data.world_root === 'world' ? (
            <div className="world-layout world-files-layout">
              <WorldTree key={tileEpoch} base={files} root="world" selected={file?.path} onSelect={next => leave(() => setFile(next))} />
              {file ? (
                <WorldFileDetails key={file.path} files={files} base={base} file={file} stopped={stopped} />
              ) : (
                <div className="world-empty" role="status">
                  选择文件以查看内容
                </div>
              )}
            </div>
          ) : (
            <EmptyWorld />
          )
        ) : dim ? (
          <DimensionView
            key={dim.id}
            base={base}
            files={files}
            dim={dim}
            selected={selection?.dimension === dim.id ? selection.point : null}
            onSelect={(point) => leave(() => select({ dimension: dim.id, point }))}
            onClose={() => select(null)}
            toolsHost={toolsHost}
            tileEpoch={tileEpoch}
            onTilesUpdated={() => {
              status.retry();
              refreshTiles(Date.now());
            }}
            stopped={stopped}
            renderInstanceId={!recoveryNeeded && !status.error && runtime === '运行中' ? instanceId : undefined}
            live={runtime === '运行中' || runtime === '本次已发布'}
          />
        ) : (
          <EmptyWorld label={data.world_root === 'world' ? '暂无维度数据' : '暂无世界存档'} />
        )}
        {data?.incomplete && <small>发现结果不完整</small>}
      </div>
    </section>
    </WorldGuardContext.Provider>
  );
}
export default function WorldPanel({
  instanceId,
  version,
  instanceState,
  recoveryNeeded,
  onGuard,
  ...terrain
}: {
  instanceId: string;
  version: string;
  instanceState?: string;
  recoveryNeeded?: boolean;
} & WorldGuardProps & TerrainProps) {
  const v = /^(\d+)\.(\d+)(?:\.\d+)?$/.exec(version || '');
  const mapProblem = !v
    ? '未识别稳定版游戏版本'
    : Number(v[1]) < 1 || (Number(v[1]) === 1 && Number(v[2]) < 20)
      ? `地图需要 Minecraft Java 1.20 或以上（当前 ${version}）`
      : '';
  return (
    <Workspace
        onGuard={onGuard}
        {...terrain} version={version}
        mapProblem={mapProblem}
        key={instanceId}
        instanceId={instanceId}
        instanceState={instanceState}
        recoveryNeeded={recoveryNeeded}
    />
  );
}
