import { Layers, Plus, RefreshCw } from 'lucide-react';
import { useWorldRead, type Overview } from './worldApi';
import type { CatalogVersion } from '../../catalog/catalog-api';

export type TerrainTarget = { provider: 'modrinth'; project_id: string; version_id: string };
export type TerrainOpen = (dimension: string, target?: TerrainTarget) => void;
type Release = {
  instance_id: string; provider: 'modrinth'; project_id: string;
  status: 'available' | 'unsupported' | 'no_compatible_release'; release: CatalogVersion | null;
};

/** Only reads catalog metadata. No installation batch exists until the user acts. */
export function TerrainAction({ instanceId, loader, version, data, dimension, hasMap, resume, blocked, onOpen, manage }: {
  instanceId: string; loader: string; version: string; data: Overview; dimension: string; hasMap: boolean;
  blocked?: string;
  resume?: boolean; onOpen: TerrainOpen; manage: () => void;
}) {
  const supported = ['fabric', 'neoforge'].includes(loader.toLowerCase());
  const state = data.installation_state;
  const undetected = state === 'unknown' && data.installed !== true && data.squaremap_running !== true;
  const canLookUp = state === 'absent' || undetected;
  const lookup = useWorldRead<Release>(supported && canLookUp && !resume && data.squaremap_running !== true
    ? `/api/instances/${encodeURIComponent(instanceId)}/mods/squaremap-release` : null);
  const badge = (text: string) => <small role="status" className="world-terrain-status">{text}</small>;
  if (resume) return <button className="ui-btn" onClick={() => onOpen(dimension)}>继续添加模组…</button>;
  if (hasMap && !canLookUp && state !== 'disabled') return null;
  if (!supported) return badge('当前加载器不支持地形底图安装');
  if (state === 'disabled') return <button className="ui-btn" onClick={manage}><Layers size={15} />启用 squaremap…</button>;
  if (state === 'enabled' || data.squaremap_running === true)
    return badge(hasMap ? '' : data.instance_state.toLowerCase() === 'stopped' ? '地形底图 · 待启动' : '暂无地形瓦片');
  if (!canLookUp) return <button className="ui-btn" onClick={manage}>检查已装模组</button>;
  if (lookup.error) return <button className="ui-btn" onClick={lookup.retry} title={lookup.error}><RefreshCw size={14} />版本查询失败 · 重试</button>;
  const result = lookup.data;
  if (!result) return badge('检查地形底图版本…');
  if (result.status === 'no_compatible_release' || result.status === 'unsupported')
    return badge(`${loader} ${version} · 暂无兼容地形底图`);
  if (result.instance_id !== instanceId || result.provider !== 'modrinth' || !result.project_id || !result.release?.version_id)
    return <button className="ui-btn" onClick={lookup.retry}>版本信息异常 · 重试</button>;
  if (blocked) return badge(blocked);
  const target = { provider: result.provider, project_id: result.project_id, version_id: result.release.version_id };
  return <button className="ui-btn" title={`squaremap ${result.release.version_number || ''}`} onClick={() => onOpen(dimension, target)}><Plus size={15} />启用地形底图…</button>;
}
