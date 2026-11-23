import { useEffect, useRef, useState } from 'react';
import { ExternalLink, Loader2, Package, RefreshCw } from 'lucide-react';
import type { PackUpgrade } from '../installer/PackUpgrade';
import type { ModpackItem } from '../../types/installer';
import { isRealModpack, modpackItemFromInfo, normalizeProvider, providerLabel, providerProjectUrl, type InstanceSelectItem } from '../workspace/instanceTypes';
import { InstalledModpackList } from './InstalledModpackList';

interface Props {
  instance: InstanceSelectItem;
  onUpgrade: (request: PackUpgrade) => boolean;
  onOpenDetail?: (item: ModpackItem & { raw_id: string }) => void;
}
interface UpdateNotice {
  has_update?: boolean;
  current_version_id?: string;
  latest_version_id?: string;
  current_version_name?: string;
  latest_version_name?: string;
  release_channel?: string;
}

export function InstancePackInfo({ instance, onUpgrade, onOpenDetail }: Props) {
  const [checking, setChecking] = useState(false);
  const [notice, setNotice] = useState<UpdateNotice | null>(null);
  const [message, setMessage] = useState('');
  const request = useRef<AbortController | null>(null);
  useEffect(() => () => request.current?.abort(), []);
  const info = instance.modpack_info;
  if (!isRealModpack(info) || !info) return null;
  const provider = normalizeProvider(info.provider);
  const item = modpackItemFromInfo(info, { mcVersion: instance.mc_version, loader: instance.loader });
  const website = providerProjectUrl(info) || info.website_url;
  const safeWebsite = website && /^https?:\/\//i.test(website) ? website : null;
  const canCheck = provider === 'curseforge' || provider === 'modrinth';
  const checkUpdate = async () => {
    request.current?.abort();
    const controller = new AbortController();
    request.current = controller;
    setChecking(true);
    setNotice(null);
    setMessage('');
    try {
      const response = await fetch(`/api/instances/${encodeURIComponent(instance.id)}/update`, {
        credentials: 'include', headers: { Accept: 'application/json' }, signal: controller.signal,
      });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const raw: unknown = await response.json();
      if (raw !== null && (typeof raw !== 'object' || Array.isArray(raw) || typeof (raw as UpdateNotice).has_update !== 'boolean')) throw new Error('更新响应格式无效');
      const result = raw as UpdateNotice | null;
      if (controller.signal.aborted) return;
      setNotice(result);
      setMessage(result === null ? '该实例无整合包更新信息。' : result.has_update ? '发现新版本' : '已是最新版本');
    } catch (error) {
      if (!controller.signal.aborted) setMessage(`检查更新失败：${error instanceof Error ? error.message : '未知错误'}`);
    } finally {
      if (!controller.signal.aborted) setChecking(false);
    }
  };
  return (
    <section className="instance-pack-info" aria-label="整合包信息">
      <div className="mc-card instance-info-card">
        <div className="instance-pack-identity">
          {info.icon_url ? <img src={info.icon_url} alt="" className="instance-pack-icon" /> : <Package size={32} className="shrink-0 text-[#80bf62]" />}
          <div className="min-w-0">
            <div className="font-bold break-words">{info.project_name || info.project_slug || info.project_id || '整合包'}</div>
            {providerLabel(info.provider) && <div className="text-[#8fdf76]">{providerLabel(info.provider)}</div>}
          </div>
        </div>
        {info.version_name && <dl className="instance-fact"><dt>整合包版本</dt><dd>{info.version_name}</dd></dl>}
        {info.summary && <p className="instance-pack-summary">{info.summary}</p>}
        <div className="instance-pack-actions">
          {item && onOpenDetail && <button type="button" className="ui-btn ui-btn-sm" onClick={() => onOpenDetail(item)}><ExternalLink size={14} />查看整合包详情</button>}
          {safeWebsite && <a className="ui-btn ui-btn-sm" href={safeWebsite} target="_blank" rel="noreferrer"><ExternalLink size={14} />项目主页</a>}
          {canCheck && <button type="button" className="ui-btn ui-btn-sm" disabled={checking} onClick={() => void checkUpdate()}>{checking ? <Loader2 size={14} className="animate-spin" /> : <RefreshCw size={14} />}检查更新</button>}
        </div>
        {(checking || message) && <div role="status" className="instance-update-notice">
          {checking ? '正在检查更新…' : message}
          {notice?.has_update && <div>{notice.current_version_name || info.version_name || '当前版本'} → {notice.latest_version_name || '最新版本'}</div>}
          {!notice?.has_update && notice?.current_version_name && <div>当前 {notice.current_version_name}</div>}
          {notice?.release_channel && <div>发布通道：{notice.release_channel}</div>}
        </div>}
          {notice?.has_update && item && <button type="button" className="ui-btn ui-btn-sm mc-btn-green" onClick={() => {
            const opened = onUpgrade({ pack: item, sourceId: instance.id, currentVersionId: notice.current_version_id ?? info.version_id, latestVersionId: notice.latest_version_id });
            if (!opened) setMessage('请先完成或取消当前安装任务');
          }}>升级整合包</button>}
      </div>
      <InstalledModpackList instanceId={instance.id} />
    </section>
  );
}
