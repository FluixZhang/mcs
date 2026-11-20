import { useRef, useState } from 'react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import { catalogWebsiteBase, CatalogExternalLink, CatalogIcon, CatalogRichText, CatalogStatus, catalogButton, catalogInput, platformLabel, useCatalogResource } from './CatalogUi';
import { CatalogPagination } from './CatalogResults';
import { catalogDate, catalogEnvironment, catalogProjectPath, type CatalogCapabilities, type CatalogDictionaries, type CatalogHit, type CatalogProject, type CatalogProvider, type CatalogVersion, type CatalogVersions } from './catalog-api';
import type { CatalogInstallContext } from './ModCatalogDialog';

const normalizeLoader = (str?: string | null) => (str || '').toLowerCase().replace(/[^a-z0-9]/g, '');

export function CatalogDetail({
  provider,
  hit,
  caps,
  dictionaries,
  initialGames,
  initialLoaders,
  onClose,
  hidden = false,
  onMinimize,
  installContext,
}: {
  provider: CatalogProvider;
  hit: CatalogHit;
  caps: CatalogCapabilities;
  dictionaries: CatalogDictionaries | null;
  initialGames: string[];
  initialLoaders: string[];
  onClose: () => void;
  hidden?: boolean;
  onMinimize?: () => void;
  installContext?: CatalogInstallContext;
}) {
  const [tab, setTab] = useState<'description' | 'versions'>(installContext ? 'versions' : 'description');
  const [game, setGame] = useState(installContext ? installContext.mcVersion : (initialGames.length === 1 ? initialGames[0] : ''));
  const normalizedContextLoader = installContext ? normalizeLoader(installContext.loader) : '';
  const [loader, setLoader] = useState(installContext ? normalizedContextLoader : (initialLoaders.length === 1 && (!caps.loader_requires_game_version || initialGames.length === 1) ? initialLoaders[0] : ''));
  const [offset, setOffset] = useState(0);
  const [revision, setRevision] = useState(0);
  const [versionRevision, setVersionRevision] = useState(0);
  const retryVersion = () => setVersionRevision(value => value + 1);
  const [versionId, setVersionId] = useState<string | null>(null);
  const [external, setExternal] = useState<string | null>(null);
  const base = catalogProjectPath(provider, hit.project_id);
  const detail = useCatalogResource<CatalogProject>(base, revision);
  const params = new URLSearchParams({ offset: String(offset), limit: '16' });
  if (installContext) {
    params.set('game_version', installContext.mcVersion);
    params.set('loader', normalizedContextLoader);
  } else {
    if (game) params.set('game_version', game);
    if (loader) params.set('loader', loader);
  }
  const versions = useCatalogResource<CatalogVersions>(tab === 'versions' ? `${base}/versions?${params}` : null, revision);
  const version = useCatalogResource<CatalogVersion>(tab === 'versions' && versionId ? `${base}/versions/${encodeURIComponent(versionId)}` : null, versionRevision);
  const project = detail.data || hit;
  const websiteBase = catalogWebsiteBase(provider, detail.data?.website_url, hit.project_id, hit.slug);
  const versionFilter = (field: 'game' | 'loader', value: string) => {
    if (installContext) return;
    if (field === 'game') { setGame(value); if (!value && caps.loader_requires_game_version) setLoader(''); }
    else setLoader(value);
    setOffset(0); setVersionId(null);
  };
  const gameOptions = [...new Set([...(dictionaries?.game_versions.map(option => option.id) || []), ...initialGames])];
  const loaderOptions = dictionaries?.loaders || caps.loaders;
  const versionsRef = useRef<HTMLDivElement>(null);
  const focusVersions = () => {
    setTab('versions');
    requestAnimationFrame(() => {
      versionsRef.current?.scrollIntoView({ behavior: 'smooth', block: 'start' });
      const firstBtn = versionsRef.current?.querySelector<HTMLButtonElement>('button[data-install-version="true"]:not(:disabled)');
      if (firstBtn) firstBtn.focus({ preventScroll: true });
      else versionsRef.current?.focus({ preventScroll: true });
    });
  };
  return (
    <WorkspaceDialog hidden={hidden} onMinimize={onMinimize} title="模组详情" layout="detail" fullscreen onClose={onClose} footer={<button type="button" className="ui-btn mc-btn mc-btn-gray" onClick={onClose}>返回模组列表</button>}>
      <section className="border-b-2 border-black bg-[#1d231b] px-4 py-5 sm:px-6">
        <div className="flex flex-wrap items-start justify-between gap-4">
          <div className="flex min-w-0 flex-1 items-start gap-4">
            <CatalogIcon url={project.icon_url} large />
            <div className="min-w-0">
              <div className="flex flex-wrap items-center gap-2">
                <span className="font-mono-code text-[10px] uppercase tracking-wider text-[#8e9988]">
                  {platformLabel(provider)}
                </span>
                {installContext && (
                  <span className="border border-[#46543c] bg-[#141b12] px-2 py-0.5 text-[10px] text-[#a2de87]">
                    MC {installContext.mcVersion} · {installContext.loader}
                  </span>
                )}
              </div>
              <h3 className="mt-2 break-words font-pixel text-lg leading-relaxed text-[#e5c158]">
                {project.name || '未命名模组'}
              </h3>
              <p className="mt-1 break-words text-xs text-[#8e9988]">
                {project.authors?.map(author => author.name).join('、') || '作者未提供'}
              </p>
              <p className="mt-2 max-w-4xl break-words text-sm leading-6 text-[#bdc7b7]">
                {project.summary}
              </p>
            </div>
          </div>
          <div className="flex flex-wrap items-center gap-2 shrink-0">
            {installContext && tab !== 'versions' && (
              <button
                type="button"
                className="mc-btn mc-btn-green gap-1.5 !px-3.5 !py-2 !text-xs font-bold"
                onClick={focusVersions}
              >
                选择安装版本
              </button>
            )}
          </div>
        </div>
      </section>

      <div className="grid items-start gap-6 p-4 sm:p-8 lg:grid-cols-[minmax(0,1fr)_300px] lg:gap-8">
        <aside className="order-last min-w-0 border-2 border-black bg-[#1a2017] p-4 lg:sticky lg:top-6">
          {installContext && (
            <button
              type="button"
              className={
                tab === 'versions'
                  ? `${catalogButton} mb-4 w-full font-bold !border-[#60884a] !text-[#c8edb6]`
                  : 'mc-btn mc-btn-green mb-4 w-full gap-2 !py-2.5 !text-xs font-bold'
              }
              onClick={focusVersions}
            >
              {tab === 'versions' ? '定位到版本列表' : '选择安装版本'}
            </button>
          )}
          <h4 className="font-pixel text-xs text-[#e5c158]">项目信息</h4>
          <dl className="mt-4 grid grid-cols-2 gap-3 text-xs lg:grid-cols-1">
            {[['来源', platformLabel(provider)], ['下载', project.downloads == null ? '未提供' : project.downloads.toLocaleString('zh-CN')], ['更新', catalogDate(project.updated_at)]].map(([label, value]) => (
              <div key={label}>
                <dt className="text-[#8e9988]">{label}</dt>
                <dd className="mt-1 break-words leading-6">{value}</dd>
              </div>
            ))}
          </dl>
          <div className="mt-4 border-t border-[#35402e] pt-3">
            <h5 className="text-xs text-[#b6cbaa]">运行环境</h5>
            <p className="mt-2 break-words text-xs leading-6 text-[#9aab90]">
              {project.project_environments?.length ? project.project_environments.map(catalogEnvironment).join('、') : '平台未提供'}
            </p>
            <p className="mt-2 text-[11px] text-[#d6b893]">兼容性请以具体版本为准。</p>
          </div>
          {detail.data?.website_url && (
            <button className={`${catalogButton} mt-4 w-full`} onClick={() => setExternal(detail.data!.website_url!)}>
              官方项目链接
            </button>
          )}
        </aside>

        <main className="min-w-0">
          <div role="group" aria-label="项目详情视图" className="mb-5 flex border-b-2 border-black">
            {([
              ['versions', installContext ? '选择安装版本' : '发布版本'],
              ['description', '模组介绍'],
            ] as const).map(([value, label]) => (
              <button
                key={value}
                type="button"
                aria-pressed={tab === value}
                className={`border-b-2 px-5 py-3 text-sm font-medium transition-colors ${
                  tab === value
                    ? 'border-[#87cf69] bg-[#2a3524] text-[#c8edb6]'
                    : 'border-transparent text-[#8e9988] hover:text-[#cad8c2]'
                }`}
                onClick={() => setTab(value)}
              >
                {label}
              </button>
            ))}
          </div>

          {tab === 'description' ? (
            <>
              <CatalogStatus loading={detail.loading} error={detail.error} retry={() => setRevision(value => value + 1)} />
              {detail.data && (
                <CatalogRichText
                  baseUrl={websiteBase}
                  body={detail.data.description || ''}
                  format={detail.data.description_format}
                  onLink={setExternal}
                />
              )}
            </>
          ) : (
            <div ref={versionsRef} tabIndex={-1} className="outline-none">
              {installContext ? (
                <div className="flex flex-wrap items-center justify-between gap-2 border border-black bg-[#1a1e18] px-3 py-2.5 text-xs">
                  <span className="text-[#a2de87]">
                    当前环境：Minecraft {installContext.mcVersion} · {installContext.loader}
                  </span>
                  <span className="text-[#8e9988]">
                    点击对应版本的「使用此版本」，检查完成后确认安装
                  </span>
                </div>
              ) : (
                <div className="flex flex-wrap items-center gap-3 border border-black bg-[#1a1e18] p-3">
                  <label className="flex min-w-0 flex-1 items-center gap-2 text-xs text-[#97a391]">
                    <span className="shrink-0">MC 版本</span>
                    <select value={game} onChange={event => versionFilter('game', event.target.value)} className={catalogInput}>
                      <option value="">不限</option>
                      {gameOptions.map(value => <option key={value} value={value}>{value}</option>)}
                    </select>
                  </label>
                  <label className="flex min-w-0 flex-1 items-center gap-2 text-xs text-[#97a391]">
                    <span className="shrink-0">加载器</span>
                    <select value={loader} disabled={caps.loader_requires_game_version && !game} onChange={event => versionFilter('loader', event.target.value)} className={catalogInput}>
                      <option value="">不限</option>
                      {loaderOptions.map(option => <option key={option.id} value={option.id}>{option.label || option.id}{option.browse_only ? '（仅浏览）' : ''}</option>)}
                    </select>
                  </label>
                  {caps.loader_requires_game_version && !game && <p className="w-full text-[11px] text-[#d6b893]">筛选加载器前，请先选择 MC 版本。</p>}
                  {(initialGames.length > 1 || initialLoaders.length > 1) && <p className="w-full text-[11px] text-[#d6b893]">多选条件未自动带入，请选择要核对的版本。</p>}
                </div>
              )}

              <CatalogStatus loading={versions.loading} error={versions.error} retry={() => setRevision(value => value + 1)} />

              {versions.data && (
                <>
                  <div className="my-4 flex items-center justify-between gap-3 text-xs text-[#8e9988]">
                    <span>版本 · {versions.data.pagination.returned}</span>
                    <span>MC {installContext ? installContext.mcVersion : (game || '不限')} · {installContext ? installContext.loader : (loader || '全部加载器')}</span>
                  </div>

                  {versions.data.versions.length ? (
                    <div className="space-y-3">
                      {versions.data.versions.map(item => {
                        const selected = versionId === item.version_id;
                        const channel = item.release_type?.toLowerCase();
                        const channelStyle = channel === 'release' ? 'border-[#3f6b32] bg-[#1f3319] text-[#87cf69]' : channel === 'beta' ? 'border-[#31527a] bg-[#17263a] text-[#79b8ff]' : channel === 'alpha' ? 'border-[#7a5a24] bg-[#33260f] text-[#e5c158]' : 'border-[#46543b] bg-[#1a1e18] text-[#8e9988]';

                        const itemSupportsMc = !installContext || item.game_versions.includes(installContext.mcVersion);
                        const isSuppLoader = !installContext || ['fabric', 'forge', 'neoforge'].includes(normalizedContextLoader);
                        const itemSupportsLoader = isSuppLoader && (!installContext || item.loaders.some(l => normalizeLoader(l) === normalizedContextLoader));
                        const isItemCompatible = itemSupportsMc && itemSupportsLoader;
                        const itemIncompReason = !isSuppLoader
                          ? `当前模组管理仅支持 Fabric、Forge、NeoForge，不支持「${installContext?.loader}」加载器`
                          : !itemSupportsMc && !itemSupportsLoader
                          ? `此版本未声明支持当前实例的 Minecraft ${installContext?.mcVersion} 及 ${installContext?.loader} 加载器`
                          : !itemSupportsMc
                          ? `此版本未声明支持当前实例的 Minecraft ${installContext?.mcVersion}`
                          : !itemSupportsLoader
                          ? `此版本未声明支持当前实例的 ${installContext?.loader} 加载器`
                          : '';

                        return (
                          <article key={item.version_id} className={`min-w-0 border-2 ${selected ? 'border-[#60884a] bg-[#252f20]' : 'border-black bg-[#1b2118]'}`}>
                            <div className="flex flex-col gap-3 p-4 sm:flex-row sm:items-center sm:justify-between">
                              <button
                                type="button"
                                className="flex min-w-0 flex-1 items-start gap-3 text-left focus-visible:outline focus-visible:outline-2 focus-visible:outline-[#87cf69]"
                                onClick={() => setVersionId(previous => previous === item.version_id ? null : item.version_id)}
                                aria-expanded={selected}
                              >
                                <span aria-label={`发布类型：${item.release_type || '未提供'}`} className={`flex h-10 w-10 shrink-0 items-center justify-center border font-mono-code text-lg font-bold ${channelStyle}`}>
                                  {channel === 'release' ? 'R' : channel === 'beta' ? 'B' : channel === 'alpha' ? 'A' : '?'}
                                </span>
                                <span className="min-w-0 flex-1">
                                  <span className="block break-words text-sm font-bold text-[#e2e9da]">
                                    {item.name || item.version_number || '未命名版本'}
                                  </span>
                                  <span className="mt-2 flex flex-wrap gap-1.5">
                                    {item.game_versions.slice(0, 4).map(value => (
                                      <span key={value} className="border border-[#35402e] bg-[#151a12] px-2 py-0.5 text-[11px] text-[#b6cbaa]">
                                        MC {value}
                                      </span>
                                    ))}
                                    {item.game_versions.length > 4 && (
                                      <span aria-label={`另有 ${item.game_versions.length - 4} 个 MC 版本，展开查看`} className="px-1 py-0.5 text-[11px] text-[#8e9988]">
                                        +{item.game_versions.length - 4}
                                      </span>
                                    )}
                                    {item.loaders.slice(0, 2).map(value => (
                                      <span key={value} className="border border-[#31527a] bg-[#17263a] px-2 py-0.5 text-[11px] text-[#a2c5ed]">
                                        {value}
                                      </span>
                                    ))}
                                    {item.loaders.length > 2 && (
                                      <span aria-label={`另有 ${item.loaders.length - 2} 个加载器，展开查看`} className="px-1 py-0.5 text-[11px] text-[#8e9988]">
                                        +{item.loaders.length - 2}
                                      </span>
                                    )}
                                    {installContext && !isItemCompatible && (
                                      <span className="border border-[#684333] bg-[#2b211a] px-2 py-0.5 text-[11px] text-[#edb49a]">
                                        不兼容
                                      </span>
                                    )}
                                  </span>
                                  <span className="mt-2 block text-[11px] text-[#8e9988]">
                                    {catalogDate(item.published_at)}{item.version_number && item.version_number !== item.name ? ` · ${item.version_number}` : ''}
                                  </span>
                                </span>
                              </button>

                              <div className="flex items-center gap-2 shrink-0 self-end sm:self-center">
                                {installContext && (
                                  <button
                                    type="button"
                                    data-install-version="true"
                                    disabled={!isItemCompatible}
                                    title={!isItemCompatible ? itemIncompReason : `使用版本 ${item.name || item.version_number}`}
                                    onClick={() => installContext.onSelectVersion({
                                      provider,
                                      project_id: hit.project_id,
                                      version_id: item.version_id,
                                    })}
                                    className={isItemCompatible
                                      ? 'mc-btn mc-btn-green gap-1.5 !px-3.5 !py-1.5 !text-xs font-bold'
                                      : 'mc-btn mc-btn-gray !px-3.5 !py-1.5 !text-xs opacity-50 cursor-not-allowed'}
                                  >
                                    使用此版本
                                  </button>
                                )}
                                <button
                                  type="button"
                                  onClick={() => setVersionId(previous => previous === item.version_id ? null : item.version_id)}
                                  className="mc-btn mc-btn-gray !px-2.5 !py-1.5 !text-xs text-[#b5c4a9]"
                                  aria-label={selected ? '收起版本详情' : '展开版本详情'}
                                >
                                  {selected ? '收起' : '详情'}
                                </button>
                              </div>
                            </div>

                            {selected && (
                              <div className="border-t border-[#35402e] bg-[#151a12] p-4">
                                <CatalogStatus loading={version.loading} error={version.error} retry={retryVersion} />
                                {version.data && (
                                  <CatalogVersionDetail
                                    baseUrl={websiteBase}
                                    version={version.data}
                                    onLink={setExternal}
                                    onRetry={retryVersion}
                                    provider={provider}
                                    projectId={hit.project_id}
                                    installContext={installContext}
                                  />
                                )}
                              </div>
                            )}
                          </article>
                        );
                      })}
                    </div>
                  ) : (
                    <p className="border-2 border-black bg-[#1a2017] p-8 text-sm text-[#8e9988]">
                      {versions.data.truncated ? '读取范围已达上限，请缩小 MC / 加载器条件。' : '没有符合条件的发布版本。'}
                    </p>
                  )}

                  <CatalogPagination
                    page={versions.data.pagination}
                    provider={provider}
                    offset={offset}
                    setOffset={value => { setOffset(value); setVersionId(null); }}
                    truncated={versions.data.truncated}
                  />

                  {versions.data.warning && (
                    <p className="mt-3 break-words text-xs text-[#d6b893]">
                      {versions.data.warning.startsWith('metadata_byte_budget_exceeded') ? '版本列表内容较多，请缩小 MC / 加载器条件后重试。' : '部分版本信息暂不可用，请调整筛选或稍后重试。'}
                    </p>
                  )}
                </>
              )}
            </div>
          )}
        </main>
      </div>
      {external && <CatalogExternalLink hidden={hidden} onMinimize={onMinimize} url={external} onClose={() => setExternal(null)} />}
    </WorkspaceDialog>
  );
}

function CatalogVersionDetail({
  version,
  baseUrl,
  onLink,
  onRetry,
  provider,
  projectId,
  installContext,
}: {
  version: CatalogVersion;
  baseUrl: string;
  onLink: (url: string) => void;
  onRetry: () => void;
  provider?: CatalogProvider;
  projectId?: string;
  installContext?: CatalogInstallContext;
}) {
  const environment = version.environment == null ? '未提供' : typeof version.environment === 'string' ? catalogEnvironment(version.environment) : '请参阅官方说明';
  const relation: Record<string, string> = { required: '必需', optional: '可选', incompatible: '不兼容', embedded: '内嵌', tool: '工具', include: '包含', unknown: '未知' };
  const incompleteDependencies = version.dependencies_truncated || version.dependencies?.some(dependency => ['unavailable', 'budget', 'version_mismatch'].includes(dependency.resolution || ''));

  const targetLoader = installContext ? normalizeLoader(installContext.loader) : '';
  const isSupportedLoader = !installContext || ['fabric', 'forge', 'neoforge'].includes(targetLoader);
  const supportsMc = !installContext || version.game_versions.includes(installContext.mcVersion);
  const supportsLoader = isSupportedLoader && (!installContext || version.loaders.some(l => {
    const norm = normalizeLoader(l);
    return norm === targetLoader;
  }));
  const isCompatible = supportsMc && supportsLoader;
  const incompReason = !isSupportedLoader
    ? `当前模组管理仅支持 Fabric、Forge、NeoForge，不支持「${installContext?.loader}」加载器`
    : !supportsMc && !supportsLoader
    ? `此版本未声明支持当前实例的 Minecraft ${installContext?.mcVersion} 及 ${installContext?.loader} 加载器`
    : !supportsMc
    ? `此版本未声明支持当前实例的 Minecraft ${installContext?.mcVersion}`
    : !supportsLoader
    ? `此版本未声明支持当前实例的 ${installContext?.loader} 加载器`
    : '';

  return (
    <section>
      {installContext && !isCompatible && (
        <p role="alert" className="mb-4 border border-[#684333] bg-[#2b211a] p-2.5 text-xs text-[#edb49a]">
          ⚠️ {incompReason}
        </p>
      )}

      <h5 className="text-sm font-bold text-[#e5c158]">版本信息</h5>
      <dl className="mt-3 grid gap-3 text-xs sm:grid-cols-2">
        {[['版本号', version.version_number || '未提供'], ['运行环境', environment]].map(([label, value]) => (
          <div key={label}>
            <dt className="text-[#8e9988]">{label}</dt>
            <dd className="mt-1 break-words leading-6 text-[#bdc7b7]">{value}</dd>
          </div>
        ))}
      </dl>

      <details className="mt-4 border border-[#35402e] bg-[#1b2118] p-3">
        <summary className="cursor-pointer text-xs text-[#b6cbaa] focus-visible:outline focus-visible:outline-[#87cf69]">
          支持版本与加载器 · {version.game_versions.length} 个 MC 版本 / {version.loaders.length} 个加载器
        </summary>
        <div className="mc-scrollbar mt-3 max-h-48 overflow-y-auto">
          <h6 className="mb-2 text-xs text-[#8e9988]">Minecraft</h6>
          <div className="flex flex-wrap gap-1.5">
            {version.game_versions.map(value => (
              <span key={value} className="border border-[#35402e] bg-[#151a12] px-2 py-0.5 text-[11px] text-[#b6cbaa]">{value}</span>
            ))}
            {!version.game_versions.length && <span className="text-xs text-[#8e9988]">未提供</span>}
          </div>
          <h6 className="mb-2 mt-3 text-xs text-[#8e9988]">加载器</h6>
          <div className="flex flex-wrap gap-1.5">
            {version.loaders.map(value => (
              <span key={value} className="border border-[#31527a] bg-[#17263a] px-2 py-0.5 text-[11px] text-[#a2c5ed]">{value}</span>
            ))}
            {!version.loaders.length && <span className="text-xs text-[#8e9988]">未提供</span>}
          </div>
        </div>
      </details>

      <div className="mt-5 flex items-center justify-between gap-3">
        <h5 className="text-sm font-bold text-[#e5c158]">依赖模组</h5>
        {incompleteDependencies && <button type="button" className={catalogButton} onClick={onRetry} aria-label="重试加载依赖信息">重试</button>}
      </div>

      {version.dependencies?.length ? (
        <ul className="mt-3 grid gap-2 sm:grid-cols-2">
          {version.dependencies.map((dependency, index) => (
            <li key={`${dependency.project_id}:${dependency.version_id}:${index}`} className="flex min-w-0 items-start gap-3 border border-[#35402e] bg-[#1b2118] p-3">
              <CatalogIcon url={dependency.icon_url} />
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-2">
                  <h6 className="break-words text-sm font-bold text-[#dce5d5]">{dependency.project_name || dependency.file_name || '名称暂不可用'}</h6>
                  <span className="border border-[#46543b] px-1.5 py-0.5 text-[10px] text-[#b6cbaa]">{relation[dependency.relation] || '其他关系'}</span>
                </div>
                {dependency.summary && <p className="mt-1 line-clamp-2 break-words text-xs leading-5 text-[#8e9988]">{dependency.summary}</p>}
                {dependency.version_name && <p className="mt-1 break-words text-[11px] text-[#8e9988]">{dependency.version_name}</p>}
                {!dependency.project_name && <p className="mt-1 text-xs text-[#8e9988]">{dependency.resolution === 'file_only' ? '文件依赖' : dependency.resolution === 'version_mismatch' ? '依赖版本信息不匹配' : dependency.resolution === 'budget' ? '项目信息暂未加载' : '平台暂未返回项目信息'}</p>}
              </div>
            </li>
          ))}
        </ul>
      ) : (
        <p className="mt-3 text-xs text-[#8e9988]">{version.dependencies === null ? '平台未提供依赖信息。' : '此版本未声明依赖项。'}</p>
      )}

      {version.dependencies_truncated && <p role="status" className="mt-3 text-xs text-[#d6b893]">部分依赖的名称与图标暂未加载，依赖条目已保留。</p>}

      <h5 className="mb-3 mt-5 text-sm font-bold text-[#e5c158]">更新日志</h5>
      <CatalogRichText baseUrl={baseUrl} body={version.changelog || ''} format={version.changelog_format} onLink={onLink} />

      {installContext && provider && projectId && (
        <div className="mt-5 border-t border-[#35402e] pt-4">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <p className="text-xs text-[#8e9988]">
              {isCompatible
                ? `版本 ${version.name || version.version_number} 与当前环境兼容，选择后将检查依赖并确认安装。`
                : incompReason}
            </p>
            <button
              type="button"
              disabled={!isCompatible}
              title={!isCompatible ? incompReason : undefined}
              onClick={() => installContext.onSelectVersion({
                provider,
                project_id: projectId,
                version_id: version.version_id,
              })}
              className={isCompatible ? 'mc-btn mc-btn-green gap-2 !px-4 !py-2 !text-xs font-bold' : 'mc-btn mc-btn-gray gap-2 !px-4 !py-2 !text-xs opacity-50 cursor-not-allowed'}
            >
              使用此版本
            </button>
          </div>
        </div>
      )}
    </section>
  );
}
