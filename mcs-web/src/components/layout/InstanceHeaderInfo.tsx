import { useEffect, useState } from 'react';
import { ChevronDown, Coffee, Cpu, Package, Server } from 'lucide-react';
import type { PackUpgrade } from '../installer/PackUpgrade';
import type { ModpackItem } from '../../types/installer';
import { fetchJavaRuntime, isRealModpack, loaderDisplay, providerLabel, type InstanceSelectItem } from '../workspace/instanceTypes';
import { InstancePackInfo } from './InstancePackInfo';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';

export function InstanceHeaderInfo({ instance, onUpgrade, onOpenDetail }: {
  onUpgrade: (request: PackUpgrade) => boolean;
  instance: InstanceSelectItem;
  onOpenDetail: (item: ModpackItem & { raw_id: string }) => void;
}) {
  const [javaVersion, setJavaVersion] = useState<string | null>(null);
  const [packInfoOpen, setPackInfoOpen] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    setJavaVersion(null);
    void fetchJavaRuntime(instance.id, controller.signal).then(version => {
      if (!controller.signal.aborted) setJavaVersion(version);
    });
    return () => controller.abort();
  }, [instance.id]);
  useEffect(() => { setPackInfoOpen(false); }, [instance.id]);
  const info = instance.modpack_info;
  const loader = loaderDisplay(instance.loader, instance.loader_version);
  return (
    <div className="instance-header-info">
      <div className="instance-runtime" aria-label="运行环境">
        {instance.mc_version && <span title="Minecraft 版本"><Server size={14} />MC {instance.mc_version}</span>}
        {loader && <span title="加载器"><Cpu size={14} />{loader}</span>}
        {javaVersion && <span title="实际 Java 运行时"><Coffee size={14} />Java {javaVersion}</span>}
      </div>
      {isRealModpack(info) && info && <div className="instance-header-pack">
        <button type="button" title="查看整合包信息" aria-haspopup="dialog" aria-expanded={packInfoOpen} onClick={() => setPackInfoOpen(true)} className="ui-btn instance-pack-trigger w-full text-left">
          {info.icon_url ? <img src={info.icon_url} alt="" /> : <Package size={24} />}
          <span className="instance-pack-caption"><strong>{info.project_name || info.project_slug || info.project_id || '整合包'}</strong><span>{[providerLabel(info.provider), info.version_name].filter(Boolean).join(' · ')}</span></span>
          <ChevronDown size={14} className="shrink-0" />
        </button>
        {packInfoOpen && <WorkspaceDialog title="整合包信息" wide width="64rem" height="min(48rem, calc(100dvh - 2rem))" onClose={() => setPackInfoOpen(false)}>
          <InstancePackInfo key={instance.id} instance={instance} onUpgrade={request => {
            if (!onUpgrade(request)) return false;
            setPackInfoOpen(false);
            return true;
          }} onOpenDetail={item => {
            setPackInfoOpen(false);
            onOpenDetail(item);
          }} />
        </WorkspaceDialog>}
      </div>}
    </div>
  );
}
