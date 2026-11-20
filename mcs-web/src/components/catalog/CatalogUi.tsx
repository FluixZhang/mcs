import { useEffect, useMemo, useRef, useState } from 'react';
import { Loader2, Package } from 'lucide-react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import { renderMarkdownToHtml, sanitizeHtmlLinks } from '../../utils/markdown-renderer';

export const catalogButton = 'mc-btn mc-btn-gray gap-2 !px-3 !py-2 !text-xs focus-visible:outline focus-visible:outline-2 focus-visible:outline-[#87cf69]';
export const catalogInput = 'w-full min-w-0 border border-black bg-[#121411] px-2 py-1.5 text-xs text-[#e8ece1] font-mono-code focus:border-[#87cf69] focus:outline-none disabled:opacity-50';
export const platformLabel = (provider: string) => provider === 'curseforge' ? 'CurseForge' : 'Modrinth';

/** A request is owned by its URL and sequence; an old response never becomes current data. */
export function useCatalogResource<T>(url: string | null, revision = 0) {
  const serial = useRef(0);
  const [state, setState] = useState<{ key: string | null; revision: number; data: T | null; loading: boolean; error: string }>({ key: null, revision, data: null, loading: false, error: '' });
  useEffect(() => {
    const id = ++serial.current;
    const controller = new AbortController();
    setState({ key: url, revision, data: null, loading: !!url, error: '' });
    const timer = window.setTimeout(() => {
    if (url) void fetch(url, { credentials: 'same-origin', headers: { 'X-MCS-Request': '1' }, signal: controller.signal }).then(async response => {
      const value = await response.json().catch(() => null);
      if (!response.ok || value === null) {
        const messages: Record<string, string> = { curseforge_key_not_configured: 'CurseForge 未配置 API Key，此平台暂不可用；可手动切换 Modrinth。', catalog_rate_limited: '平台请求受到限流，请稍后重试。', catalog_busy: '目录服务繁忙，请稍后重试。', catalog_upstream_unavailable: '平台暂时无法访问，请稍后重试。', catalog_not_found: '平台未找到该项目或版本。', catalog_metadata_budget_exceeded: '平台内容超过安全读取预算，请缩小条件后重试。', invalid_keyword: '关键词过长或含控制字符，请缩短后重试。', invalid_facet_value: '高级筛选标识格式不受平台支持，请核对官方标识。', invalid_disclosures: '披露标签格式或数量不受平台支持，请调整条件。', unsupported_category_mode: '平台不支持所选分类匹配关系。', loader_requires_game_version: '该平台选择 Loader 时必须同时选择 MC 版本。', unsupported_filter: '平台不支持当前筛选，请检查条件。', category_not_in_provider_mod_dictionary: '分类不属于当前平台的模组字典，请重新选择。', pagination_out_of_range: '已达到平台可浏览范围，请缩小筛选条件。', upstream_version_filter_mismatch: '平台返回的版本与指定 MC / Loader 条件不符，已停止展示该列表。' };
        const code = typeof value?.error === 'string' ? value.error : '';
        throw new Error(`${value?.message || messages[code] || (response.status === 401 ? '请重新登录' : `读取平台目录失败（HTTP ${response.status}）`)}${code ? ` [${code}]` : ''}${value?.retry_after ? ` 建议 ${value.retry_after} 秒后重试。` : ''}`);
      }
      if (!controller.signal.aborted && serial.current === id) setState({ key: url, revision, data: value as T, loading: false, error: '' });
    }).catch(error => {
      if (!controller.signal.aborted && serial.current === id) setState({ key: url, revision, data: null, loading: false, error: error instanceof Error ? error.message : '读取平台目录失败' });
    });
    }, url?.includes('/search?') ? 250 : 0);
    return () => { window.clearTimeout(timer); controller.abort(); };
  }, [url, revision]);
  return state.key === url && state.revision === revision ? state : { key: url, revision, data: null, loading: !!url, error: '' };
}

export function CatalogStatus({ loading, error, retry }: { loading?: boolean; error?: string; retry: () => void }) {
  if (loading) return <div role="status" className="flex items-center gap-2 p-8 text-sm text-[#8e9988]"><Loader2 size={18} className="animate-spin" />正在读取平台目录…</div>;
  if (error) return <div role="alert" className="my-4 border border-[#684333] bg-[#2b211a] p-4 text-sm text-[#edb49a]"><p>{error}</p><button className={`${catalogButton} mt-3`} onClick={retry}>重试</button></div>;
  return null;
}

/** Only authenticated same-origin paths returned by the backend; no remote URL synthesis. */
export function CatalogIcon({ url, large = false }: { url?: string | null; large?: boolean }) {
  const local = url && /^\/api\/catalog\/assets\/[a-fA-F0-9]{64}$/.test(url) ? url : undefined;
  return <span aria-hidden="true" className={`relative flex shrink-0 items-center justify-center overflow-hidden border-2 border-black bg-[#151813] text-[#718465] ${large ? 'h-20 w-20 sm:h-24 sm:w-24' : 'h-12 w-12'}`}><Package size={large ? 32 : 24} />{local && <img key={local} src={local} alt="" className="absolute inset-0 h-full w-full object-contain" onError={event => { event.currentTarget.style.display = 'none'; }} />}</span>;
}

/** Provider-owned base only; relative links must never inherit the console origin. */
export function catalogWebsiteBase(provider: 'curseforge' | 'modrinth', website: string | null | undefined, projectId: string, slug: string | null): string {
  const origin = provider === 'modrinth' ? 'https://modrinth.com' : 'https://www.curseforge.com';
  try { const parsed = new URL(website || ''); if (parsed.origin === origin && !parsed.username && !parsed.password) return parsed.href; } catch { /* Use the known platform identity below. */ }
  return provider === 'modrinth' ? `${origin}/mod/${encodeURIComponent(projectId)}` : slug ? `${origin}/minecraft/mc-mods/${encodeURIComponent(slug)}` : `${origin}/minecraft/mc-mods`;
}

export function catalogLinkAddress(raw: string, base: string): string {
  try { const parsed = new URL(raw, base); return ['https:', 'http:'].includes(parsed.protocol) ? parsed.href : 'unsupported:'; } catch { return 'unsupported:'; }
}

export function CatalogRichText({ body, format, baseUrl, onLink }: { body: string; format: string; baseUrl: string; onLink: (url: string) => void }) {
  const html = useMemo(() => {
    const safe = format === 'html' ? sanitizeHtmlLinks(body) : format === 'markdown' ? renderMarkdownToHtml(body) : '';
    const template = document.createElement('template');
    template.innerHTML = safe;
    for (const anchor of template.content.querySelectorAll('a[href]')) {
      const address = catalogLinkAddress(anchor.getAttribute('href') || '', baseUrl);
      if (address === 'unsupported:') anchor.removeAttribute('href');
      else anchor.setAttribute('href', address);
    }
    // Relative media belongs to the platform page, never to authenticated MCS routes.
    for (const media of template.content.querySelectorAll('img[src], video[src], source[src]')) {
      const address = catalogLinkAddress(media.getAttribute('src') || '', baseUrl);
      if (address === 'unsupported:') media.removeAttribute('src');
      else media.setAttribute('src', address);
      if (media.tagName === 'IMG') {
        media.setAttribute('loading', 'lazy');
        media.setAttribute('referrerpolicy', 'no-referrer');
      }
    }
    return template.innerHTML;
  }, [body, format, baseUrl]);
  if (!body.trim()) return <p className="py-8 text-sm text-[#8e9988]">平台暂未提供内容。</p>;
  if (!['html', 'markdown'].includes(format)) return <p className="whitespace-pre-wrap break-words text-sm leading-7">{body}</p>;
  return <div className="break-words text-sm leading-7 text-[#bdc7b7] [&_h1]:my-5 [&_h1]:text-xl [&_h2]:my-4 [&_h2]:text-lg [&_h2]:text-[#e5c158] [&_h3]:my-3 [&_h3]:text-base [&_p]:my-3 [&_ul]:list-disc [&_ul]:pl-5 [&_ol]:list-decimal [&_ol]:pl-5 [&_a]:text-[#87cf69] [&_a]:underline [&_img]:max-w-full [&_pre]:overflow-x-auto [&_pre]:bg-[#141812] [&_pre]:p-3 [&_code]:font-mono-code [&_table]:block [&_table]:overflow-x-auto [&_td]:border [&_td]:border-[#35402e] [&_td]:p-2 [&_th]:border [&_th]:border-[#35402e] [&_th]:p-2" onClick={event => { const anchor = (event.target as Element).closest('a[href]'); if (anchor) { event.preventDefault(); event.stopPropagation(); onLink(catalogLinkAddress(anchor.getAttribute('href') || '', baseUrl)); } }} onAuxClick={event => { if ((event.target as Element).closest('a[href]')) event.preventDefault(); }} dangerouslySetInnerHTML={{ __html: html }} />;
}

export function CatalogExternalLink({ url, onClose, hidden = false, onMinimize }: { url: string; onClose: () => void; hidden?: boolean; onMinimize?: () => void }) {
  let address = '该链接不受支持，仅允许 HTTP / HTTPS 地址。';
  try { const parsed = new URL(url); if (['https:', 'http:'].includes(parsed.protocol)) address = parsed.href; } catch { /* Display a safe explanation, never navigate. */ }
  return <WorkspaceDialog hidden={hidden} onMinimize={onMinimize} title="外部链接" compact onClose={onClose} footer={<button type="button" className="ui-btn mc-btn mc-btn-gray" onClick={onClose}>返回浏览</button>}><p className="text-sm leading-7 text-[#bdc7b7]">此链接不会自动打开。可复制地址后自行访问。</p><label className="mt-4 block text-xs text-[#8e9988]">链接地址<input aria-label="外部链接地址" readOnly value={address} onFocus={event => event.currentTarget.select()} className={`${catalogInput} mt-2 font-mono-code`} /></label></WorkspaceDialog>;
}
