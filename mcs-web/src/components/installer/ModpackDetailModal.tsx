import React, { useState, useEffect, useRef } from 'react';
import { ModpackItem } from '../../types/installer';
import { sanitizeHtmlLinks, renderMarkdownToHtml } from '../../utils/markdown-renderer';
import { X, Box, RefreshCw, ChevronDown, ChevronRight, Check } from 'lucide-react';

interface ModpackDetailModalProps {
  modpack: ModpackItem | null;
  isOpen: boolean;
  selectedVersion?: any;
  onClose: () => void;
  onSelectAndInstall?: (modpack: ModpackItem, version?: any) => void;
  upgradeChoices?: any[];
  onUpgrade?: (version: any) => void;
}

type Tab = 'desc' | 'versions' | 'dependencies';
type Changelog = { content: string; format: string; loading: boolean };
const MODS_PER_PAGE = 20;
const modAuthors = (dependency: any): string[] => Array.isArray(dependency.authors)
  ? dependency.authors.filter((author: unknown): author is string => typeof author === 'string' && !!author.trim())
  : [];
const modWebsite = (dependency: any): string | undefined => {
  try {
    const url = new URL(dependency.website_url);
    return ['https:', 'http:'].includes(url.protocol) ? url.href : undefined;
  } catch { return undefined; }
};
const versionId = (version: any): string => String(version?.version_id ?? version?.versionId ?? 'local');
const versionName = (version: any): string => version?.version_name || version?.versionName || version?.version_number || version?.versionNumber || '信息暂不可用';
const gameVersions = (version: any): string => (version?.game_versions || version?.gameVersions || []).join(', ') || '未提供';
// Only expose loader families from version summaries, never precise loader builds.
const loaderTypes = (version: any): string => {
  const labels: Record<string, string> = { neoforge: 'NeoForge', forge: 'Forge', fabric: 'Fabric', quilt: 'Quilt', vanilla: 'Vanilla' };
  const raw = version?.loaders || [];
  const types = (Array.isArray(raw) ? raw : [raw]).map((loader: any) => {
    const name = typeof loader === 'string' ? loader : loader?.id || loader?.type || '';
    return Object.keys(labels).find((type) => new RegExp(`^${type}(?:$|[\\s_@:/-]|\\d)`, 'i').test(name));
  }).filter(Boolean) as string[];
  return [...new Set(types)].map((type) => labels[type]).join(' / ') || '未提供';
};
// Actual per-version file statistics from platform metadata, never synthesized.
const formatDownloadCount = (count: number): string => {
  if (count >= 10000000) return `${(count / 10000000).toFixed(1)}千万`;
  if (count >= 10000) return `${(count / 10000).toFixed(1)}万`;
  if (count >= 1000) return `${(count / 1000).toFixed(1)}k`;
  return String(count);
};
const formatBytes = (bytes: number): string => {
  if (bytes >= 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024 / 1024).toFixed(1)} GB`;
  if (bytes >= 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${bytes} B`;
};
const formatPublishedAt = (value: unknown): string | null => {
  if (typeof value !== 'string' || !value.trim()) return null;
  const date = new Date(value);
  return Number.isNaN(date.getTime())
    ? value.trim()
    : date.toLocaleDateString('zh-CN', { year: 'numeric', month: '2-digit', day: '2-digit' });
};
const versionStats = (version: any): string[] => {
  const stats: string[] = [];
  const rawDownloads = version?.download_count ?? version?.downloadCount;
  const downloads = Number(rawDownloads);
  if (rawDownloads != null && Number.isFinite(downloads) && downloads >= 0) stats.push(`下载 ${formatDownloadCount(downloads)}`);
  const size = Number(version?.primary_file?.size_bytes ?? version?.primaryFile?.sizeBytes);
  if (Number.isFinite(size) && size > 0) stats.push(`大小 ${formatBytes(size)}`);
  const published = formatPublishedAt(version?.published_at ?? version?.publishedAt);
  if (published) stats.push(`发布 ${published}`);
  return stats;
};
type VersionChannelStyle = { letter: string; label: string; className: string };
const VERSION_CHANNELS: Record<string, VersionChannelStyle> = {
  release: { letter: 'R', label: 'Release', className: 'border-[#3f6b32] bg-[#1f3319] text-[#87cf69]' },
  beta: { letter: 'B', label: 'Beta', className: 'border-[#31527a] bg-[#17263a] text-[#79b8ff]' },
  alpha: { letter: 'A', label: 'Alpha', className: 'border-[#7a5a24] bg-[#33260f] text-[#e5c158]' },
};
// Read the real release channel from platform metadata; never assume Release.
const versionChannel = (version: any): VersionChannelStyle => {
  const raw = String(version?.channel ?? version?.release_type ?? version?.releaseType ?? version?.version_type ?? version?.versionType ?? '').toLowerCase();
  return VERSION_CHANNELS[raw] ?? { letter: '?', label: '未提供', className: 'border-[#46543b] bg-[#1a1e18] text-[#8e9988]' };
};
type ResourceRoleStyle = { label: string; className: string };
const RESOURCE_ROLES: Record<string, ResourceRoleStyle> = {
  server: { label: '服务端包', className: 'border-[#31527a] bg-[#17263a] text-[#79b8ff]' },
  default: { label: '默认包', className: 'border-[#3f6b32] bg-[#1f3319] text-[#87cf69]' },
  additional: { label: '附加文件', className: 'border-[#5a5348] bg-[#2a271f] text-[#c9c2b0]' },
};
// Role comes only from the backend-provided field; never inferred from filenames.
const resourceRole = (role: unknown): ResourceRoleStyle | null => RESOURCE_ROLES[String(role ?? '').toLowerCase()] ?? null;
const resourceName = (resource: any): string =>
  resource?.filename || resource?.file_name || '信息暂不可用';
// Prefer backend-provided resources; otherwise fall back to the version's primary file.
const versionResources = (version: any): any[] => {
  const raw = version?.resources;
  const list = Array.isArray(raw)
    ? raw.filter((resource: any) => resource && typeof resource === 'object' && (resource.filename || resource.file_name || resource.file_id || resource.fileId))
    : [];
  if (list.length > 0) {
    // Surface the backend-preferred (typically server) resource first, keeping backend order otherwise.
    return list.slice().sort((a: any, b: any) => Number((b.recommended ?? b.preferred) === true) - Number((a.recommended ?? a.preferred) === true));
  }
  const primary = version?.primary_file ?? version?.primaryFile;
  return primary && (primary.filename || primary.file_name || primary.file_id || primary.fileId)
    ? [{ ...primary, role: 'default' }]
    : [];
};
const proseClass = 'break-words leading-7 text-[#bdc7b7] [&_h1]:text-xl [&_h1]:text-white [&_h2]:text-lg [&_h2]:text-[#e5c158] [&_h3]:text-base [&_h3]:text-white [&_h1]:my-5 [&_h2]:my-4 [&_p]:my-3 [&_ul]:list-disc [&_ul]:pl-5 [&_ol]:list-decimal [&_ol]:pl-5 [&_a]:text-[#87cf69] [&_a]:underline [&_img]:max-w-full [&_img]:h-auto [&_pre]:overflow-x-auto [&_pre]:mc-scrollbar [&_table]:block [&_table]:overflow-x-auto [&_table]:mc-scrollbar';

export const ModpackDetailModal: React.FC<ModpackDetailModalProps> = ({ modpack, isOpen, selectedVersion, onClose, onSelectAndInstall, upgradeChoices, onUpgrade }) => {
  const [detailData, setDetailData] = useState<any>(null);
  const [isLoading, setIsLoading] = useState(false);
  const [detailError, setDetailError] = useState('');
  const [activeTab, setActiveTab] = useState<Tab>('desc');
  const [selectedVer, setSelectedVer] = useState<any>(null);
  const [dependencies, setDependencies] = useState<any[]>([]);
  const [loadingDeps, setLoadingDeps] = useState(false);
  const [metadataError, setMetadataError] = useState('');
  const [depsVersionId, setDepsVersionId] = useState<string | null>(null);
  const [retryDeps, setRetryDeps] = useState(0);
  const [modSearch, setModSearch] = useState('');
  const [modsPage, setModsPage] = useState(1);
  const [expandedChangelogId, setExpandedChangelogId] = useState<string | null>(null);
  const [changelogs, setChangelogs] = useState<Record<string, Changelog>>({});
  const changelogRequests = useRef<Set<AbortController>>(new Set());
  const dialogRef = useRef<HTMLDivElement>(null);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;

  useEffect(() => {
    if (!isOpen || !modpack) return;
    const previousFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    const dialog = dialogRef.current;
    dialog?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      // Let nested dialogs and native controls own their keyboard interactions.
      if (event.defaultPrevented || document.querySelector('dialog[open]')) return;
      const target = event.target instanceof Element ? event.target : null;
      const owner = target?.closest('[role="dialog"]');
      if (owner && owner !== dialog) return;
      if (event.key === 'Escape') {
        if (target?.closest('select')) return;
        event.preventDefault(); event.stopPropagation(); closeRef.current();
      } else if (event.key === 'Tab' && dialog) {
        const items = Array.from(dialog.querySelectorAll<HTMLElement>('button:not(:disabled), a[href], input:not(:disabled), select:not(:disabled), [tabindex="0"]')).filter(item => item.getClientRects().length > 0);
        const first = items[0]; const last = items[items.length - 1];
        if (!first) { event.preventDefault(); dialog.focus(); }
        else if (event.shiftKey && (document.activeElement === first || document.activeElement === dialog)) { event.preventDefault(); last.focus(); }
        else if (!event.shiftKey && (document.activeElement === last || document.activeElement === dialog)) { event.preventDefault(); first.focus(); }
      }
    };
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('keydown', onKeyDown);
      document.body.style.overflow = previousOverflow;
      if (previousFocus?.isConnected) previousFocus.focus();
    };
  }, [isOpen, modpack]);

  useEffect(() => {
    const controller = new AbortController();
    setActiveTab(upgradeChoices ? 'versions' : 'desc');
    setDetailData(null);
    setDetailError('');
    setExpandedChangelogId(null);
    setChangelogs({});
    setSelectedVer(null);
    setIsLoading(false);
    if (!isOpen || !modpack) return;
    const preferred = selectedVersion || (modpack as any).selectedVersion;
    setSelectedVer(preferred || null);
    if (modpack.provider === 'local') {
      const version = preferred || { version_id: 'local', dependencies: (modpack as any).dependencies || [], game_versions: modpack.gameVersions, loaders: modpack.loaders };
      setDetailData({ versions: [version], description_markdown: '本地导入整合包' });
      setSelectedVer(version);
      return;
    }
    setIsLoading(true);
    const targetId = (modpack as any).raw_id || modpack.id.split(':').pop();
    const provider = modpack.provider.toLowerCase().replace('_', '');
    fetch(`/api/modpacks/${provider}/${targetId}`, { signal: controller.signal })
      .then(async (res) => {
        if (!res.ok) throw new Error('暂时无法获取项目详情，请稍后重新打开。');
        return res.json();
      })
      .then((data) => {
        if (controller.signal.aborted) return;
        setDetailData(data);
        const match = data?.versions?.find((v: any) => preferred && versionId(v) === versionId(preferred));
        if (!upgradeChoices) setSelectedVer(match ? { ...preferred, ...match } : preferred || data?.versions?.[0] || null);
      })
      .catch((error) => { if (!controller.signal.aborted) setDetailError(error.message); })
      .finally(() => { if (!controller.signal.aborted) setIsLoading(false); });
    return () => controller.abort();
  }, [isOpen, modpack, selectedVersion, upgradeChoices]);

  useEffect(() => {
    const requests = changelogRequests.current;
    return () => { requests.forEach((request) => request.abort()); requests.clear(); };
  }, [isOpen, modpack, selectedVersion]);

  useEffect(() => {
    setModSearch('');
    setModsPage(1);
  }, [isOpen, modpack, selectedVer]);

  // Archive metadata is only needed for the included-mods tab, not the project summary.
  useEffect(() => {
    setDependencies([]);
    setMetadataError('');
    setDepsVersionId(null);
    setLoadingDeps(false);
    if (!isOpen || !modpack || !selectedVer || activeTab !== 'dependencies') return;
    const id = versionId(selectedVer);
    if (modpack.provider === 'local') {
      setDependencies(selectedVer.dependencies || (modpack as any).dependencies || []);
      setDepsVersionId(id);
      return;
    }
    const controller = new AbortController();
    const provider = modpack.provider.toLowerCase().replace('_', '');
    const projectId = (modpack as any).raw_id || modpack.id.split(':').pop();
    setLoadingDeps(true);
    fetch(`/api/modpacks/${provider}/${projectId}/metadata/${id}`, { signal: controller.signal })
      .then(async (res) => {
        const data = await res.json();
        if (!res.ok) throw new Error(data.message || data.error || '获取整合包清单失败');
        return data;
      })
      .then((data) => {
        if (controller.signal.aborted) return;
        setDependencies(Array.isArray(data.dependencies) ? data.dependencies : []);
        setDepsVersionId(id);
      })
      .catch((error) => { if (!controller.signal.aborted) setMetadataError(error.message); })
      .finally(() => { if (!controller.signal.aborted) setLoadingDeps(false); });
    return () => controller.abort();
  }, [isOpen, modpack, selectedVer, activeTab, retryDeps]);

  const handleToggleChangelog = async (version: any) => {
    const id = versionId(version);
    if (expandedChangelogId === id) { setExpandedChangelogId(null); return; }
    setExpandedChangelogId(id);
    if (changelogs[id]) return;
    if (modpack?.provider === 'local') {
      setChangelogs((prev) => ({ ...prev, [id]: { content: '本地整合包未提供更新日志。', format: 'text', loading: false } }));
      return;
    }
    const controller = new AbortController();
    changelogRequests.current.add(controller);
    setChangelogs((prev) => ({ ...prev, [id]: { content: '', format: 'text', loading: true } }));
    try {
      const targetId = (modpack as any)?.raw_id || modpack?.id.split(':').pop();
      const provider = modpack?.provider.toLowerCase().replace('_', '');
      const res = await fetch(`/api/modpacks/${provider}/${targetId}/changelog/${id}`, { signal: controller.signal });
      if (!res.ok) throw new Error('暂无可用更新日志。');
      const data = await res.json();
      if (!controller.signal.aborted) setChangelogs((prev) => ({ ...prev, [id]: { content: data.changelog || '该版本未提供更新日志。', format: data.format || 'text', loading: false } }));
    } catch (error: any) {
      if (!controller.signal.aborted) setChangelogs((prev) => ({ ...prev, [id]: { content: error.message, format: 'text', loading: false } }));
    } finally {
      changelogRequests.current.delete(controller);
    }
  };

  if (!isOpen || !modpack) return null;
  const versions: any[] = upgradeChoices ?? detailData?.versions ?? [];
  const selectableVersions = selectedVer && !versions.some((v) => versionId(v) === versionId(selectedVer)) ? [selectedVer, ...versions] : versions;
  const tabs: { id: Tab; label: string }[] = [{ id: 'desc', label: '介绍与玩法' }, { id: 'versions', label: '版本' }, { id: 'dependencies', label: '包含模组' }];
  const query = modSearch.trim().toLocaleLowerCase();
  const filteredMods = dependencies.filter((dep) => !query || [dep.name || '', ...modAuthors(dep)].some((value: string) => value.toLocaleLowerCase().includes(query)));
  const totalModsPages = Math.max(1, Math.ceil(filteredMods.length / MODS_PER_PAGE));
  const currentModsPage = Math.min(modsPage, totalModsPages);
  const modsStart = (currentModsPage - 1) * MODS_PER_PAGE;
  const visibleMods = filteredMods.slice(modsStart, modsStart + MODS_PER_PAGE);

  return (
    <div className="fixed inset-0 z-50 bg-[#1b2019]">
      <div ref={dialogRef} tabIndex={-1} role="dialog" aria-modal="true" aria-labelledby="modpack-detail-title" className="flex h-[100dvh] w-full flex-col overflow-hidden bg-[#1b2019] text-[#e8ece1] outline-none">
        <header className="mc-dialog-header">
          <span className="mc-dialog-title">整合包详情</span>
          <button type="button" onClick={onClose} aria-label="关闭整合包详情" className="ui-btn ui-btn-icon"><X size={16} /></button>
        </header>
        <div className="mc-dialog-body-no-padding mc-scrollbar">
          <section className="border-b-2 border-black bg-[#1d231b] px-4 py-4 sm:px-6">
            <div className="mx-auto flex max-w-[1600px] items-start gap-4">
              {modpack.iconUrl ? <img src={modpack.iconUrl} alt="" className="h-16 w-16 shrink-0 border-2 border-black object-contain sm:h-20 sm:w-20" /> : <div className="flex h-16 w-16 shrink-0 items-center justify-center border-2 border-black bg-[#151813] sm:h-20 sm:w-20"><Box size={32} className="text-[#718465]" /></div>}
              <div className="min-w-0 flex-1">
                <span className="font-mono-code text-[10px] uppercase tracking-wider text-[#8e9988]">{modpack.provider === 'local' ? '本地导入' : modpack.provider.toLowerCase().replace('_', '') === 'curseforge' ? 'CurseForge' : 'Modrinth'}</span>
                <h2 id="modpack-detail-title" className="mt-2 break-words font-pixel text-base leading-relaxed text-[#e5c158] sm:text-xl">{modpack.name}</h2>
                <p className="mt-2 max-w-3xl break-words text-sm leading-6 text-[#bdc7b7]">{modpack.summary}</p>
                {selectedVer && <div className="mt-2 flex flex-wrap gap-x-4 gap-y-1 font-mono-code text-xs text-[#96a58c]"><span>Minecraft {gameVersions(selectedVer)}</span><span>{loaderTypes(selectedVer)}</span></div>}
              </div>
            </div>
          </section>
          <div className="mx-auto grid w-full max-w-[1600px] items-start gap-4 p-4 sm:px-6 lg:grid-cols-[minmax(0,1fr)_280px]">
            <aside className="order-first min-w-0 border-2 border-black bg-[#1a2017] p-4 lg:order-last lg:sticky lg:top-6 sm:p-5" data-testid="pack-version-metadata">
              <h3 className="font-pixel text-xs text-[#e5c158]">选择整合包版本</h3>
              <label className="sr-only text-[#a4ad9f]" htmlFor="detail-pack-version">整合包版本</label>
              <select id="detail-pack-version" aria-label="详情整合包版本" disabled={!selectableVersions.length} className="mt-2 w-full min-w-0 border-2 border-[#46543b] bg-[#12170f] px-2 py-2 text-sm text-[#e8ece1] focus:border-[#87cf69] focus:outline-none" value={selectedVer ? versionId(selectedVer) : ''} onChange={(event) => { setSelectedVer(selectableVersions.find((v) => versionId(v) === event.target.value)); setExpandedChangelogId(null); }}>
                {!selectableVersions.length && <option value="">{isLoading ? '正在获取版本…' : '暂无可用版本'}</option>}
                {selectableVersions.map((v) => <option key={versionId(v)} value={versionId(v)}>{versionName(v)}</option>)}
              </select>
              <dl className="mt-3 space-y-2 text-xs">
                <div className="flex justify-between gap-4"><dt className="shrink-0 text-[#8e9988]">Minecraft</dt><dd className="break-words text-right">{gameVersions(selectedVer)}</dd></div>
                <div className="flex justify-between gap-4"><dt className="shrink-0 text-[#8e9988]">加载器</dt><dd className="text-right">{loaderTypes(selectedVer)}</dd></div>
              </dl>
            </aside>
            <main className="min-w-0">
              <div role="tablist" aria-label="整合包内容" className="mb-4 flex gap-1 border-b-2 border-black">
                {tabs.map((tab) => <button key={tab.id} type="button" role="tab" id={`pack-tab-${tab.id}`} aria-controls="pack-tab-content" aria-selected={activeTab === tab.id} onClick={() => setActiveTab(tab.id)} className={`border-b-2 px-3 py-2 text-xs ${activeTab === tab.id ? 'border-[#87cf69] bg-[#2a3524] text-[#c8edb6]' : 'border-transparent text-[#909d87] hover:bg-[#20281c] hover:text-white'}`}>{tab.label}</button>)}
              </div>
              {detailError && <p role="alert" className="mb-5 border border-[#704a32] bg-[#2b2219] p-4 text-sm text-[#edc090]">{detailError}</p>}
              <div role="tabpanel" id="pack-tab-content" aria-labelledby={`pack-tab-${activeTab}`} className="text-sm">
                {isLoading && activeTab !== 'dependencies' ? <div className="flex items-center justify-center gap-3 py-16 text-[#9eac93]"><RefreshCw size={20} className="animate-spin" />正在获取项目详情…</div> : activeTab === 'desc' ? (
                  detailData?.description_markdown ? <div className={proseClass} dangerouslySetInnerHTML={{ __html: modpack.provider === 'modrinth' ? renderMarkdownToHtml(detailData.description_markdown) : sanitizeHtmlLinks(detailData.description_markdown) }} /> : <p className="py-12 text-[#8e9988]">该整合包暂未提供详细介绍。</p>
                ) : activeTab === 'versions' ? (
                  <div className="space-y-3">
                    {selectableVersions.map((ver) => {
                      const id = versionId(ver);
                      const selected = selectedVer && versionId(selectedVer) === id;
                      const expanded = expandedChangelogId === id;
                      const log = changelogs[id];
                      const stats = versionStats(ver);
                      const channel = versionChannel(ver);
                      const resources = versionResources(ver);
                      return <article key={id} className={`min-w-0 border-2 ${selected ? 'border-[#60884a] bg-[#252f20]' : 'border-black bg-[#1b2118]'}`}>
                        <button type="button" onClick={() => setSelectedVer(ver)} aria-pressed={!!selected} className="flex w-full items-start gap-3 p-4 text-left hover:bg-[#2c3825]">
                          <div className="min-w-0 flex-1">
                            <div className="flex flex-wrap items-center gap-2">
                              <span title={`发布类型：${channel.label}`} aria-label={`发布类型 ${channel.label}`} className={`inline-flex h-6 w-6 shrink-0 items-center justify-center border font-mono-code text-xs font-bold ${channel.className}`}>{channel.letter}</span>
                              <span className="break-words font-bold text-[#e2e9da]">{versionName(ver)}</span>
                            </div>
                            <div className="mt-2 flex flex-wrap gap-1.5 text-[11px] font-mono-code">
                              <span className="border border-[#46543b] bg-[#151c12] px-2 py-0.5 text-[#b9d1ac]">MC {gameVersions(ver)}</span>
                              <span className="border border-[#46543b] bg-[#151c12] px-2 py-0.5 text-[#9bc788]">{loaderTypes(ver)}</span>
                            </div>
                            {stats.length > 0 && <div className="mt-2 flex flex-wrap gap-x-4 gap-y-1 text-xs text-[#8e9988]">{stats.map((stat) => <span key={stat}>{stat}</span>)}</div>}
                          </div>
                          {selected && <Check size={18} className="shrink-0 text-[#87cf69]" aria-label="已选中" />}
                        </button>
                        {resources.length > 0 && <ul data-testid="version-resources" aria-label={`${versionName(ver)} 资源文件`} className="space-y-1.5 border-t border-[#35402e] px-4 py-3 text-xs">
                          {resources.map((resource: any, resourceIndex: number) => {
                            const role = resourceRole(resource.role);
                            const size = Number(resource.size_bytes ?? resource.sizeBytes);
                            const downloads = Number(resource.download_count ?? resource.downloadCount);
                            const published = formatPublishedAt(resource.upload_date ?? resource.published_at ?? resource.publishedAt);
                            return <li key={`${resource.file_id ?? resource.fileId ?? resource.filename ?? 'file'}-${resourceIndex}`} className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
                              <span className="min-w-0 break-words font-mono-code text-[#c8d6bf]">{resourceName(resource)}</span>
                              {Number.isFinite(size) && size > 0 && <span className="shrink-0 text-[#8e9988]">{formatBytes(size)}</span>}
                              {role && <span className={`shrink-0 border px-1.5 py-0.5 ${role.className}`}>{role.label}</span>}
                              {(resource.recommended ?? resource.preferred) === true && <span className="shrink-0 border border-[#7a5a24] bg-[#33260f] px-1.5 py-0.5 text-[#e5c158]">推荐</span>}
                              {(resource.download_count ?? resource.downloadCount) != null && Number.isFinite(downloads) && downloads >= 0 && <span className="shrink-0 text-[#8e9988]">下载 {formatDownloadCount(downloads)}</span>}
                              {published && <span className="shrink-0 text-[#8e9988]">发布 {published}</span>}
                            </li>;
                          })}
                        </ul>}
                        <button type="button" onClick={() => handleToggleChangelog(ver)} aria-expanded={expanded} className="ui-btn ui-btn-sm mx-4 mb-3">{expanded ? <ChevronDown size={14} /> : <ChevronRight size={14} />}更新日志</button>
                        {expanded && <div className="border-t border-[#35402e] bg-[#151a12] p-4 text-xs">{log?.loading ? <span className="flex items-center gap-2 text-[#97a58d]"><RefreshCw size={14} className="animate-spin" />正在获取更新日志…</span> : log?.format === 'html' || log?.format === 'markdown' ? <div className={proseClass} dangerouslySetInnerHTML={{ __html: log.format === 'html' ? sanitizeHtmlLinks(log.content) : renderMarkdownToHtml(log.content) }} /> : <p className="whitespace-pre-wrap break-words leading-6 text-[#a4b09e]">{log?.content || '暂无更新日志。'}</p>}</div>}
                      </article>;
                    })}
                    {!selectableVersions.length && <p className="py-8 text-[#8e9988]">暂未列出可用版本。</p>}
                  </div>
                ) : (
                  <div>
                    <h3 className="mb-2 text-base text-[#d2ddca]">包含模组{depsVersionId === versionId(selectedVer) && ` · ${dependencies.length}`}</h3>
                    <div className="mb-3 space-y-2">
                      <label htmlFor="included-mods-search" className="sr-only">搜索名称或作者</label>
                      <div className="flex gap-2">
                        <input id="included-mods-search" type="search" aria-label="搜索包含模组" data-testid="included-mods-search" value={modSearch} onChange={(event) => { setModSearch(event.target.value); setModsPage(1); }} disabled={loadingDeps || !selectedVer} placeholder="输入模组名称或作者…" className="min-w-0 flex-1 border-2 border-[#46543b] bg-[#12170f] px-3 py-2 text-sm text-[#e8ece1] placeholder:text-[#74816a] focus:border-[#87cf69] focus:outline-none disabled:opacity-50" />
                        {modSearch && <button type="button" onClick={() => { setModSearch(''); setModsPage(1); }} aria-label="清空模组搜索" className="ui-btn">清空</button>}
                      </div>
                      {!loadingDeps && !metadataError && selectedVer && <p role="status" className="text-xs text-[#8e9988]">{query ? `匹配 ${filteredMods.length} / 共 ${dependencies.length} 个模组` : `共 ${dependencies.length} 个模组`}{filteredMods.length > 0 && ` · 显示 ${modsStart + 1}–${Math.min(modsStart + MODS_PER_PAGE, filteredMods.length)}`}</p>}
                    </div>
                    {loadingDeps ? (
                      <div role="status" className="flex items-center gap-3 py-10 text-[#a4b298]"><RefreshCw size={20} className="shrink-0 animate-spin" />正在读取模组清单…</div>
                    ) : metadataError ? (
                      <div role="alert" className="border border-[#684333] bg-[#2b211a] p-4 text-[#edb49a]"><p>无法读取该版本模组清单：{metadataError}</p><button type="button" onClick={() => setRetryDeps((n) => n + 1)} className="ui-btn ui-btn-sm mt-3">重试</button></div>
                    ) : !selectedVer ? <p className="py-8 text-[#8e9988]">请先选择整合包版本。</p> : filteredMods.length ? (
                      <div data-testid="included-mods">
                        <div data-testid="included-mods-grid" className="grid gap-2 sm:grid-cols-2">
                          {visibleMods.map((dep: any, index: number) => {
                            const name = dep.resolved !== false && typeof dep.name === 'string' && dep.name.trim() && dep.name !== String(dep.project_id ?? '') && dep.name !== `CurseForge project ${dep.project_id}` ? dep.name : '信息暂不可用';
                            const authors = modAuthors(dep);
                            const website = modWebsite(dep);
                            return <article key={`${dep.project_id || dep.name}-${modsStart + index}`} className="flex min-w-0 items-start gap-3 border border-black bg-[#1b2118] p-3">
                              <div aria-hidden="true" className="relative flex h-10 w-10 shrink-0 items-center justify-center overflow-hidden border border-[#36432e] bg-[#12170f] text-[#718465]">
                                <Box size={22} />
                                {dep.icon_url && <img key={dep.icon_url} src={dep.icon_url} alt="" loading="lazy" onError={(event) => { event.currentTarget.style.display = 'none'; }} className="absolute inset-0 h-10 w-10 object-contain" />}
                              </div>
                              <div className="min-w-0 flex-1">
                                <h4 className="break-words text-sm font-bold leading-5 text-[#dce5d5]">{website ? <a href={website} target="_blank" rel="noopener noreferrer" className="hover:text-[#87cf69] hover:underline" aria-label={`查看 ${name} 项目（新窗口）`}>{name}</a> : name}</h4>
                                {name === '信息暂不可用' && modpack.provider !== 'local' && <button type="button" onClick={() => setRetryDeps(n => n + 1)} className="ui-btn ui-btn-sm mt-1">重试</button>}
                                <p className="mt-1 break-words text-xs leading-5 text-[#8e9988]">{authors.length ? authors.join(', ') : ''}</p>
                              </div>
                            </article>;
                          })}
                        </div>
                        <nav aria-label="包含模组分页" data-testid="included-mods-pagination" className="mt-5 flex flex-wrap items-center justify-between gap-3 border-t border-[#35402e] pt-4 text-xs">
                          <span aria-live="polite" className="text-[#9aa68f]">第 {currentModsPage} / {totalModsPages} 页 · 每页 {MODS_PER_PAGE} 个</span>
                          <div className="flex gap-2">
                            <button type="button" aria-label="包含模组上一页" disabled={currentModsPage <= 1} onClick={() => setModsPage(currentModsPage - 1)} className="ui-btn ui-btn-sm">上一页</button>
                            <button type="button" aria-label="包含模组下一页" disabled={currentModsPage >= totalModsPages} onClick={() => setModsPage(currentModsPage + 1)} className="ui-btn ui-btn-sm">下一页</button>
                          </div>
                        </nav>
                      </div>
                    ) : <p className="py-8 text-[#8e9988]">{query ? '没有匹配的模组，请尝试其他名称或作者。' : '该版本清单未列出模组。'}</p>}
                  </div>
                )}
              </div>
            </main>
          </div>
        </div>
        <footer className="mc-dialog-footer">
          <div className="mx-auto flex w-full max-w-[1600px] flex-wrap items-center justify-end gap-3">
            {selectedVer && <span className="mr-auto min-w-0 break-words text-xs text-[#96a58c]">已选版本：{versionName(selectedVer)}</span>}
            <button type="button" onClick={onClose} className="ui-btn">{onSelectAndInstall ? '返回列表' : '关闭详情'}</button>
            {onSelectAndInstall && <button type="button" disabled={!selectedVer} onClick={() => { onSelectAndInstall(modpack, depsVersionId === versionId(selectedVer) ? { ...selectedVer, dependencies } : selectedVer); onClose(); }} className="ui-btn mc-btn mc-btn-green">使用此版本</button>}
            {onUpgrade && <button type="button" disabled={!selectedVer} className="ui-btn mc-btn mc-btn-green" onClick={() => onUpgrade(selectedVer)}>升级整合包</button>}
          </div>
        </footer>
      </div>
    </div>
  );
};
