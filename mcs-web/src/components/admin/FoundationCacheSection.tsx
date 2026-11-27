import { useCallback, useEffect, useRef, useState } from 'react';
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  Copy,
  Database,
  Loader2,
  RefreshCw,
  Search,
  Trash2,
} from 'lucide-react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';

const endpoint = '/api/system/foundation-cache';
const pageSize = 50;
type CacheObject = { sha256: string; sha1: string; size: number; reference_count: number; example_path?: string | null };
type CachePage = { object_count: number; matched_count?: number; total_bytes: number; reference_count: number; indexed_at_ms: number | null; entries: CacheObject[]; offset: number; limit: number };
const number = (value: number) => value.toLocaleString('zh-CN');

function totalSize(bytes: number) {
  const exact = `${number(bytes)} 字节`;
  if (bytes < 1024) return exact;
  const units = ['KiB', 'MiB', 'GiB', 'TiB', 'PiB'];
  let size = bytes / 1024, unit = 0;
  while (size >= 1024 && unit < units.length - 1) { size /= 1024; unit++; }
  return `${size.toLocaleString('zh-CN', { maximumFractionDigits: 2 })} ${units[unit]}（${exact}）`;
}

function compactSize(bytes: number) {
  if (bytes < 1024) return `${number(bytes)} B`;
  const units = ['KiB', 'MiB', 'GiB', 'TiB'];
  let size = bytes / 1024, unit = 0;
  while (size >= 1024 && unit < units.length - 1) { size /= 1024; unit++; }
  return `${size.toLocaleString('zh-CN', { maximumFractionDigits: 2 })} ${units[unit]}`;
}

async function requireOk(response: Response) {
  if (response.ok) return;
  const body = await response.json().catch(() => null);
  if (response.status === 409) throw new Error('缓存正在使用中，请稍后重试。');
  if (response.status === 503) throw new Error('缓存目录暂不可用，请稍后刷新。');
  throw new Error(typeof body?.message === 'string' ? body.message : `请求失败：HTTP ${response.status}`);
}

export function FoundationCacheSection() {
  const [page, setPage] = useState<CachePage | null>(null);
  const [loading, setLoading] = useState(true);
  const [clearing, setClearing] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [filter, setFilter] = useState('');
  const [copiedHash, setCopiedHash] = useState<string | null>(null);
  const read = useRef<AbortController | null>(null);
  const alive = useRef(false);
  const locked = useRef(false);
  const filterMounted = useRef(false);

  const browse = useCallback(async (offset: number, query = '') => {
    read.current?.abort();
    const controller = new AbortController(); read.current = controller;
    setLoading(true); setError('');
    try {
      const q = query.trim();
      const params = new URLSearchParams({ offset: String(offset), limit: String(pageSize) });
      if (q) params.set('q', q);
      const response = await fetch(`${endpoint}?${params.toString()}`, { credentials: 'include', cache: 'no-store', signal: controller.signal });
      await requireOk(response);
      const data: CachePage = await response.json();
      if (!Array.isArray(data.entries) || !Number.isSafeInteger(data.object_count) || !Number.isSafeInteger(data.total_bytes) || !Number.isSafeInteger(data.reference_count)) throw new Error('缓存目录格式无效。');
      if (!controller.signal.aborted) setPage(data);
    } catch (e) { if (!controller.signal.aborted) setError((e as Error).message); }
    finally { if (!controller.signal.aborted) setLoading(false); }
  }, []);

  useEffect(() => {
    alive.current = true; void browse(0, '');
    return () => { alive.current = false; read.current?.abort(); };
  }, [browse]);

  useEffect(() => {
    if (!filterMounted.current) {
      filterMounted.current = true;
      return;
    }
    const timer = window.setTimeout(() => {
      void browse(0, filter);
    }, 250);
    return () => window.clearTimeout(timer);
  }, [filter, browse]);

  async function clear() {
    if (locked.current || !confirm) return;
    locked.current = true; setClearing(true); setError(''); setNotice('');
    try {
      const response = await fetch(`${endpoint}/clear`, { method: 'POST', credentials: 'include', headers: { 'Content-Type': 'application/json', 'X-MCS-Request': '1' }, body: JSON.stringify({ confirm: true }) });
      await requireOk(response);
      const result = await response.json();
      if (alive.current) {
        setConfirm(false); setFilter(''); setNotice(`已移除 ${number(result.removed_objects)} 个缓存对象（${compactSize(result.removed_bytes)}）。`);
        await browse(0, '');
      }
    } catch (e) { if (alive.current) setError((e as Error).message); }
    finally { locked.current = false; if (alive.current) setClearing(false); }
  }

  const copyHash = (sha256: string) => {
    void navigator.clipboard?.writeText(sha256).then(() => {
      setCopiedHash(sha256);
      window.setTimeout(() => setCopiedHash((cur) => (cur === sha256 ? null : cur)), 1500);
    });
  };

  const visibleEntries = page?.entries ?? [];
  const matchedCount = page ? (page.matched_count ?? page.object_count) : 0;
  const totalPages = page ? Math.max(1, Math.ceil(matchedCount / page.limit)) : 1;
  const currentPage = page ? Math.floor(page.offset / page.limit) + 1 : 1;

  return (
    <section
      className="flex flex-col bg-[#242823] text-[#e8ece1] min-h-full text-[13px]"
      aria-labelledby="foundation-cache-title"
    >
      {/* Header */}
      <header className="mc-section-header px-4 py-3 flex-wrap gap-3">
        <div className="flex items-start gap-2.5 min-w-0">
          <Database size={18} className="shrink-0 text-[#e5c158] mt-0.5" />
          <div className="min-w-0">
            <h2 id="foundation-cache-title" className="ui-panel-title">服务端基础缓存</h2>
            <p className="mt-0.5 text-xs font-mono-code text-[#8e9988]">
              服务端安装与 Bridge 验证复用的全局只读基础文件（按 SHA-256 去重）。
            </p>
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-2 ml-auto">
          <button
            type="button"
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm flex items-center gap-1.5"
            disabled={loading || clearing}
            title={loading || clearing ? '正在加载或清理缓存，请稍候' : '重新读取缓存目录'}
            onClick={() => void browse(0, filter)}
          >
            <RefreshCw size={12} className={loading ? 'animate-spin' : ''} />
            刷新缓存目录
          </button>
          <button
            type="button"
            className="mc-btn mc-btn-red ui-btn ui-btn-sm flex items-center gap-1.5 disabled:opacity-50"
            disabled={!page?.object_count || loading || clearing}
            title={
              loading || clearing
                ? '正在加载或清理缓存，请稍候'
                : !page?.object_count
                  ? '当前没有可清空的基础缓存对象'
                  : '清空全部服务端基础缓存对象'
            }
            onClick={() => { setError(''); setNotice(''); setConfirm(true); }}
          >
            <Trash2 size={12} />
            清空基础缓存
          </button>
        </div>
      </header>

      <div className="p-4 space-y-4">
        {loading && (
          <div role="status" className="flex items-center justify-center gap-2 py-10 text-xs font-mono-code text-[#a4ad9f]">
            <Loader2 size={15} className="animate-spin text-[#5fd4f0]" /> 正在读取缓存目录…
          </div>
        )}
        {notice && (
          <div role="status" className="border-2 border-black bg-[#142614] px-3 py-2 flex items-center gap-2 text-xs font-mono-code text-[#7be068]">
            <CheckCircle2 size={14} className="shrink-0 text-[#7be068]" />
            <span>{notice}</span>
          </div>
        )}
        {error && !confirm && (
          <div role="alert" className="border-2 border-[#6b2828] bg-[#2a1414] px-3 py-2 flex items-center gap-2 text-xs font-mono-code text-[#ff7373]">
            <AlertTriangle size={14} className="shrink-0 text-[#ff7373]" />
            <span>{error}</span>
          </div>
        )}

        {page && (
          <>
            {/* Summary KPI Cards */}
            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
              <div className="border-2 border-black bg-[#1b1f19] p-3">
                <div className="text-[11px] font-mono-code text-[#8e9988]">去重对象数</div>
                <div className="mt-1 text-lg font-bold font-mono-code text-[#e8ece1] tabular-nums">
                  {number(page.object_count)}
                </div>
              </div>
              <div className="border-2 border-black bg-[#1b1f19] p-3">
                <div className="text-[11px] font-mono-code text-[#8e9988]">逻辑总大小</div>
                <div className="mt-1 text-sm font-bold font-mono-code text-[#e8ece1] tabular-nums">
                  {compactSize(page.total_bytes)}
                </div>
                <div className="mt-0.5 text-[11px] font-mono-code text-[#7f8a78]">
                  共 {number(page.total_bytes)} B
                </div>
              </div>
              <div className="border-2 border-black bg-[#1b1f19] p-3" title="表示当前验证 Seed 与受管实例引用的总次数，并非下载次数">
                <div className="text-[11px] font-mono-code text-[#8e9988]">活跃引用数</div>
                <div className="mt-1 text-lg font-bold font-mono-code text-[#e5c158] tabular-nums">
                  {number(page.reference_count)}
                </div>
              </div>
              <div className="border-2 border-black bg-[#1b1f19] p-3">
                <div className="text-[11px] font-mono-code text-[#8e9988]">最近索引时间</div>
                <div className="mt-1 text-xs font-mono-code text-[#e8ece1]">
                  {page.indexed_at_ms == null ? '暂无记录' : new Date(page.indexed_at_ms).toLocaleString('zh-CN')}
                </div>
                <div className="mt-0.5 text-[11px] font-mono-code text-[#7f8a78]">
                  server-foundation/
                </div>
              </div>
            </div>

            {/* Filter & Object Table Card */}
            <div className="border-2 border-black bg-[#1b1f19]">
              <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex flex-wrap items-center justify-between gap-2">
                <div className="text-xs font-mono-code text-[#a4ad9f]">
                  {filter.trim()
                    ? `本页显示 ${visibleEntries.length} 条（匹配 ${number(matchedCount)} / 共 ${number(page.object_count)} 个对象）`
                    : `本页显示 ${visibleEntries.length} 条（共 ${number(page.object_count)} 个对象）`}
                </div>
                <div className="relative min-w-[240px]">
                  <Search size={12} className="absolute left-2 top-1/2 -translate-y-1/2 text-[#717d6b]" />
                  <input
                    type="text"
                    value={filter}
                    onChange={(e) => setFilter(e.target.value)}
                    placeholder="搜索名称 / 路径 / SHA-256 / SHA-1…"
                    className="mc-input w-full !pl-7 !py-1 text-xs"
                  />
                </div>
              </div>

              {visibleEntries.length ? (
                <div className="overflow-x-auto">
                  <table className="w-full text-left text-xs font-mono-code">
                    <caption className="sr-only">缓存对象</caption>
                    <thead className="bg-[#14170f] text-[#a4ad9f] border-b border-[#2a3124]">
                      <tr>
                        <th className="px-3 py-2">缓存文件</th>
                        <th className="px-3 py-2 text-right whitespace-nowrap">大小（字节）</th>
                        <th className="px-3 py-2 text-right whitespace-nowrap">引用数</th>
                        <th className="px-3 py-2 text-right whitespace-nowrap">操作</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-[#2a3124]">
                      {visibleEntries.map((obj) => (
                        <tr key={obj.sha256} className="hover:bg-[#20261e]">
                          <td className="break-all px-3 py-2.5">
                            {obj.example_path && (
                              <div className="text-[#e8ece1] font-semibold mb-0.5">
                                <bdi>{obj.example_path}</bdi>
                              </div>
                            )}
                            <div
                              className="text-[#9ca696]"
                              title={`SHA-256: ${obj.sha256}${obj.sha1 ? `\nSHA-1: ${obj.sha1}` : ''}`}
                            >
                              SHA-256: {obj.sha256.length > 12 ? `${obj.sha256.slice(0, 12)}…` : obj.sha256}
                            </div>
                          </td>
                          <td className="px-3 py-2.5 text-right whitespace-nowrap align-top">
                            <div className="text-[#e8ece1] tabular-nums">{compactSize(obj.size)}</div>
                            <div className="text-[11px] text-[#7f8a78] tabular-nums">{number(obj.size)}</div>
                          </td>
                          <td className="px-3 py-2.5 text-right align-top text-[#e5c158] tabular-nums">
                            {number(obj.reference_count)}
                          </td>
                          <td className="px-3 py-2.5 text-right align-top">
                            <button
                              type="button"
                              onClick={() => copyHash(obj.sha256)}
                              className="mc-btn mc-btn-gray ui-btn ui-btn-sm inline-flex items-center gap-1"
                              title={`复制完整 SHA-256：${obj.sha256}`}
                            >
                              {copiedHash === obj.sha256 ? <Check size={11} className="text-[#7be068]" /> : <Copy size={11} />}
                              {copiedHash === obj.sha256 ? '已复制' : '复制'}
                            </button>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              ) : (
                <div className="py-10 text-center text-xs font-mono-code text-[#8e9988]">
                  {filter.trim()
                    ? '没有匹配搜索条件的缓存对象。'
                    : page.object_count
                      ? '本页没有缓存对象。'
                      : '暂无缓存对象。'}
                </div>
              )}

              {(page.offset > 0 || page.offset + page.limit < matchedCount) && (
                <nav
                  aria-label="缓存对象分页"
                  className="px-3 py-2 bg-[#171a15] border-t-2 border-black flex items-center justify-between gap-2 text-xs font-mono-code"
                >
                  <button
                    type="button"
                    className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                    disabled={!page.offset}
                    onClick={() => void browse(Math.max(0, page.offset - page.limit), filter)}
                  >
                    上一页
                  </button>
                  <span className="text-[#a4ad9f]">
                    第 {currentPage} 页 / 共 {totalPages} 页
                  </span>
                  <button
                    type="button"
                    className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                    disabled={page.offset + page.limit >= matchedCount}
                    onClick={() => void browse(page.offset + page.limit, filter)}
                  >
                    下一页
                  </button>
                </nav>
              )}
            </div>
          </>
        )}
      </div>

      {confirm && page && (
        <WorkspaceDialog
          compact
          danger
          title="清空服务端基础缓存？"
          onClose={() => { if (!clearing) { setConfirm(false); setError(''); } }}
          footer={
            <>
              <button className="ui-btn" disabled={clearing} onClick={() => { setConfirm(false); setError(''); }}>
                取消
              </button>
              <button className="ui-btn ui-btn-danger" disabled={clearing} onClick={() => void clear()}>
                {clearing ? '正在清空…' : '确认清空'}
              </button>
            </>
          }
        >
          <p>将清空整个基础缓存，不仅是当前页。最近读取到 {number(page.object_count)} 个对象，共 {totalSize(page.total_bytes)}。</p>
          <p>不会删除已安装实例或模组、整合包缓存。其他文件仍可能引用这些对象，实际释放空间可能较少；后续安装或验证可能需要重新下载。</p>
          {error && <p role="alert">{error}</p>}
        </WorkspaceDialog>
      )}
    </section>
  );
}
