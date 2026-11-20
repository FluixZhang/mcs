import { useEffect, useRef, useState } from 'react';
import { ChevronDown, Coffee, Cpu, Package, Server } from 'lucide-react';
import type { ModpackItem } from '../../types/installer';
import { fetchJavaRuntime, isRealModpack, loaderDisplay, providerLabel, type InstanceSelectItem } from '../workspace/instanceTypes';
import { InstancePackInfo } from './InstancePackInfo';

export function InstanceHeaderInfo({ instance, onOpenDetail }: {
  instance: InstanceSelectItem;
  onOpenDetail: (item: ModpackItem & { raw_id: string }) => void;
}) {
  const [javaVersion, setJavaVersion] = useState<string | null>(null);
  const detailsRef = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    const controller = new AbortController();
    setJavaVersion(null);
    void fetchJavaRuntime(instance.id, controller.signal).then(version => {
      if (!controller.signal.aborted) setJavaVersion(version);
    });
    return () => controller.abort();
  }, [instance.id]);
  useEffect(() => {
    const closeOutside = (event: PointerEvent) => {
      if (!detailsRef.current?.contains(event.target as Node)) detailsRef.current?.removeAttribute('open');
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && detailsRef.current?.open) {
        detailsRef.current.removeAttribute('open');
        detailsRef.current.querySelector('summary')?.focus();
      }
    };
    document.addEventListener('pointerdown', closeOutside);
    document.addEventListener('keydown', closeOnEscape);
    return () => {
      document.removeEventListener('pointerdown', closeOutside);
      document.removeEventListener('keydown', closeOnEscape);
    };
  }, []);
  const info = instance.modpack_info;
  const loader = loaderDisplay(instance.loader, instance.loader_version);
  return (
    <div className="instance-header-info">
      <div className="instance-runtime" aria-label="运行环境">
        {instance.mc_version && <span title="Minecraft 版本"><Server size={14} />MC {instance.mc_version}</span>}
        {loader && <span title="加载器"><Cpu size={14} />{loader}</span>}
        {javaVersion && <span title="实际 Java 运行时"><Coffee size={14} />Java {javaVersion}</span>}
      </div>
      {isRealModpack(info) && info && <details ref={detailsRef} className="instance-header-pack">
        <summary title="查看整合包信息" className="instance-pack-trigger">
          {info.icon_url ? <img src={info.icon_url} alt="" /> : <Package size={24} />}
          <span className="instance-pack-caption"><strong>{info.project_name || info.project_slug || info.project_id || '整合包'}</strong><span>{[providerLabel(info.provider), info.version_name].filter(Boolean).join(' · ')}</span></span>
          <ChevronDown size={14} className="shrink-0" />
        </summary>
        <div className="instance-pack-popover mc-panel mc-scrollbar">
          <InstancePackInfo key={instance.id} instance={instance} onOpenDetail={item => {
            detailsRef.current?.removeAttribute('open');
            onOpenDetail(item);
          }} />
        </div>
      </details>}
    </div>
  );
}
