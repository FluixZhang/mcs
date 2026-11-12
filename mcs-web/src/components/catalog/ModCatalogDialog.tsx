import { useState } from 'react';
import { Search } from 'lucide-react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import { CatalogStatus, catalogButton, catalogInput, platformLabel, useCatalogResource } from './CatalogUi';
import { CatalogFilterChips, CatalogFilterField, type FilterValues } from './CatalogFilters';
import { CatalogPagination, CatalogResults } from './CatalogResults';
import { CatalogDetail } from './CatalogDetail';
import { catalogFields, catalogFilterIssue, catalogQuery } from './catalog-fields';
import { CatalogGroups, catalogGroupFields, catalogGroupsIssue, catalogGroupSummary, type CatalogGroupsValue } from './CatalogGroups';
import { catalogRoot, type CatalogCapabilities, type CatalogDictionaries, type CatalogHit, type CatalogProvider, type CatalogSearch } from './catalog-api';

const emptyPlatforms = (): Record<CatalogProvider, FilterValues> => ({ curseforge: {}, modrinth: {} });
export function ModCatalogDialog({ onClose }: { onClose: () => void }) {
  const [provider, setProvider] = useState<CatalogProvider>('curseforge');
  const [common, setCommon] = useState<FilterValues>({});
  const [platforms, setPlatforms] = useState(emptyPlatforms);
  const [platformGroups, setPlatformGroups] = useState<Record<CatalogProvider, CatalogGroupsValue>>({ curseforge: [], modrinth: [] });
  const [keyword, setKeyword] = useState('');
  const [draft, setDraft] = useState('');
  const [offset, setOffset] = useState(0);
  const [revision, setRevision] = useState(0);
  const [dictionaryRevision, setDictionaryRevision] = useState(0);
  const [resetEpoch, setResetEpoch] = useState(0);
  const [advanced, setAdvanced] = useState(false);
  const [notice, setNotice] = useState('');
  const [project, setProject] = useState<CatalogHit | null>(null);
  const cf = useCatalogResource<CatalogCapabilities>(`${catalogRoot}/capabilities?provider=curseforge`, dictionaryRevision);
  const mr = useCatalogResource<CatalogCapabilities>(`${catalogRoot}/capabilities?provider=modrinth`, dictionaryRevision);
  const capabilities = provider === 'curseforge' ? cf : mr;
  const caps = capabilities.data;
  const dictionaries = useCatalogResource<CatalogDictionaries>(caps?.available ? `${catalogRoot}/filters?provider=${provider}` : null, dictionaryRevision);
  const values = { ...platforms[provider], ...common };
  const fields = caps ? catalogFields(provider, caps, dictionaries.data, dictionaries.error, values) : [];
  const groups = platformGroups[provider];
  const groupFields = caps ? catalogGroupFields(caps, fields) : [];
  const changeGroups = (next: CatalogGroupsValue) => { setPlatformGroups(previous => ({ ...previous, [provider]: next })); setOffset(0); };
  const issue = caps ? catalogFilterIssue(caps, fields, values) || catalogGroupsIssue(caps, groupFields, groups) : '';
  const result = useCatalogResource<CatalogSearch>(caps?.available && !issue ? `${catalogRoot}/search?${catalogQuery(provider, caps, values, keyword, offset, groups)}` : null, revision);
  const change = (field: string, next: string[]) => {
    setOffset(0);
    if (['game_versions', 'loaders'].includes(field)) setCommon(previous => ({ ...previous, [field]: next }));
    else setPlatforms(previous => ({ ...previous, [provider]: { ...previous[provider], [field]: next, ...(field === 'sort' && !next.length ? { sort_order: [] } : {}) } }));
  };
  const switchProvider = (next: CatalogProvider) => {
    if (next === provider) return;
    const target = (next === 'curseforge' ? cf : mr).data;
    const changed: string[] = [];
    if (target) {
      const games = (common.game_versions || []).slice(0, target.supported_fields.includes('game_versions') ? target.limits.game_version_count : 1);
      const loaders = (common.loaders || []).filter(loader => target.loaders.some(option => option.id === loader)).slice(0, target.supported_fields.includes('loaders') ? target.limits.loader_count : 1);
      if (games.length !== common.game_versions?.length && common.game_versions?.length) changed.push('超出目标平台数量上限的 MC 版本');
      if (loaders.length !== common.loaders?.length && common.loaders?.length) changed.push('目标平台不支持或超出数量上限的 Loader');
      setCommon({ game_versions: games, loaders });
    }
    setNotice(changed.length ? `切换平台时已移除${changed.join('、')}；请核对当前条件。` : '');
    setProvider(next); setOffset(0); setProject(null);
  };
  const reset = () => { setResetEpoch(value => value + 1); setCommon({}); changeGroups([]); setPlatforms(previous => ({ ...previous, [provider]: {} })); setKeyword(''); setDraft(''); setOffset(0); setNotice('当前筛选已重置。'); };
  const retryDictionaries = () => setDictionaryRevision(value => value + 1);
  return <WorkspaceDialog title="浏览平台模组" layout="detail" fullscreen onClose={onClose}>
    <section className="border-b-2 border-black bg-[#1d231b] px-4 py-3 sm:px-6">
      <div className="flex flex-col gap-3 xl:flex-row xl:items-center">
      <div role="group" aria-label="模组平台" className="flex flex-wrap items-center gap-1 self-start border-2 border-black bg-[#151813] p-1">{(['curseforge', 'modrinth'] as const).map(source => <button type="button" key={source} className={`px-3 py-2 text-xs font-mono-code transition-colors focus-visible:outline focus-visible:outline-2 focus-visible:outline-[#87cf69] ${provider === source ? 'bg-[#31482a] text-[#b5f59d] font-bold' : 'text-[#9ea898] hover:text-white hover:bg-[#22271f]'}`} aria-pressed={provider === source} onClick={() => switchProvider(source)}>{platformLabel(source)}</button>)}</div>
      {caps?.available && <form className="flex min-w-0 flex-1 gap-2" onSubmit={event => { event.preventDefault(); setKeyword(draft.trim()); setOffset(0); setRevision(value => value + 1); }}><input type="search" aria-label="搜索平台模组" className={`${catalogInput} flex-1 !py-2`} placeholder={`搜索 ${platformLabel(provider)} 模组…`} maxLength={256} value={draft} onChange={event => setDraft(event.target.value)} /><button type="submit" className="mc-btn mc-btn-green gap-2 !px-4 !py-2 !text-xs"><Search size={14} />搜索</button></form>}
      </div>
      {notice && <p role="status" className="mt-3 text-xs leading-6 text-[#d6b893]">{notice}</p>}
      <CatalogStatus loading={capabilities.loading} error={capabilities.error} retry={retryDictionaries} />
      {caps && !caps.available && <div role="alert" className="mt-4 border border-[#684333] bg-[#2b211a] p-4 text-sm text-[#edb49a]"><p>{caps.unavailable_reason === 'curseforge_key_not_configured' ? 'CurseForge 未配置 API Key，此平台暂不可用。可手动切换 Modrinth 继续浏览。' : `平台暂不可用：${caps.unavailable_reason || '未提供原因'}`}</p><button className={`${catalogButton} mt-3`} onClick={retryDictionaries}>重新检查平台</button></div>}
      {caps?.available && <>

        <div className="mt-3 grid items-start gap-3 border border-black bg-[#1a1e18] p-3 sm:grid-cols-2 xl:grid-cols-[repeat(4,minmax(0,1fr))_auto]">{fields.filter(field => ['game_versions', 'loaders', 'categories', 'sort'].includes(field.id)).map(field => <CatalogFilterField key={`${provider}:${resetEpoch}:${field.id}`} field={field} value={values[field.id] || []} onChange={next => change(field.id, next)} />)}<button type="button" className={catalogButton} aria-expanded={advanced} onClick={() => setAdvanced(value => !value)}>{advanced ? '收起高级' : '高级筛选'}</button></div>
        {dictionaries.loading && <p role="status" className="mt-3 text-xs text-[#8e9988]">正在加载筛选项…</p>}
        {(dictionaries.error || !!dictionaries.data?.dictionary_errors.length) && <div role="alert" className="mt-3 text-xs leading-6 text-[#d6b893]"><p>部分筛选项加载失败，仍可搜索。</p><p>{dictionaries.error || dictionaries.data?.dictionary_errors.map(error => `${error.field}: ${error.error}`).join('；')}</p><button className={`${catalogButton} mt-2`} onClick={retryDictionaries}>重试筛选字典</button></div>}

        {advanced && <div className="mt-4 border-2 border-black bg-[#1a2017] p-4"><div className="grid items-start gap-4 sm:grid-cols-2 xl:grid-cols-4">{fields.filter(field => !['game_versions', 'loaders', 'categories', 'sort'].includes(field.id)).map(field => <CatalogFilterField key={`${provider}:${resetEpoch}:${field.id}`} field={field} value={values[field.id] || []} onChange={next => change(field.id, next)} />)}</div>{caps.supported_fields.includes('groups') && groupFields.length > 0 ? <CatalogGroups fields={groupFields} groups={groups} onChange={changeGroups} /> : <p className="mt-3 text-xs text-[#8e9988]">当前平台不支持高级 OR / AND 条件组。</p>}</div>}
        <CatalogFilterChips fields={fields} values={values} keyword={keyword} remove={(field, value) => change(field, (values[field] || []).filter(item => item !== value))} clearKeyword={() => { setKeyword(''); setDraft(''); setOffset(0); }} reset={reset} />
        {!!groups.length && <div className="mt-3 space-y-2 text-xs text-[#c8edb6]"><p>高级组合与普通筛选同时满足（AND）：</p>{catalogGroupSummary(groups, groupFields).map((summary, index) => <button type="button" key={index} className="block max-w-full break-words border border-[#46543b] bg-[#25321e] px-2 py-1 text-left" onClick={() => changeGroups(groups.filter((_, item) => item !== index))} aria-label={`移除第 ${index + 1} 个高级条件组`}>第 {index + 1} 组（{summary}） ×</button>)}</div>}
        {issue && <p role="alert" className="mt-3 text-xs leading-6 text-[#edb49a]">{issue} 当前搜索已暂停，条件未被忽略。</p>}
      </>}
    </section>
    <main className="p-4 sm:p-6">

      <CatalogStatus loading={result.loading} error={result.error} retry={() => setRevision(value => value + 1)} />
      {result.data && <><CatalogResults hits={result.data.hits} provider={provider} open={setProject} /><CatalogPagination page={result.data.pagination} provider={provider} offset={offset} setOffset={setOffset} /></>}
    </main>
    {project && <CatalogDetail provider={provider} hit={project} initialGames={common.game_versions || []} initialLoaders={common.loaders || []} dictionaries={dictionaries.data} caps={caps!} onClose={() => setProject(null)} />}
  </WorkspaceDialog>;
}
