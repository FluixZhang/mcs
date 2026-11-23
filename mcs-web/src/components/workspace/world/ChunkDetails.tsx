import { useContext, useState } from 'react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { NbtPreview } from '../files/NbtPreview';
import { validPath, type RegionResponse } from '../files/api';
import { WorldGuardContext } from './WorldGuard';
import { coords } from './geometry';
import { useWorldRead, type Dimension, type RegionEntry } from './worldApi';

export function ChunkDetails({
  base,
  files,
  stopped,
  dim,
  selection: c,
  onClose,
}: {
  base: string;
  files: string;
  stopped: boolean;
  dim: Dimension;
  selection: ReturnType<typeof coords>;
  onClose: () => void;
}) {
  const onGuard = useContext(WorldGuardContext);
  const [opened, setOpened] = useState(false);
  const name = `r.${c.rx}.${c.rz}.mca`;
  const params = new URLSearchParams({ dimension: dim.id, rx: String(c.rx), rz: String(c.rz) });
  const region = useWorldRead<RegionEntry>(dim.disk_path ? `${base}/region?${params}` : null);
  const entry = region.data;
  const scoped = !!entry && validPath(entry.path) && entry.path.startsWith('world/');
  const index = useWorldRead<RegionResponse>(
    entry
      ? `${files}/nbt?${new URLSearchParams({ path: entry.path, expected_revision: entry.revision })}`
      : null,
  );
  const row = index.data?.chunks?.find((ch) => ch.slot === c.slot);
  const error = (region.status !== 404 && region.error) || index.error;
  const state = !dim.disk_path
    ? '无对应存档'
    : error
      ? error
      : region.status === 404
        ? '无磁盘记录'
        : index.data
          ? !row
            ? '无磁盘记录'
            : row.valid
              ? '磁盘记录'
              : row.problem || '槽位无效'
          : '读取中…';
  const reload = () => {
    region.retry();
    index.retry();
  };
  return (
    <section className="world-detail mc-panel-sub" aria-label="区块详情">
      <header>
        <h3 className="font-pixel">区块详情</h3>
        <button type="button" className="mc-btn mc-btn-gray" aria-label="关闭区块详情" onClick={onClose}>
          关闭
        </button>
      </header>
      <dl className="flex flex-col gap-2">
        <div>
          <dt>区块坐标</dt>
          <dd>
            <code>
              {c.cx}, {c.cz}
            </code>
          </dd>
        </div>
        <div>
          <dt>区域文件</dt>
          <dd>
            <code>{name}</code>
          </dd>
          {dim.disk_path && region.status === 404 && <dd>未找到该区域文件</dd>}
          {entry && index.data && !row && <dd>区域文件存在，此区块槽位为空</dd>}
        </div>
        <div>
          <dt>槽位</dt>
          <dd>
            <code>{c.slot}</code>
          </dd>
        </div>
        <div>
          <dt>更新时间</dt>
          <dd>{row?.timestamp ? <time>{new Date(row.timestamp * 1000).toLocaleString()}</time> : '—'}</dd>
        </div>
        <div>
          <dt>状态</dt>
          <dd>
            <span role={error ? 'alert' : 'status'}>{state}</span>
            {error && (
              <button type="button" onClick={reload}>
                重试
              </button>
            )}
          </dd>
        </div>
      </dl>
      <button
        type="button"
        className="mc-btn mc-btn-gray"
        disabled={!row?.valid}
        onClick={() => setOpened(true)}
      >
        查看 NBT
      </button>
      {opened && (
        <WorkspaceDialog wide title={`区块 NBT · ${c.cx}, ${c.cz}`} onClose={() => setOpened(false)}>
          {entry && index.data && row?.valid ? (
            <NbtPreview
              onGuard={onGuard}
              base={files}
              editBase={scoped && stopped ? base : undefined}
              path={entry.path}
              revision={entry.revision}
              chunk={{ snapshot: index.data.snapshot, slot: c.slot }}
              onReload={reload}
            />
          ) : (
            <p role={error ? 'alert' : 'status'}>
              {state} {error && <button onClick={reload}>重试</button>}
            </p>
          )}
        </WorkspaceDialog>
      )}
    </section>
  );
}
