import { useEffect, useState } from 'react';
import { Loader2, RefreshCw } from 'lucide-react';
import { loaderDisplay } from '../workspace/instanceTypes';

interface Installation {
  instance_id: string;
  instance_name: string;
  version_id: string;
  version_name: string;
  mc_version: string;
  loader: string | null;
  loader_version: string | null;
  state: string;
  current: boolean;
}
interface Inventory {
  scope: 'project' | 'current_instance';
  installations: Installation[];
}
const stateLabels: Record<string, string> = {
  running: '运行中', stopped: '已停止', starting: '启动中', stopping: '停止中', crashed: '异常退出',
};
function isInventory(value: unknown): value is Inventory {
  if (!value || typeof value !== 'object') return false;
  const data = value as Partial<Inventory>;
  return (data.scope === 'project' || data.scope === 'current_instance')
    && Array.isArray(data.installations)
    && data.installations.every(row => row && typeof row === 'object'
      && ['instance_id', 'instance_name', 'version_id', 'version_name', 'mc_version', 'state'].every(key => typeof (row as unknown as Record<string, unknown>)[key] === 'string')
      && (row.loader === null || typeof row.loader === 'string')
      && (row.loader_version === null || typeof row.loader_version === 'string')
      && typeof row.current === 'boolean');
}

/** Inventory is instance-keyed: two installations of the same version stay separate. */
export function InstalledModpackList({ instanceId }: { instanceId: string }) {
  const [inventory, setInventory] = useState<Inventory | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    setInventory(null);
    setLoading(true);
    setError('');
    void fetch(`/api/instances/${encodeURIComponent(instanceId)}/modpack/installations`, {
      credentials: 'include', headers: { Accept: 'application/json' }, signal: controller.signal,
    }).then(async response => {
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const data: unknown = await response.json();
      if (!isInventory(data)) throw new Error('已安装版本响应格式无效');
      if (!controller.signal.aborted) setInventory(data);
    }).catch((reason: unknown) => {
      if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : '未知错误');
    }).finally(() => {
      if (!controller.signal.aborted) setLoading(false);
    });
    return () => controller.abort();
  }, [instanceId, revision]);

  return <section className="mt-5 min-w-0" aria-label="已安装版本" data-testid="installed-modpack-list">
    <div className="mb-3 flex flex-wrap items-center justify-between gap-3">
      <h3 className="ui-panel-title">已安装版本{inventory && ` · ${inventory.installations.length} 个实例`}</h3>
      <button type="button" className="ui-btn ui-btn-sm" disabled={loading} onClick={() => setRevision(value => value + 1)} aria-label="刷新已安装版本">
        {loading ? <Loader2 size={14} className="animate-spin" /> : <RefreshCw size={14} />}刷新列表
      </button>
    </div>
    {loading ? <p role="status" className="flex items-center gap-2 py-6 text-sm text-[#a4ad9f]"><Loader2 size={16} className="animate-spin" />正在读取已安装版本…</p>
      : error ? <div role="alert" className="mc-card p-4 text-sm text-[#edb49a]">
        <p>无法读取已安装版本：{error}</p>
        <button type="button" className="ui-btn ui-btn-sm mt-3" onClick={() => setRevision(value => value + 1)}>重试</button>
      </div> : inventory && <>
        {inventory.installations.length ? <ul className="space-y-2">
          {inventory.installations.map(row => <li key={row.instance_id} className="mc-card min-w-0 p-4" data-instance-id={row.instance_id}>
            <div className="flex flex-wrap items-start justify-between gap-2">
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-2">
                  <h4 className="break-all text-sm font-bold text-[#e8ece1]">{row.instance_name || row.instance_id}</h4>
                  {row.current && <span className="border border-[#60884a] bg-[#252f20] px-2 py-0.5 text-xs text-[#a8dc8f]">当前实例</span>}
                </div>
                <p className="mt-1 break-all font-mono-code text-xs text-[#8e9988]">实例 ID：{row.instance_id}</p>
              </div>
              <span className="shrink-0 text-xs text-[#a4ad9f]">{stateLabels[row.state.toLowerCase()] || row.state || '状态未知'}</span>
            </div>
            <dl className="mt-3 grid gap-3 text-xs sm:grid-cols-3">
              <div className="min-w-0"><dt className="text-[#8e9988]">整合包版本</dt><dd className="mt-1 break-all text-[#e5c158]">{row.version_name || row.version_id || '未记录'}{row.version_name && row.version_id && <span className="mt-1 block font-mono-code text-[#8e9988]">{row.version_id}</span>}</dd></div>
              <div className="min-w-0"><dt className="text-[#8e9988]">Minecraft</dt><dd className="mt-1 break-all">{row.mc_version || '未记录'}</dd></div>
              <div className="min-w-0"><dt className="text-[#8e9988]">加载器</dt><dd className="mt-1 break-all">{loaderDisplay(row.loader, row.loader_version) || '未记录'}</dd></div>
            </dl>
          </li>)}
        </ul> : <p className="py-6 text-sm text-[#8e9988]">没有可显示的已安装实例。</p>}
      </>}
  </section>;
}
