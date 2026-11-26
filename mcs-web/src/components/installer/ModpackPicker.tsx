import React, { useMemo, useRef, useState } from 'react';
import { ModpackItem, ModpackSourceProvider } from '../../types/installer';
import { fetchOfficialMcVersionsWithMeta, RemoteGameVersion } from '../../data/remote-versions';
import {
  MIN_SUPPORTED_MC_VERSION,
  isSupportedMcVersion,
  partitionMcVersions,
} from '../../utils/mc-version-policy';
import { formatVersionRange, formatLoaderRange } from '../../utils/version-range';
import { Search, Download, Globe, Box, Check, RefreshCw, AlertCircle, ChevronLeft, ChevronRight } from 'lucide-react';
import { ModpackDetailModal } from './ModpackDetailModal';
// 格式化下载量：>= 1000万展示千万，>= 1万展示万，其余展示千或原始数字
function formatDownloadCount(count: number): string {
  if (!count || isNaN(count)) return '0';
  if (count >= 10000000) {
    return `${(count / 10000000).toFixed(1)}千万`;
  } else if (count >= 10000) {
    return `${(count / 10000).toFixed(1)}万`;
  } else if (count >= 1000) {
    return `${(count / 1000).toFixed(1)}k`;
  }
  return count.toString();
}

interface ModpackPickerProps {
  selectedModpack?: ModpackItem;
  selectedVersion?: any;
  onSelect: (modpack: ModpackItem, version?: any) => void;
}

export const ModpackPicker: React.FC<ModpackPickerProps> = ({ selectedModpack, selectedVersion, onSelect }) => {
  const [provider, setProvider] = useState<ModpackSourceProvider>('curseforge');
  const [searchQuery, setSearchQuery] = useState('');
  const [mcVersionFilter, setMcVersionFilter] = useState('all');
  const [loaderFilter, setLoaderFilter] = useState('all');
  const [sortBy, setSortBy] = useState<'relevance' | 'downloads' | 'updated' | 'newest'>('relevance');
  
  // 分页状态
  const [page, setPage] = useState(0);
  const pageSize = 16;
  const [totalCount, setTotalCount] = useState<number | null>(null);
  const searchRequest = useRef<AbortController | null>(null);
  const searchSequence = useRef(0);
  const cancelSearch = () => { searchSequence.current += 1; searchRequest.current?.abort(); };
  const switchProvider = (next: ModpackSourceProvider) => {
    if (next === provider) return;
    cancelSearch();
    setProvider(next); setSearchResults([]); setApiError(null); setTotalCount(null); setHasSearched(false); setPage(0);
  };

  const [isLoading, setIsLoading] = useState(false);
  const [apiError, setApiError] = useState<string | null>(null);
  const [searchResults, setSearchResults] = useState<ModpackItem[]>([]);
  const [hasSearched, setHasSearched] = useState(false);
  const [availableMcVersions, setAvailableMcVersions] = useState<RemoteGameVersion[]>([]);
  const [historicalMcCount, setHistoricalMcCount] = useState<number | null>(null);
  const [showHistoricalMc, setShowHistoricalMc] = useState(false);
  const [loadingVersions, setLoadingVersions] = useState(false);
  const [detailModpack, setDetailModpack] = useState<ModpackItem | null>(null);
  const [isDetailOpen, setIsDetailOpen] = useState(false);

  // 打开对话框或切换历史版本开关时，从后端接口拉取官方发布的正式 MC 版本
  React.useEffect(() => {
    const controller = new AbortController();
    setLoadingVersions(true);
    fetchOfficialMcVersionsWithMeta({
      includeHistorical: showHistoricalMc,
      signal: controller.signal,
    })
      .then((res) => {
        if (controller.signal.aborted) return;
        setAvailableMcVersions(res.items);
        if (typeof res.historical_count === 'number') {
          setHistoricalMcCount(res.historical_count);
        }
      })
      .catch((e) => {
        if (!controller.signal.aborted) {
          console.error('Failed to load MC versions for modpack picker:', e);
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoadingVersions(false);
      });

    return () => {
      controller.abort();
    };
  }, [showHistoricalMc]);

  const { visibleMcVersions, hiddenHistoricalCount } = useMemo(() => {
    const { supported, historical } = partitionMcVersions(
      availableMcVersions,
      (v) => v.id,
      (v) => v.supported,
    );
    if (showHistoricalMc) {
      return { visibleMcVersions: availableMcVersions, hiddenHistoricalCount: 0 };
    }
    return {
      visibleMcVersions: supported,
      hiddenHistoricalCount: Math.max(historicalMcCount ?? 0, historical.length),
    };
  }, [availableMcVersions, showHistoricalMc, historicalMcCount]);
  // 打开整合包选择页面时，自动执行一次首屏实时拉取（按综合热度）
  React.useEffect(() => {
    void handlePerformSearch(searchQuery, 0);
    return cancelSearch;
  }, [provider]);

  // 触发实时搜索或热门拉取 (支持 CurseForge / Modrinth 真实接口与分页)
  // 触发实时搜索或热门拉取 (支持参数即时覆盖，避免 React 异步状态闭包陈旧值问题)
  const handlePerformSearch = async (
    queryText: string,
    targetPage = 0,
    overrides?: {
      provider?: ModpackSourceProvider;
      mcVersion?: string;
      loader?: string;
      sortBy?: 'relevance' | 'downloads' | 'updated' | 'newest';
    }
  ) => {
    cancelSearch();
    const sequence = searchSequence.current;
    const controller = new AbortController();
    searchRequest.current = controller;
    const isCurrent = () => !controller.signal.aborted && sequence === searchSequence.current;
    setIsLoading(true);
    setApiError(null);
    setHasSearched(true);
    setPage(targetPage);

    const activeProvider = overrides?.provider ?? provider;
    const activeMcVersion = overrides?.mcVersion ?? mcVersionFilter;
    const activeLoader = overrides?.loader ?? loaderFilter;
    const activeSortBy = overrides?.sortBy ?? sortBy;

    try {
      const params = new URLSearchParams({
        provider: activeProvider,
        query: queryText,
        limit: pageSize.toString(),
        offset: (targetPage * pageSize).toString(),
        sort_by: activeSortBy,
      });
      if (activeMcVersion !== 'all') params.append('game_version', activeMcVersion);
      if (activeLoader !== 'all') params.append('loader', activeLoader);

      const resp = await fetch(`/api/modpacks/search?${params.toString()}`, { signal: controller.signal });
      if (!isCurrent()) return;
      if (resp.ok) {
        const data = await resp.json();
        if (!isCurrent()) return;
        const hits: ModpackItem[] = (data.hits || []).map((h: any) => {
          const rawDownloads = h.download_count ?? h.downloadCount ?? h.downloads ?? 0;
          return {
            id: h.id,
            provider: activeProvider,
            slug: h.slug,
            name: h.name,
            summary: h.summary || '',
            iconUrl: h.icon_url || h.iconUrl,
            downloadCount: Number(rawDownloads) || 0,
            gameVersions: h.game_versions || h.gameVersions || [],
            loaders: h.loaders || [],
            authors: h.authors || [],
            serverPackKind: 'standalone',
          };
        });
        setSearchResults(hits);
        setTotalCount(typeof data.total === 'number' && Number.isFinite(data.total) && data.total >= 0 ? data.total : null);
      } else {
        setApiError(`${activeProvider === 'curseforge' ? 'CurseForge' : 'Modrinth'} 暂时无法访问（HTTP ${resp.status}），请重试。`);
        setSearchResults([]);
        setTotalCount(null);
      }
    } catch (e: any) {
      if (!isCurrent()) return;
      setApiError(`网络请求失败: ${e.message || '无法连接到后端'}`);
      setSearchResults([]);
      setTotalCount(null);
    } finally {
      if (isCurrent()) setIsLoading(false);
    }
  };

  const totalPages = totalCount === null ? null : Math.max(1, Math.ceil(totalCount / pageSize));
  const hasNextPage = totalPages === null ? searchResults.length === pageSize : page < totalPages - 1;

  return (
    <div className="flex h-full min-h-0 flex-1 flex-col gap-3">
      {/* 平台 Tab 切换与搜索栏 */}
      <div className="flex shrink-0 flex-col gap-2 sm:flex-row sm:items-center">
        <div className="flex flex-wrap items-center gap-1 self-start bg-[#151813] border-2 border-black p-1">
          <button
            type="button"
            aria-pressed={provider === 'curseforge'}
            onClick={() => switchProvider('curseforge')}
            className={`px-3 py-2 text-xs font-mono-code flex items-center gap-2 transition-colors ${
              provider === 'curseforge'
                ? 'bg-[#31482a] text-[#b5f59d] font-bold'
                : 'text-[#9ea898] hover:text-white hover:bg-[#22271f]'
            }`}
          >
            <Globe size={13} />
            <span>CurseForge</span>
          </button>
          <button
            type="button"
            aria-pressed={provider === 'modrinth'}
            onClick={() => switchProvider('modrinth')}
            className={`px-3 py-2 text-xs font-mono-code flex items-center gap-2 transition-colors ${
              provider === 'modrinth'
                ? 'bg-[#31482a] text-[#b5f59d] font-bold'
                : 'text-[#9ea898] hover:text-white hover:bg-[#22271f]'
            }`}
          >
            <Globe size={13} />
            <span>Modrinth</span>
          </button>
        </div>

        {/* 关键字搜索输入框与搜索按钮 */}
        {(
          <div className="flex min-w-0 flex-1 items-center gap-2">
            <div className="relative flex-1">
              <Search size={14} className="absolute left-2.5 top-1/2 -translate-y-1/2 text-[#717c6b]" />
              <input
                type="text"
                aria-label="搜索整合包"
                placeholder={`搜索 ${provider === 'curseforge' ? 'CurseForge' : 'Modrinth'} 整合包…`}
                value={searchQuery}
                onKeyDown={(e) => { if (e.key === 'Enter') handlePerformSearch(searchQuery, 0); }}
                onChange={(e) => setSearchQuery(e.target.value)}
                className="w-full pl-8 pr-3 py-2 text-sm bg-[#151813] border-2 border-black text-[#e8ece1] placeholder-[#5f6958] font-mono-code focus:outline-none focus:border-[#5fd4f0]"
              />
            </div>
            <button
              type="button"
              disabled={isLoading}
              onClick={() => handlePerformSearch(searchQuery, 0)}
              className="ui-btn mc-btn mc-btn-green shrink-0"
            >
              {isLoading ? <RefreshCw size={12} className="animate-spin" /> : <Search size={12} />}
              <span>搜索</span>
            </button>
          </div>
        )}
      </div>

      {/* 快捷版本、Loader 与排序筛选器 */}
      {(
        <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 text-xs font-mono-code text-[#97a391] bg-[#1a1e18] px-3 py-2 border border-[#10120f]">
          <div className="flex flex-wrap items-center gap-3">
            <div className="flex items-center gap-1.5">
              <span>MC</span>
              <select
                aria-label="Minecraft 版本"
                value={mcVersionFilter}
                disabled={loadingVersions}
                onChange={(e) => { 
                  const nextVal = e.target.value;
                  setMcVersionFilter(nextVal); 
                  handlePerformSearch(searchQuery, 0, { mcVersion: nextVal }); 
                }}
                className="bg-[#121411] border border-black text-xs px-2 py-1.5 text-white font-mono-code disabled:opacity-50"
              >
                <option value="all">
                  {loadingVersions ? '正在获取版本…' : '全部版本'}
                </option>
                {mcVersionFilter !== 'all' && !visibleMcVersions.some((v) => v.id === mcVersionFilter) && (
                  <option value={mcVersionFilter}>
                    {mcVersionFilter} [历史]
                  </option>
                )}
                {visibleMcVersions.map((v) => {
                  const historical = !isSupportedMcVersion(v.id, v.supported);
                  return (
                    <option key={v.id} value={v.id}>
                      {v.id}{historical ? ' [历史]' : ''}
                    </option>
                  );
                })}
              </select>
              <label
                className="flex items-center gap-1 px-1.5 py-1 bg-[#121411] border border-[#2b3327] text-[11px] text-[#b4bdb0] cursor-pointer select-none"
                title={`默认仅列出 >= ${MIN_SUPPORTED_MC_VERSION} / 26.x+ 版本`}
              >
                <input
                  type="checkbox"
                  checked={showHistoricalMc}
                  onChange={(e) => {
                    const next = e.target.checked;
                    setShowHistoricalMc(next);
                    if (!next && mcVersionFilter !== 'all' && !isSupportedMcVersion(mcVersionFilter)) {
                      setMcVersionFilter('all');
                      void handlePerformSearch(searchQuery, 0, { mcVersion: 'all' });
                    }
                  }}
                  className="accent-[#e5c158]"
                />
                <span>历史版本</span>
                {!showHistoricalMc && hiddenHistoricalCount > 0 && (
                  <span className="text-[10px] text-[#e5c158]">+{hiddenHistoricalCount}</span>
                )}
              </label>
            </div>

            <div className="flex items-center gap-1.5">
              <span>Loader</span>
              <select
                aria-label="模组加载器"
                value={loaderFilter}
                onChange={(e) => { 
                  const nextLoader = e.target.value;
                  setLoaderFilter(nextLoader); 
                  handlePerformSearch(searchQuery, 0, { loader: nextLoader }); 
                }}
                className="bg-[#121411] border border-black text-xs px-2 py-1.5 text-white font-mono-code"
              >
                <option value="all">全部 Loader</option>
                <option value="neoforge">NeoForge</option>
                <option value="forge">Forge</option>
                <option value="fabric">Fabric</option>
              </select>
            </div>

            <div className="flex items-center gap-1.5">
              <span>排序</span>
              <select
                aria-label="排序"
                value={sortBy}
                onChange={(e) => { 
                  const nextSort = e.target.value as any;
                  setSortBy(nextSort); 
                  handlePerformSearch(searchQuery, 0, { sortBy: nextSort }); 
                }}
                className="bg-[#121411] border border-black text-xs px-2 py-1.5 text-white font-mono-code"
              >
                <option value="relevance">综合相关度</option>
                <option value="downloads">总下载量</option>
                <option value="updated">最新更新</option>
                <option value="newest">最新创建</option>
              </select>
            </div>
          </div>

          {/* 分页按钮 */}
          {hasSearched && !apiError && (
            <div className="flex items-center gap-2">
              <span className="text-xs text-[#97a391]">
                {totalCount !== null && `共 ${totalCount} 项 · `}{page + 1}{totalPages !== null && ` / ${totalPages}`} 页
              </span>
              <button
                type="button"
                disabled={page <= 0 || isLoading}
                onClick={() => handlePerformSearch(searchQuery, page - 1)}
                aria-label="上一页"
                className="ui-btn ui-btn-sm ui-btn-icon"
              >
                <ChevronLeft size={13} />
              </button>
              <button
                type="button"
                disabled={!hasNextPage || isLoading}
                onClick={() => handlePerformSearch(searchQuery, page + 1)}
                aria-label="下一页"
                className="ui-btn ui-btn-sm ui-btn-icon"
              >
                <ChevronRight size={13} />
              </button>
            </div>
          )}
        </div>
      )}

      {/* 结果渲染区域 */}
      {isLoading ? (
        <div role="status" className="flex-1 content-center bg-[#171a15] border-2 border-black p-12 text-center text-xs text-[#a4ad9f] font-mono-code space-y-2">
          <RefreshCw size={24} className="mx-auto animate-spin text-[#5fd4f0]" />
          <div>正在搜索 {provider === 'curseforge' ? 'CurseForge' : 'Modrinth'}…</div>
        </div>
      ) : searchResults.length > 0 ? (
        <div className="grid min-h-0 flex-1 grid-cols-1 content-start gap-3 overflow-y-auto pr-1 pb-1 mc-scrollbar lg:grid-cols-2 2xl:grid-cols-3">
          {searchResults.map((pack) => {
            const isSelected = selectedModpack?.id === pack.id;
            return (
              <article
                key={pack.id}
                className={`relative flex min-h-[164px] gap-3 border-2 p-3 transition-colors ${
                  isSelected
                    ? 'border-[#70c957] bg-[#273521]'
                    : 'border-black bg-[#1b1f19] hover:bg-[#232c1e] hover:border-[#526747]'
                }`}
              >
                <button
                  type="button"
                  aria-label={`查看 ${pack.name} 详情`}
                  onClick={() => {
                    onSelect(pack);
                    setDetailModpack(pack);
                    setIsDetailOpen(true);
                  }}
                  className="absolute inset-0 cursor-pointer focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-[#8cdb70]"
                />
                <div className="pointer-events-none relative h-12 w-12 shrink-0 overflow-hidden border-2 border-black bg-[#121411] flex items-center justify-center sm:h-14 sm:w-14">
                  <Box size={24} className="text-[#64755a]" />
                  {pack.iconUrl && (
                    <img src={pack.iconUrl} alt="" loading="lazy" onError={(event) => { event.currentTarget.style.display = 'none'; }} className="absolute inset-0 h-full w-full object-contain" />
                  )}
                </div>
                <div className="pointer-events-none flex min-w-0 flex-1 flex-col">
                  <div className="flex items-start justify-between gap-2">
                    <h4 className="line-clamp-2 break-words text-base font-bold leading-snug text-[#f0f4ea]">{pack.name}</h4>
                    {isSelected && <Check size={17} aria-label="已选择" className="mt-0.5 shrink-0 text-[#8cdb70]" />}
                  </div>
                  <p className="mt-1.5 line-clamp-2 break-words text-sm leading-relaxed text-[#a5b09d]">{pack.summary || '暂无简介'}</p>
                  <div className="mt-auto pt-3 text-xs leading-relaxed text-[#b7c4ad] font-mono-code">
                    <div className="flex flex-wrap gap-1.5">
                      <span className="border border-[#46543b] bg-[#151c12] px-1.5 py-0.5">{formatVersionRange(pack.gameVersions)}</span>
                      <span className="border border-[#46543b] bg-[#151c12] px-1.5 py-0.5 text-[#9bc788]">{formatLoaderRange(pack.loaders)}</span>
                    </div>
                    <div className="mt-2 flex items-center justify-between gap-2">
                      <span className="flex items-center gap-1.5 text-[#85947a]">
                        {pack.downloadCount > 0 && <><Download size={13} />{formatDownloadCount(pack.downloadCount)}</>}
                      </span>
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          setDetailModpack(pack);
                          setIsDetailOpen(true);
                        }}
                        className="ui-btn ui-btn-sm pointer-events-auto relative"
                      >
                        详情
                      </button>
                    </div>
                  </div>
                </div>
              </article>
            );
          })}
        </div>
      ) : (
        <div className="flex-1 content-center bg-[#171a15] border-2 border-black p-8 text-center text-xs text-[#8e9b88] font-mono-code space-y-2">
          {apiError ? (
            <div className="text-[#e88787] flex items-center justify-center gap-2">
              <AlertCircle size={15} />
              <span>{apiError}</span>
            </div>
          ) : hasSearched ? (
            <div>未找到整合包，试试其他关键词或筛选条件。</div>
          ) : (
            <div>搜索整合包名称，或浏览热门项目。</div>
          )}
        </div>
      )}
      {/* 整合包详情与依赖模组弹窗 */}
      <ModpackDetailModal
        modpack={detailModpack}
        selectedVersion={detailModpack && selectedModpack && detailModpack.provider.toLowerCase().replace('_', '') === selectedModpack.provider.toLowerCase().replace('_', '') && detailModpack.id === selectedModpack.id ? selectedVersion : undefined}
        isOpen={isDetailOpen}
        onClose={() => setIsDetailOpen(false)}
        onSelectAndInstall={(pack, ver) => {
          onSelect(pack, ver);
          setIsDetailOpen(false);
        }}
      />
    </div>
  );
};
