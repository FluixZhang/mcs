import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { InstallTargetType } from '../../types/installer';
import {
  fetchRecommendedJava,
  fetchServerLoaderVersions,
  fetchServerMcVersions,
  ServerVersionApiError,
  type ServerLoaderItem,
  type ServerLoadersMeta,
  type ServerMcItem,
} from '../../data/remote-versions';
import {
  MIN_SUPPORTED_MC_VERSION,
  isReleaseMcVersion,
  isSupportedMcVersion,
} from '../../utils/mc-version-policy';
import {
  AlertTriangle,
  Check,
  Clock,
  Cpu,
  Database,
  HelpCircle,
  RefreshCw,
  ShieldAlert,
} from 'lucide-react';

interface BaseLoaderPickerProps {
  targetType: InstallTargetType;
  mcVersion: string;
  loaderVersion?: string;
  refreshToken?: number;
  onChange: (updates: { mcVersion: string; loaderVersion?: string; javaMajor?: number }) => void;
}

function channelTag(channel: string, nonstandard: boolean, rawType?: string | null): { text: string; cls: string } | null {
  if (channel === 'release' && !nonstandard) return null;
  if (channel === 'preview') {
    const label = rawType === 'snapshot' ? '快照' : nonstandard ? '预览·非标' : '测试版';
    return { text: label, cls: 'bg-[#2a2312] text-[#e5c158] border-[#6b5620]' };
  }
  return {
    text: nonstandard ? '非标准编号' : '类型未知',
    cls: 'bg-[#232620] text-[#b4bdb0] border-[#3e463a]',
  };
}

function isHistoricalServerMcItem(item: ServerMcItem): boolean {
  if (typeof item.supported === 'boolean') return !item.supported;
  if (item.support_tier === 'historical_unsupported') return true;
  return isReleaseMcVersion(item.version) && !isSupportedMcVersion(item.version);
}

export const BaseLoaderPicker: React.FC<BaseLoaderPickerProps> = ({
  targetType,
  mcVersion,
  loaderVersion,
  refreshToken = 0,
  onChange,
}) => {
  const [releaseOnly, setReleaseOnly] = useState(true);
  const [showHistorical, setShowHistorical] = useState(false);

  const [mcItems, setMcItems] = useState<ServerMcItem[]>([]);
  const [mcTotal, setMcTotal] = useState(0);
  const [mcHistoricalCount, setMcHistoricalCount] = useState<number | null>(null);
  const [mcNextCursor, setMcNextCursor] = useState<string | null>(null);
  const [loadingMc, setLoadingMc] = useState(false);
  const [loadingMoreMc, setLoadingMoreMc] = useState(false);
  const [mcError, setMcError] = useState<string | null>(null);

  const [loaderItems, setLoaderItems] = useState<ServerLoaderItem[]>([]);
  const [loaderTotal, setLoaderTotal] = useState(0);
  const [loaderNextCursor, setLoaderNextCursor] = useState<string | null>(null);
  const [loaderMeta, setLoaderMeta] = useState<ServerLoadersMeta | null>(null);
  const [loadingLoader, setLoadingLoader] = useState(false);
  const [loadingMoreLoader, setLoadingMoreLoader] = useState(false);
  const [loaderError, setLoaderError] = useState<{ code: string; message: string } | null>(null);

  const [currentJava, setCurrentJava] = useState<number | undefined>(undefined);
  const [currentJavaSource, setCurrentJavaSource] = useState<string | undefined>(undefined);

  const mcAbortRef = useRef<AbortController | null>(null);
  const loaderAbortRef = useRef<AbortController | null>(null);
  const onChangeRef = useRef(onChange);
  useEffect(() => {
    onChangeRef.current = onChange;
  }, [onChange]);

  // 1. 拉取后端过滤后的 Minecraft 列表
  const loadMcPage = useCallback(
    async (cursor?: string | null) => {
      const append = Boolean(cursor);
      if (!append) {
        mcAbortRef.current?.abort();
      }
      const ctrl = new AbortController();
      mcAbortRef.current = ctrl;
      if (append) setLoadingMoreMc(true);
      else {
        setLoadingMc(true);
        setMcError(null);
      }
      try {
        const page = await fetchServerMcVersions({
          releaseOnly,
          includeHistorical: showHistorical,
          limit: 60,
          cursor,
          signal: ctrl.signal,
        });
        if (ctrl.signal.aborted) return;
        setMcTotal(page.total);
        if (typeof page.historical_count === 'number' && Number.isFinite(page.historical_count)) {
          setMcHistoricalCount(page.historical_count);
        }
        setMcNextCursor(page.next_cursor ?? null);
        setMcItems((prev) => (append ? [...prev, ...page.items] : page.items));
      } catch (e) {
        if (ctrl.signal.aborted) return;
        if (e instanceof ServerVersionApiError && e.code === 'catalog_generation_expired' && append) {
          // 翻页期间目录代次被回收，自动从第一页刷新
          void loadMcPage(null);
          return;
        }
        const msg =
          e instanceof ServerVersionApiError && e.status === 503
            ? '版本元数据目录尚未同步完成或暂不可用，请稍后重试（或前往「系统管理 → 服务端版本元数据」触发同步）。'
            : (e as Error).message || '读取 Minecraft 版本列表失败';
        setMcError(msg);
        if (!append) {
          setMcItems([]);
          setMcNextCursor(null);
        }
      } finally {
        if (!ctrl.signal.aborted) {
          setLoadingMc(false);
          setLoadingMoreMc(false);
        }
      }
    },
    [releaseOnly, showHistorical],
  );

  useEffect(() => {
    void loadMcPage(null);
    return () => mcAbortRef.current?.abort();
  }, [loadMcPage, refreshToken]);

  // 2. 选中 MC 后同步 Java 要求（优先读当前目录项，pending 时再查后端 `/api/mc/versions/:id/java`）
  useEffect(() => {
    if (!mcVersion) {
      setCurrentJava(undefined);
      setCurrentJavaSource(undefined);
      return;
    }
    const item = mcItems.find((i) => i.version === mcVersion);
    if (item?.java_major != null) {
      setCurrentJava(item.java_major);
      setCurrentJavaSource(item.java_source);
      return;
    }
    const ctrl = new AbortController();
    setCurrentJava(undefined);
    setCurrentJavaSource(undefined);
    fetchRecommendedJava(mcVersion, ctrl.signal).then((javaVer) => {
      if (ctrl.signal.aborted) return;
      setCurrentJava(javaVer);
      setCurrentJavaSource(javaVer != null ? 'mojang' : undefined);
    });
    return () => ctrl.abort();
  }, [mcVersion, mcItems]);

  // 3. 选中 MC 后才请求 Loader 列表；切换 MC 或开关时中止旧请求并丢弃迟到响应
  const loadLoaderPage = useCallback(
    async (cursor?: string | null) => {
      if (!mcVersion) {
        setLoaderItems([]);
        setLoaderMeta(null);
        setLoaderError(null);
        setLoaderNextCursor(null);
        return;
      }
      if (targetType === 'vanilla') {
        setLoaderItems([]);
        setLoaderMeta(null);
        setLoaderError(null);
        setLoaderNextCursor(null);
        onChangeRef.current({
          mcVersion,
          loaderVersion: 'official-vanilla',
          ...(currentJava != null ? { javaMajor: currentJava } : {}),
        });
        return;
      }
      if (targetType !== 'neoforge' && targetType !== 'forge' && targetType !== 'fabric') {
        return;
      }

      const append = Boolean(cursor);
      if (!append) {
        loaderAbortRef.current?.abort();
      }
      const ctrl = new AbortController();
      loaderAbortRef.current = ctrl;
      if (append) setLoadingMoreLoader(true);
      else {
        setLoadingLoader(true);
        setLoaderError(null);
      }

      try {
        const page = await fetchServerLoaderVersions({
          mc: mcVersion,
          loader: targetType,
          releaseOnly,
          limit: 60,
          cursor,
          signal: ctrl.signal,
        });
        if (ctrl.signal.aborted) return;
        setLoaderTotal(page.total);
        setLoaderMeta(page.meta);
        setLoaderNextCursor(page.next_cursor ?? null);
        setLoaderItems((prev) => (append ? [...prev, ...page.items] : page.items));
      } catch (e) {
        if (ctrl.signal.aborted) return;
        if (e instanceof ServerVersionApiError && e.code === 'catalog_generation_expired' && append) {
          void loadLoaderPage(null);
          return;
        }
        const code = e instanceof ServerVersionApiError ? e.code : 'network_error';
        const message =
          code === 'mc_release_time_unknown'
            ? `Minecraft ${mcVersion} 缺少官方发布时间，无法应用 Fabric 五天（120 小时）列表规则。`
            : e instanceof ServerVersionApiError && e.status === 503
              ? '无法读取上游候选列表或元数据尚未就绪，请点击重试（不要误判为无兼容版本）。'
              : (e as Error).message || '读取 Loader 列表失败';
        setLoaderError({ code, message });
        if (!append) {
          setLoaderItems([]);
          setLoaderNextCursor(null);
          setLoaderMeta(null);
        }
      } finally {
        if (!ctrl.signal.aborted) {
          setLoadingLoader(false);
          setLoadingMoreLoader(false);
        }
      }
    },
    [mcVersion, targetType, releaseOnly, currentJava],
  );

  useEffect(() => {
    void loadLoaderPage(null);
    return () => loaderAbortRef.current?.abort();
  }, [mcVersion, targetType, releaseOnly, refreshToken]);

  const { visibleMcItems, hiddenHistoricalCount } = useMemo(() => {
    if (showHistorical) {
      return { visibleMcItems: mcItems, hiddenHistoricalCount: 0 };
    }
    const visible: ServerMcItem[] = [];
    let filteredOut = 0;
    for (const item of mcItems) {
      if (isHistoricalServerMcItem(item)) filteredOut += 1;
      else visible.push(item);
    }
    const serverHidden = mcHistoricalCount ?? 0;
    return {
      visibleMcItems: visible,
      hiddenHistoricalCount: Math.max(serverHidden, filteredOut),
    };
  }, [mcItems, showHistorical, mcHistoricalCount]);

  const displayedMcTotal = showHistorical
    ? mcTotal
    : mcHistoricalCount !== null
      ? mcTotal
      : Math.max(0, mcTotal - (mcItems.length - visibleMcItems.length));

  const handleToggleReleaseOnly = (next: boolean) => {
    setReleaseOnly(next);
    // 切换正式版开关时清空已选 Loader，避免保留被过滤掉的版本
    if (mcVersion && targetType !== 'vanilla') {
      onChange({ mcVersion, loaderVersion: undefined });
    }
  };

  const handleToggleShowHistorical = (next: boolean) => {
    setShowHistorical(next);
    if (!next && mcVersion && isReleaseMcVersion(mcVersion) && !isSupportedMcVersion(mcVersion)) {
      onChange({ mcVersion: '', loaderVersion: undefined });
    }
  };

  return (
    <div className="space-y-4">
      {/* 状态与筛选控制栏 */}
      <div className="bg-[#1e231c] border-2 border-[#10120f] p-3 text-xs flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-wrap items-center gap-2">
          <span className="w-2.5 h-2.5 bg-[#5fd4f0] inline-block shadow-inner" />
          <span className="text-[#e2e8dd] font-mono-code flex items-center gap-1.5">
            目标架构: <strong className="text-[#e5c158] uppercase">{targetType}</strong>
            <span className="text-[10px] text-[#8e9988] bg-[#121511] px-1.5 py-0.5 border border-[#2b3327] flex items-center gap-1">
              <Database size={11} className="text-[#5fd4f0]" />
              本地服务端元数据目录校验
            </span>
          </span>
          <label className="ml-1 flex items-center gap-1.5 text-xs font-mono-code text-[#dce5d6] bg-[#141812] border border-[#303a2b] px-2 py-1 cursor-pointer select-none">
            <input
              type="checkbox"
              checked={releaseOnly}
              onChange={(e) => handleToggleReleaseOnly(e.target.checked)}
              className="accent-[#5fd4f0]"
            />
            只显示正式版
          </label>
          <label
            className="flex items-center gap-1.5 text-xs font-mono-code text-[#dce5d6] bg-[#141812] border border-[#303a2b] px-2 py-1 cursor-pointer select-none"
            title={`默认仅显示受支持版本（>= ${MIN_SUPPORTED_MC_VERSION} / 26.x+）`}
          >
            <input
              type="checkbox"
              checked={showHistorical}
              onChange={(e) => handleToggleShowHistorical(e.target.checked)}
              className="accent-[#e5c158]"
            />
            <span>显示历史版本</span>
            {!showHistorical && hiddenHistoricalCount > 0 && (
              <span className="text-[10px] text-[#e5c158]">+{hiddenHistoricalCount}</span>
            )}
          </label>
        </div>
        <div className="flex items-center gap-1.5 text-[#a8b3a0] font-mono-code text-[11px]">
          <Cpu size={13} className="text-[#e5c158]" />
          <span>
            所需运行时:{' '}
            {currentJava != null ? (
              <strong className="text-[#7be068]">
                Java {currentJava}
                {currentJavaSource === 'rule_fallback' && '（规则推断）'}
              </strong>
            ) : mcVersion ? (
              <span className="text-[#7d8677] italic">Java 由后端在安装时确定</span>
            ) : (
              <span className="text-[#7d8677] italic">（请先选择 MC 版本）</span>
            )}
          </span>
        </div>
      </div>

      <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
        {/* 1. Minecraft 游戏版本列表 */}
        <div className="space-y-1.5">
          <div className="flex items-center justify-between text-[11px] font-pixel text-[#a4ad9f]">
            <span>
              1. MINECRAFT 游戏版本 {displayedMcTotal > 0 ? `（${displayedMcTotal}）` : ''}
            </span>
            <div className="flex items-center gap-2">
              {loadingMc && <RefreshCw size={12} className="animate-spin text-[#5fd4f0]" />}
              <button
                type="button"
                onClick={() => void loadMcPage(null)}
                disabled={loadingMc}
                className="text-[11px] font-mono-code text-[#8fdf76] hover:underline disabled:opacity-50"
              >
                刷新
              </button>
            </div>
          </div>

          <div className="bg-[#191d17] border border-black px-2.5 py-1 text-xs font-mono-code flex items-center justify-between">
            <span className="text-[#7d8777]">当前已选 MC:</span>
            {mcVersion ? (
              <span className="text-[#7be068] font-bold flex items-center gap-1">
                <Check size={12} />
                <span>Minecraft {mcVersion}</span>
              </span>
            ) : (
              <span className="text-[#e5c158] italic flex items-center gap-1">
                <HelpCircle size={12} />
                <span>未选择 (请点击下方列表)</span>
              </span>
            )}
          </div>

          {mcError ? (
            <div
              role="alert"
              className="bg-[#291818] border-2 border-[#6b2b2b] p-4 text-xs text-[#f2b3b3] font-mono-code flex flex-col justify-between gap-3 h-[260px]"
            >
              <div className="flex items-start gap-2">
                <AlertTriangle size={16} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
                <div className="space-y-1">
                  <div className="font-bold text-[#ff8a8a]">读取 Minecraft 版本列表失败</div>
                  <p className="leading-relaxed text-[#dca0a0]">{mcError}</p>
                </div>
              </div>
              <button
                type="button"
                onClick={() => void loadMcPage(null)}
                className="mc-btn mc-btn-gray ui-btn ui-btn-sm self-start"
              >
                重试读取
              </button>
            </div>
          ) : loadingMc && visibleMcItems.length === 0 ? (
            <div className="bg-[#151813] border-2 border-black p-6 flex flex-col items-center justify-center gap-2 h-[260px] text-xs text-[#8e9988] font-mono-code">
              <RefreshCw size={20} className="animate-spin text-[#5fd4f0]" />
              <span>正在读取服务端版本目录…</span>
            </div>
          ) : visibleMcItems.length === 0 ? (
            <div className="bg-[#151813] border-2 border-black p-4 flex flex-col items-center justify-center gap-2 h-[260px] text-xs text-[#8e9988] font-mono-code text-center">
              <span>当前筛选条件下没有可列出的 Minecraft 版本。</span>
              <div className="flex flex-wrap items-center justify-center gap-2">
                {!showHistorical && (
                  <button
                    type="button"
                    onClick={() => handleToggleShowHistorical(true)}
                    className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                  >
                    显示历史版本（&lt; {MIN_SUPPORTED_MC_VERSION}）
                  </button>
                )}
                {releaseOnly && (
                  <button
                    type="button"
                    onClick={() => handleToggleReleaseOnly(false)}
                    className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                  >
                    关闭“只显示正式版”查看全部
                  </button>
                )}
              </div>
            </div>
          ) : (
            <div className="space-y-1 max-h-[260px] overflow-y-auto pr-1 mc-scrollbar border-2 border-black bg-[#151813] p-1.5">
              {visibleMcItems.map((meta) => {
                const isSelected = meta.version === mcVersion;
                const tag = channelTag(meta.channel, meta.nonstandard, meta.raw_type);
                const historical = isHistoricalServerMcItem(meta);
                return (
                  <button
                    key={meta.version}
                    type="button"
                    title={historical ? meta.unsupported_reason || `低于 ${MIN_SUPPORTED_MC_VERSION}，不支持官方 Bridge 兼容验证` : meta.reason}
                    onClick={() =>
                      onChange({
                        mcVersion: meta.version,
                        loaderVersion: targetType === 'vanilla' ? 'official-vanilla' : undefined,
                        ...(meta.java_major != null ? { javaMajor: meta.java_major } : {}),
                      })
                    }
                    className={`w-full text-left px-2.5 py-1.5 text-xs font-mono-code flex items-center justify-between gap-2 transition-colors ${
                      isSelected
                        ? 'bg-[#3b5e28] text-white font-bold border border-[#6bb847]'
                        : 'text-[#c6d1bf] hover:bg-[#232920]'
                    }`}
                  >
                    <div className="flex items-center gap-2 min-w-0">
                      {isSelected ? <Check size={12} className="text-[#5fd4f0] shrink-0" /> : <span className="w-3 shrink-0" />}
                      <span className="truncate">Minecraft {meta.version}</span>
                      {historical && (
                        <span
                          className="px-1 py-0.2 border border-[#5a4a1e] bg-[#241f10] text-[#e5c158] text-[10px] shrink-0"
                          title={meta.unsupported_reason || `低于 ${MIN_SUPPORTED_MC_VERSION}，不支持官方 Bridge 兼容验证`}
                        >
                          历史
                        </span>
                      )}
                      {tag && (
                        <span className={`px-1 py-0.2 border text-[10px] shrink-0 ${tag.cls}`}>
                          {tag.text}
                        </span>
                      )}
                    </div>
                    {meta.java_major != null && (
                      <span className="text-[10px] text-[#8fdf76] shrink-0">
                        Java {meta.java_major}
                      </span>
                    )}
                  </button>
                );
              })}
              {mcNextCursor && (
                <button
                  type="button"
                  disabled={loadingMoreMc}
                  onClick={() => void loadMcPage(mcNextCursor)}
                  className="w-full py-1.5 text-center text-xs font-mono-code text-[#a4dd87] hover:bg-[#1f261c] border border-[#2f3b28]"
                >
                  {loadingMoreMc ? '正在加载更多…' : '加载更多 Minecraft 版本'}
                </button>
              )}
            </div>
          )}
        </div>

        {/* 2. Loader 独立构建版本选择 */}
        <div className="space-y-1.5">
          <div className="flex items-center justify-between text-[11px] font-pixel text-[#a4ad9f]">
            <span>
              2. {targetType.toUpperCase()} 构建版本{' '}
              {targetType !== 'vanilla' && mcVersion && !loaderError ? `（${loaderTotal}）` : ''}
            </span>
            {loadingLoader && <RefreshCw size={12} className="animate-spin text-[#5fd4f0]" />}
          </div>

          <div className="bg-[#191d17] border border-black px-2.5 py-1 text-xs font-mono-code flex items-center justify-between">
            <span className="text-[#7d8777]">当前已选 Loader:</span>
            {targetType === 'vanilla' ? (
              <span className="text-[#7be068] font-bold">Mojang 官方 Server.jar</span>
            ) : loaderVersion ? (
              <span className="text-[#7be068] font-bold flex items-center gap-1">
                <Check size={12} />
                <span>{loaderVersion}</span>
              </span>
            ) : (
              <span className="text-[#e5c158] italic flex items-center gap-1">
                <HelpCircle size={12} />
                <span>未选择 (请点击下方构建)</span>
              </span>
            )}
          </div>

          {!mcVersion ? (
            <div className="bg-[#151813] border-2 border-black p-4 text-xs text-[#7d8777] font-mono-code flex flex-col items-center justify-center gap-1 h-[260px]">
              <HelpCircle size={20} className="text-[#555f4f]" />
              <span>请先在左侧选择目标 Minecraft 版本</span>
            </div>
          ) : targetType === 'vanilla' ? (
            <div className="bg-[#151813] border-2 border-black p-4 text-xs text-[#a2ae9d] font-mono-code flex flex-col justify-center h-[260px]">
              <div className="text-[#7be068] font-bold mb-1">官方正版 Mojang 原版服务端</div>
              <p className="text-[11px] leading-relaxed text-[#7e8a78]">
                Minecraft {mcVersion} · {currentJava != null ? `Java ${currentJava}` : 'Java 自动选择'}
              </p>
            </div>
          ) : loadingLoader && loaderItems.length === 0 ? (
            <div className="bg-[#151813] border-2 border-black p-6 flex flex-col items-center justify-center gap-2 h-[260px] text-xs text-[#8e9988] font-mono-code">
              <RefreshCw size={20} className="animate-spin text-[#e5c158]" />
              <span>正在查询适配 Minecraft {mcVersion} 的 {targetType.toUpperCase()} 构建…</span>
            </div>
          ) : loaderError ? (
            <div
              role="alert"
              className="bg-[#291818] border-2 border-[#6b2b2b] p-4 text-xs text-[#f2b3b3] font-mono-code flex flex-col justify-between gap-3 h-[260px]"
            >
              <div className="flex items-start gap-2">
                <AlertTriangle size={16} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
                <div className="space-y-1">
                  <div className="font-bold text-[#ff8a8a]">
                    {loaderError.code === 'mc_release_time_unknown'
                      ? '无法计算 Fabric 版本截止时间'
                      : `读取 ${targetType.toUpperCase()} 列表失败`}
                  </div>
                  <p className="leading-relaxed text-[#dca0a0]">{loaderError.message}</p>
                </div>
              </div>
              {loaderError.code !== 'mc_release_time_unknown' && (
                <button
                  type="button"
                  onClick={() => void loadLoaderPage(null)}
                  className="mc-btn mc-btn-gray ui-btn ui-btn-sm self-start"
                >
                  重试读取
                </button>
              )}
            </div>
          ) : loaderItems.length > 0 ? (
            <div className="space-y-1 max-h-[260px] overflow-y-auto pr-1 mc-scrollbar border-2 border-black bg-[#151813] p-1.5">
              {targetType === 'fabric' && loaderMeta && (
                <div className="px-2 py-1 mb-1 bg-[#1b2219] border border-[#2d3a27] text-[11px] font-mono-code text-[#9fb197] flex items-center gap-1.5">
                  <Clock size={11} className="shrink-0 text-[#e5c158]" />
                  <span>
                    仅显示 MC 发布 5 天后（{loaderMeta.fabric_cutoff_utc ?? 'UTC'} 后）发布的 Fabric Loader
                    {loaderMeta.excluded_missing_time_count > 0
                      ? ` · 另有 ${loaderMeta.excluded_missing_time_count} 条缺发布时间未列出`
                      : ''}
                  </span>
                </div>
              )}
              {loaderItems.map((item, idx) => {
                const isSelected = item.version === loaderVersion;
                const tag = channelTag(item.channel, item.nonstandard, item.raw_type);
                const disabled = !item.installable;
                return (
                  <button
                    key={item.version}
                    type="button"
                    disabled={disabled}
                    title={disabled ? item.uninstallable_reason || '不可安装' : item.reason}
                    onClick={() =>
                      onChange({
                        mcVersion,
                        loaderVersion: item.version,
                        ...(currentJava != null ? { javaMajor: currentJava } : {}),
                      })
                    }
                    className={`w-full text-left px-2.5 py-1.5 text-xs font-mono-code flex items-center justify-between gap-2 transition-colors ${
                      disabled
                        ? 'opacity-50 cursor-not-allowed text-[#7f8a78] bg-[#141612]'
                        : isSelected
                          ? 'bg-[#405436] text-white font-bold border border-[#72b55b]'
                          : 'text-[#c6d1bf] hover:bg-[#232920]'
                    }`}
                  >
                    <div className="flex items-center gap-2 min-w-0">
                      {isSelected ? <Check size={12} className="text-[#5fd4f0] shrink-0" /> : <span className="w-3 shrink-0" />}
                      <span className="truncate">{item.version}</span>
                      {tag && (
                        <span className={`px-1 py-0.2 border text-[10px] shrink-0 ${tag.cls}`}>
                          {tag.text}
                        </span>
                      )}
                      {disabled && (
                        <span className="px-1 py-0.2 border border-[#6b2b2b] bg-[#2a1717] text-[#ff8585] text-[10px] shrink-0">
                          不可安装
                        </span>
                      )}
                    </div>
                    <div className="flex items-center gap-1.5 shrink-0">
                      {idx === 0 && !disabled && (
                        <span className="text-[9px] bg-[#23351d] text-[#6feb52] px-1 py-0.2 border border-[#406830]">
                          LATEST
                        </span>
                      )}
                    </div>
                  </button>
                );
              })}
              {loaderNextCursor && (
                <button
                  type="button"
                  disabled={loadingMoreLoader}
                  onClick={() => void loadLoaderPage(loaderNextCursor)}
                  className="w-full py-1.5 text-center text-xs font-mono-code text-[#a4dd87] hover:bg-[#1f261c] border border-[#2f3b28]"
                >
                  {loadingMoreLoader ? '正在加载更多…' : '加载更多构建版本'}
                </button>
              )}
            </div>
          ) : (
            <div className="bg-[#1b1f19] border-2 border-[#3c4536] p-4 text-xs text-[#c7cec2] font-mono-code flex items-start gap-2.5 h-[260px]">
              <ShieldAlert size={18} className="shrink-0 mt-0.5 text-[#e5c158]" />
              <div className="space-y-1.5">
                <div className="font-bold text-[#e5c158]">
                  {targetType === 'fabric'
                    ? `Minecraft ${mcVersion} 暂无满足五天规则的 Fabric Loader`
                    : `${targetType.toUpperCase()} 暂无适配 Minecraft ${mcVersion} 的候选构建`}
                </div>
                {targetType === 'fabric' ? (
                  <p className="text-[11px] leading-relaxed text-[#9aa495]">
                    安装页仅列出在 Minecraft {mcVersion} 发布 5 天后（
                    {loaderMeta?.fabric_cutoff_utc ?? '120 小时后'}）发布的 Fabric Loader。
                    {loaderMeta && loaderMeta.excluded_before_cutoff_count > 0 && (
                      <> 当前有 {loaderMeta.excluded_before_cutoff_count} 条早期构建未满 5 天未列出。</>
                    )}
                    {loaderMeta && loaderMeta.excluded_missing_time_count > 0 && (
                      <> 另有 {loaderMeta.excluded_missing_time_count} 条缺少官方发布时间未列出。</>
                    )}
                  </p>
                ) : (
                  <p className="text-[11px] leading-relaxed text-[#9aa495]">
                    当前目录中未检测到明确声明支持 Minecraft <strong>{mcVersion}</strong> 的
                    {releaseOnly ? '正式' : ''}构建包。
                  </p>
                )}
                {releaseOnly && (
                  <button
                    type="button"
                    onClick={() => handleToggleReleaseOnly(false)}
                    className="mc-btn mc-btn-gray ui-btn ui-btn-sm mt-1"
                  >
                    关闭“只显示正式版”查看全部构建
                  </button>
                )}
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
