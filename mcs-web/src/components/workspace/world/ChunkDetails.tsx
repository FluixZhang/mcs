import { useContext, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { NbtPreview } from '../files/NbtPreview';
import { validPath, type RegionResponse } from '../files/api';
import { WorldGuardContext, useGuardRelay, type WorldGuardProps } from './WorldGuard';
import { coords } from './geometry';
import { useWorldRead, type Dimension, type RegionEntry } from './worldApi';

const labels = { region: '地形 NBT', poi: '关联 POI', entities: '关联实体' } as const;
type Storage = keyof typeof labels;
const storages: Storage[] = ['region', 'poi', 'entities'];
type Props = {
  base: string;
  files: string;
  stopped: boolean;
  renderAction?: React.ReactNode;
  dim: Dimension;
  selection: ReturnType<typeof coords>;
  onClose: () => void;
};

function useStorage({ base, files, dim, selection: c }: Props, storage: Storage | null) {
  const params = new URLSearchParams({
    dimension: dim.id,
    rx: String(c.rx),
    rz: String(c.rz),
    storage: storage ?? '',
  });
  const region = useWorldRead<RegionEntry>(storage && dim.disk_path ? `${base}/region?${params}` : null);
  const name = `r.${c.rx}.${c.rz}.mca`;
  const raw = region.data;
  // Never substitute a guessed path if lookup fails, or follow another storage's entry.
  const entry =
    raw &&
    typeof raw.path === 'string' &&
    validPath(raw.path) &&
    raw.path === `${dim.disk_path}/${storage}/${name}` &&
    typeof raw.revision === 'string' &&
    raw.revision
      ? raw
      : undefined;
  const index = useWorldRead<RegionResponse>(
    entry
      ? `${files}/nbt?${new URLSearchParams({ path: entry.path, expected_revision: entry.revision })}`
      : null,
  );
  const data = index.data;
  const indexed =
    data?.kind === 'region' &&
    typeof data.snapshot === 'string' &&
    !!data.snapshot &&
    Array.isArray(data.chunks);
  const row = indexed ? data.chunks.find((ch) => ch?.slot === c.slot) : undefined;
  const error =
    (region.status !== 404 && region.error) ||
    (raw !== undefined && !entry && '区域文件信息无效') ||
    index.error ||
    (data !== undefined && !indexed && '区域索引无效') ||
    (row && row.valid !== true && (row.problem || '槽位无效'));
  const state = !dim.disk_path
    ? '无对应存档'
    : error ||
      (region.status === 404
        ? '未找到该区域文件'
        : !indexed
          ? '读取中…'
          : !row
            ? '区域文件存在，此区块槽位为空'
            : '磁盘记录');
  const retry = () => {
    region.retry();
    index.retry();
  };
  return { name, entry, snapshot: indexed ? data.snapshot : undefined, row, error, state, retry };
}

// The selected storage owns its index and NBT snapshot.
function StoragePreview({
  context,
  storage,
  record,
  onGuard,
}: {
  context: Props;
  storage: Storage;
  record: ReturnType<typeof useStorage>;
} & WorldGuardProps) {
  const { dim, files, stopped, base, selection: c } = context;
  return (
    <>
      <p className="world-status">
        磁盘存档 · {dim.id} · <code>{record.entry?.path ?? `${storage}/${record.name}`}</code> · 槽位 #
        {c.slot}
      </p>
      {storage !== 'region' && (
        <p className="file-hint">
          {storage === 'poi'
            ? '兴趣点（POI）来自此区块的独立磁盘记录，不是地形 NBT 的一部分。'
            : '此处显示独立保存的实体记录；方块实体请查看地形 NBT。'}
        </p>
      )}
      {record.entry && record.snapshot && record.row?.valid === true ? (
        <NbtPreview
          onGuard={onGuard}
          base={files}
          editBase={stopped && record.entry.path.startsWith('world/') ? base : undefined}
          path={record.entry.path}
          revision={record.entry.revision}
          chunk={{ snapshot: record.snapshot, slot: c.slot }}
          onReload={record.retry}
        />
      ) : (
        <p role={record.error ? 'alert' : 'status'}>
          {record.state}
        </p>
      )}
    </>
  );
}

export function ChunkDetails(props: Props) {
  const { dim, selection: c, onClose } = props;
  const [opened, setOpened] = useState<Storage | null>(null);
  const { register, leave } = useGuardRelay(useContext(WorldGuardContext));
  const terrain = useStorage(props, 'region');
  const related = useStorage(props, opened === 'region' ? null : opened);
  const record = opened === 'region' ? terrain : related;
  const open = (next: Storage | null) => leave(() => setOpened(next));
  const button = (s: Storage, inDialog: boolean) => (
    <button
      key={s}
      type="button"
      className={`ui-btn ui-btn-sm ${inDialog && opened === s ? 'mc-btn-toggle-active' : ''}`}
      disabled={
        !dim.disk_path || (s === 'region' && terrain.row?.valid !== true) || (inDialog && opened === s)
      }
      onClick={() => open(s)}
    >
      查看{labels[s]}
    </button>
  );
  return (
    <section className="world-detail mc-panel-sub mc-fade-in" aria-label="区块详情">
      <header>
        <h3 className="text-sm font-bold text-[#e5c158]">区块详情</h3>
        <div className="world-detail-actions">
          <button type="button" className="ui-btn ui-btn-sm" aria-label="关闭区块详情" onClick={() => leave(onClose)}>
            关闭
          </button>
        </div>
      </header>
      <dl className="world-detail-grid">
        <div>
          <dt>区块坐标</dt>
          <dd>
            <code className="font-mono-code text-[#e8ece1]">
              {c.cx}, {c.cz}
            </code>
          </dd>
        </div>
        <div>
          <dt>地形区域文件</dt>
          <dd>
            <code className="font-mono-code text-[#cad8c2]">{terrain.name}</code>
          </dd>
        </div>
        <div>
          <dt>槽位</dt>
          <dd>
            <code className="font-mono-code text-[#cad8c2]">{c.slot}</code>
          </dd>
        </div>
        <div>
          <dt>更新时间</dt>
          <dd className="text-xs text-[#cad8c2]">
            {terrain.row?.timestamp ? (
              <time>{new Date(terrain.row.timestamp * 1000).toLocaleString()}</time>
            ) : (
              '—'
            )}
          </dd>
        </div>
        <div>
          <dt>地形状态</dt>
          <dd className="flex items-center gap-2 text-xs">
            <span role={terrain.error ? 'alert' : 'status'} className={terrain.error ? 'text-[#ff8888]' : 'text-[#9bd983]'}>{terrain.state}</span>
            {terrain.error && <button type="button" className="ui-btn ui-btn-sm" onClick={terrain.retry}>重试</button>}
          </dd>
        </div>
      </dl>
      <div className="flex flex-wrap gap-1.5 pt-2 border-t border-[#2b3327]">
        {props.renderAction}
        {storages.map((s) => button(s, false))}
      </div>
      {opened && (
        <WorkspaceDialog
          wide
          title={`${labels[opened]} · ${c.cx}, ${c.cz} · ${opened}/${terrain.name} · 槽位 ${c.slot}`}
          onClose={() => open(null)}
          headerActions={
            <button type="button" className="ui-btn ui-btn-icon" title="刷新" aria-label="刷新"
              disabled={record.state === '读取中…'} onClick={() => leave(record.retry)}>
              <RefreshCw size={16} />
            </button>
          }
        >
          <div className="flex flex-wrap gap-2">{storages.map((s) => button(s, true))}</div>
          <StoragePreview
            key={opened}
            context={props}
            storage={opened}
            record={record}
            onGuard={register}
          />
        </WorkspaceDialog>
      )}
    </section>
  );
}
