import { catalogDate, type CatalogHit, type CatalogPage, type CatalogProvider } from './catalog-api';
import { CatalogIcon, catalogButton, platformLabel } from './CatalogUi';

export function CatalogResults({
  hits,
  provider,
  open,
  installMode = false,
}: {
  hits: CatalogHit[];
  provider: CatalogProvider;
  open: (hit: CatalogHit) => void;
  installMode?: boolean;
}) {
  if (!hits.length) return <div className="border-2 border-black bg-[#1a2017] p-10 text-center text-sm text-[#8e9988]">平台未返回符合当前条件的模组。可调整筛选后重新搜索。</div>;
  return (
    <div className="grid gap-4 lg:grid-cols-2 2xl:grid-cols-3">
      {hits.map(hit => (
        <article
          key={`${provider}:${hit.project_id}`}
          className="mc-panel flex min-w-0 flex-col border-2 border-black bg-[#1b2118] p-4 transition-colors hover:border-[#46543b]"
        >
          <div className="flex items-start gap-3">
            <CatalogIcon url={hit.icon_url} />
            <div className="min-w-0">
              <h3 className="break-words text-sm font-bold text-[#e8ece1]">
                <button
                  type="button"
                  onClick={() => open(hit)}
                  className="text-left transition-colors hover:text-[#e5c158] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[#87cf69]"
                >
                  {hit.name}
                </button>
              </h3>
              <p className="mt-1 break-words text-[11px] text-[#8e9988]">
                {hit.authors?.map(author => author.name).join('、') || '作者未提供'}
              </p>
            </div>
          </div>
          <span className="mt-3 self-start border border-[#46543b] px-2 py-1 font-mono-code text-[10px] text-[#b6cbaa]">
            {platformLabel(provider)}
          </span>
          <p className="mt-3 line-clamp-3 break-words text-xs leading-6 text-[#aab79f]">
            {hit.summary || '暂无摘要'}
          </p>
          <div className="mt-3 flex flex-wrap gap-1">
            {hit.categories.map(category => (
              <span key={category.id} className="bg-[#131a10] px-1.5 py-1 text-[10px] text-[#8eaa7e]">
                {category.name || category.id}
              </span>
            ))}
          </div>
          <div className="mt-auto pt-4 text-[10px] leading-5 text-[#8e9988]">
            {hit.downloads != null && <p>平台累计下载：{hit.downloads.toLocaleString('zh-CN')}</p>}
            <p>更新：{catalogDate(hit.updated_at)}</p>
          </div>
          <button
            type="button"
            className={
              installMode
                ? 'mc-btn mc-btn-green mt-3 w-full gap-2 !py-2 !text-xs font-bold'
                : `${catalogButton} mt-3 w-full`
            }
            onClick={() => open(hit)}
          >
            {installMode ? '选择版本安装' : '查看详情'}
          </button>
        </article>
      ))}
    </div>
  );
}

export function CatalogPagination({ page, provider, offset, setOffset, disabled = false, truncated = false }: { page: CatalogPage; provider: CatalogProvider; offset: number; setOffset: (offset: number) => void; disabled?: boolean; truncated?: boolean }) {
  const capped = page.max_reachable != null && page.total != null && page.total >= page.max_reachable;
  const total = page.total === null ? '平台未提供总数' : capped ? `平台计数已达可浏览上限 ${page.max_reachable?.toLocaleString('zh-CN')}，非精确总量` : `平台返回总数 ${page.total.toLocaleString('zh-CN')}`;
  const more = page.has_more && (page.max_reachable === null || offset + page.limit < page.max_reachable);
  return <div className="mt-6 flex flex-wrap items-center justify-between gap-4 border-t-2 border-black pt-4"><div className="text-xs leading-6 text-[#8e9988]"><p>{total} · 本页 {page.returned} 项</p>{page.max_reachable != null && <p>{platformLabel(provider)} 最多可浏览 {page.max_reachable.toLocaleString('zh-CN')} 项；可缩小条件继续查找。</p>}{truncated && <p className="text-[#d6b893]">平台列表达到读取预算，结果并非完整列表，不能据此认定不存在匹配版本。</p>}</div><div className="flex items-center gap-3"><button type="button" className={catalogButton} disabled={disabled || offset === 0} onClick={() => setOffset(Math.max(0, offset - page.limit))}>上一页</button><span className="text-xs text-[#c8d6bf]">第 {Math.floor(offset / page.limit) + 1} 页</span><button type="button" className={catalogButton} disabled={disabled || !more} onClick={() => setOffset(offset + page.limit)}>下一页</button></div></div>;
}
