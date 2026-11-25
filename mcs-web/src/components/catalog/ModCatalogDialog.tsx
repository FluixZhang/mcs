import { useEffect, useState } from 'react';
import { Search } from 'lucide-react';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import { CatalogStatus, catalogButton, catalogInput, platformLabel, useCatalogResource } from './CatalogUi';
import { CatalogFilterChips, CatalogFilterField, type FilterValues } from './CatalogFilters';
import { CatalogPagination, CatalogResults } from './CatalogResults';
import { CatalogDetail, type VersionChooserOptions } from './CatalogDetail';
import { catalogFields, catalogFilterIssue, catalogQuery } from './catalog-fields';
import { CatalogGroups, catalogGroupFields, catalogGroupsIssue, catalogGroupSummary, type CatalogGroupsValue } from './CatalogGroups';
import { catalogRoot, type CatalogCapabilities, type CatalogDictionaries, type CatalogHit, type CatalogProvider, type CatalogSearch } from './catalog-api';

export interface CatalogInstallContext {
  instanceId: string;
  mcVersion: string;
  loader: string;
  onSelectVersion: (target: { provider: CatalogProvider; project_id: string; version_id: string }) => void;
  initialProject?: { provider: CatalogProvider; project_id: string };
}

const normalizeLoader = (str?: string | null) => (str || '').toLowerCase().trim();
const emptyPlatforms = (): Record<CatalogProvider, FilterValues> => ({ curseforge: {}, modrinth: {} });

export function ModCatalogDialog({
  onClose,
  hidden = false,
  onMinimize,
  installContext,
  mapping,
  initialKeyword = '',
}: {
  onClose: () => void;
  hidden?: boolean;
  onMinimize?: () => void;
  installContext?: CatalogInstallContext;
  initialKeyword?: string;
  mapping?: { provider: CatalogProvider; file: string; chooser: VersionChooserOptions };
}) {
  const contextKey = installContext ? `${installContext.instanceId}:${installContext.mcVersion}:${installContext.loader}:${installContext.initialProject?.provider || ''}:${installContext.initialProject?.project_id || ''}` : '';

  const [provider, setProvider] = useState<CatalogProvider>(installContext?.initialProject?.provider || mapping?.provider || 'curseforge');
  const [common, setCommon] = useState<FilterValues>((): FilterValues => (
    installContext
      ? { game_versions: [installContext.mcVersion], loaders: [normalizeLoader(installContext.loader)] }
      : {}
  ));
  const [platforms, setPlatforms] = useState(emptyPlatforms);
  const [platformGroups, setPlatformGroups] = useState<Record<CatalogProvider, CatalogGroupsValue>>({ curseforge: [], modrinth: [] });
  const [keyword, setKeyword] = useState(initialKeyword);
  const [draft, setDraft] = useState(initialKeyword);
  const [offset, setOffset] = useState(0);
  const [revision, setRevision] = useState(0);
  const [dictionaryRevision, setDictionaryRevision] = useState(0);
  const [resetEpoch, setResetEpoch] = useState(0);
  const [advanced, setAdvanced] = useState(false);
  const [notice, setNotice] = useState('');
  const [project, setProject] = useState<CatalogHit | null>(() => {
    if (installContext?.initialProject) {
      return {
        project_id: installContext.initialProject.project_id,
        slug: null,
        name: null,
        summary: null,
        authors: null,
        icon_url: null,
        categories: [],
        downloads: null,
        updated_at: null,
        project_environments: null,
        compatibility: 'unknown',
      };
    }
    return null;
  });

  useEffect(() => {
    if (installContext) {
      setProvider(installContext.initialProject?.provider || mapping?.provider || 'curseforge');
      setCommon({ game_versions: [installContext.mcVersion], loaders: [normalizeLoader(installContext.loader)] });
      if (installContext.initialProject) {
        setProject({
          project_id: installContext.initialProject.project_id,
          slug: null,
          name: null,
          summary: null,
          authors: null,
          icon_url: null,
          categories: [],
          downloads: null,
          updated_at: null,
          project_environments: null,
          compatibility: 'unknown',
        });
      } else {
        setProject(null);
      }
    } else {
      setCommon({});
      setProject(null);
    }
    setPlatforms(emptyPlatforms());
    setPlatformGroups({ curseforge: [], modrinth: [] });
    setKeyword(initialKeyword);
    setDraft(initialKeyword);
    setOffset(0);
    setNotice('');
    setAdvanced(false);
  }, [contextKey, initialKeyword]);

  const cf = useCatalogResource<CatalogCapabilities>(`${catalogRoot}/capabilities?provider=curseforge`, dictionaryRevision);
  const mr = useCatalogResource<CatalogCapabilities>(`${catalogRoot}/capabilities?provider=modrinth`, dictionaryRevision);
  const capabilities = provider === 'curseforge' ? cf : mr;
  const caps = capabilities.data;
  const dictionaries = useCatalogResource<CatalogDictionaries>(caps?.available ? `${catalogRoot}/filters?provider=${provider}` : null, dictionaryRevision);
  const values = { ...platforms[provider], ...common };
  const rawFields = caps ? catalogFields(provider, caps, dictionaries.data, dictionaries.error, values) : [];
  const fields = installContext
    ? rawFields.filter(f => !['game_versions', 'loaders'].includes(f.id))
    : rawFields;
  const editableValues = installContext ? Object.fromEntries(Object.entries(values).filter(([key]) => !['game_versions', 'loaders'].includes(key))) : values;
  const groups = platformGroups[provider];
  // Advanced groups cannot bypass or unlock locked MC and loader fields
  const groupFields = caps ? catalogGroupFields(caps, fields).filter(f => !installContext || !['game_versions', 'loaders'].includes(f.id)) : [];
  const changeGroups = (next: CatalogGroupsValue) => { setPlatformGroups(previous => ({ ...previous, [provider]: next })); setOffset(0); };
  const issue = caps ? catalogFilterIssue(caps, rawFields, values) || catalogGroupsIssue(caps, groupFields, groups) : '';
  const result = useCatalogResource<CatalogSearch>(caps?.available && !issue ? `${catalogRoot}/search?${catalogQuery(provider, caps, values, keyword, offset, groups)}` : null, revision);

  const change = (field: string, next: string[]) => {
    if (installContext && ['game_versions', 'loaders'].includes(field)) return;
    setOffset(0);
    if (['game_versions', 'loaders'].includes(field)) setCommon(previous => ({ ...previous, [field]: next }));
    else setPlatforms(previous => ({ ...previous, [provider]: { ...previous[provider], [field]: next, ...(field === 'sort' && !next.length ? { sort_order: [] } : {}) } }));
  };

  const switchProvider = (next: CatalogProvider) => {
    if (next === provider) return;
    const target = (next === 'curseforge' ? cf : mr).data;
    const changed: string[] = [];
    if (installContext) {
      setCommon({ game_versions: [installContext.mcVersion], loaders: [normalizeLoader(installContext.loader)] });
    } else if (target) {
      const games = (common.game_versions || []).slice(0, target.supported_fields.includes('game_versions') ? target.limits.game_version_count : 1);
      const loaders = (common.loaders || []).filter(loader => target.loaders.some(option => option.id === loader)).slice(0, target.supported_fields.includes('loaders') ? target.limits.loader_count : 1);
      if (games.length !== common.game_versions?.length && common.game_versions?.length) changed.push('超出目标平台数量上限的 MC 版本');
      if (loaders.length !== common.loaders?.length && common.loaders?.length) changed.push('目标平台不支持或超出数量上限的 Loader');
      setCommon({ game_versions: games, loaders });
    }
    setNotice(changed.length ? `切换平台时已移除${changed.join('、')}；请核对当前条件。` : '');
    setProvider(next); setOffset(0); setProject(null);
  };

  const reset = () => {
    setResetEpoch(value => value + 1);
    setCommon(installContext ? { game_versions: [installContext.mcVersion], loaders: [normalizeLoader(installContext.loader)] } : {});
    changeGroups([]);
    setPlatforms(previous => ({ ...previous, [provider]: {} }));
    setKeyword('');
    setDraft('');
    setOffset(0);
    setNotice('已重置筛选。');
  };

  const retryDictionaries = () => setDictionaryRevision(value => value + 1);

  return <WorkspaceDialog hidden={hidden} onMinimize={onMinimize} title={mapping ? "选择对应项目" : installContext ? "搜索模组" : "社区模组"} layout="detail" fullscreen onClose={onClose} footer={installContext ? <button type="button" className="ui-btn mc-btn mc-btn-gray" onClick={onClose}>
    {mapping ? '返回' : installContext.initialProject ? '关闭' : '上一步'}
  </button> : undefined}>
    {mapping && <div className="break-all border-b border-black px-4 py-3 text-xs text-[#bdc7b7]">为 {mapping.file} 选择对应的平台项目</div>}
    <section className="border-b-2 border-black bg-[#1d231b] px-4 py-3 sm:px-6">
      <div className="flex flex-col gap-3 xl:flex-row xl:items-center">
      <div role="group" aria-label="模组平台" className="flex flex-wrap items-center gap-1 self-start border-2 border-black bg-[#151813] p-1">{(['curseforge', 'modrinth'] as const).map(source => <button type="button" key={source} className={`px-3 py-2 text-xs font-mono-code transition-colors focus-visible:outline focus-visible:outline-2 focus-visible:outline-[#87cf69] ${provider === source ? 'bg-[#31482a] text-[#b5f59d] font-bold' : 'text-[#9ea898] hover:text-white hover:bg-[#22271f]'}`} aria-pressed={provider === source} onClick={() => switchProvider(source)}>{platformLabel(source)}</button>)}</div>
      {caps?.available && <form className="flex min-w-0 flex-1 gap-2" onSubmit={event => { event.preventDefault(); setKeyword(draft.trim()); setOffset(0); setRevision(value => value + 1); }}><input type="search" aria-label="搜索平台模组" className={`${catalogInput} flex-1 !py-2`} placeholder={`搜索 ${platformLabel(provider)} 模组…`} maxLength={256} value={draft} onChange={event => setDraft(event.target.value)} /><button type="submit" className="mc-btn mc-btn-green gap-2 !px-4 !py-2 !text-xs"><Search size={14} />搜索</button></form>}
      </div>
      {!installContext && <p className="mt-3 text-xs text-[#bdc7b7]">全局浏览 · 不限实例版本。可按需筛选；如需安装，请从目标实例的模组管理进入。</p>}
      {installContext && (
        <div className="mt-2.5 flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-2 text-xs">
            <span className="border border-[#46543c] bg-[#141b12] px-2.5 py-1 text-[#a2de87]">
              实例环境：Minecraft {installContext.mcVersion} · {installContext.loader}
            </span>
          </div>
        </div>
      )}
      {notice && <p role="status" className="mt-3 text-xs leading-6 text-[#d6b893]">{notice}</p>}
      <CatalogStatus loading={capabilities.loading} error={capabilities.error} retry={retryDictionaries} />
      {caps && !caps.available && <div role="alert" className="mt-4 border border-[#684333] bg-[#2b211a] p-4 text-sm text-[#edb49a]"><p>{caps.unavailable_reason === 'curseforge_key_not_configured' ? 'CurseForge 未配置 API Key，此平台暂不可用。可手动切换 Modrinth 继续浏览。' : `平台暂不可用：${caps.unavailable_reason || '未提供原因'}`}</p><button className={`${catalogButton} mt-3`} onClick={retryDictionaries}>重新检查平台</button></div>}
      {caps?.available && <>
        <div className="mt-3 grid items-start gap-3 border border-black bg-[#1a1e18] p-3 sm:grid-cols-2 xl:grid-cols-[repeat(4,minmax(0,1fr))_auto]">{fields.filter(field => ['game_versions', 'loaders', 'categories', 'sort'].includes(field.id)).map(field => <CatalogFilterField key={`${provider}:${resetEpoch}:${field.id}`} field={field} value={values[field.id] || []} onChange={next => change(field.id, next)} />)}<button type="button" className={catalogButton} aria-expanded={advanced} onClick={() => setAdvanced(value => !value)}>{advanced ? '收起高级' : '高级筛选'}</button></div>
        {dictionaries.loading && <p role="status" className="mt-3 text-xs text-[#8e9988]">正在加载筛选项…</p>}
        {(dictionaries.error || !!dictionaries.data?.dictionary_errors.length) && <div role="alert" className="mt-3 text-xs leading-6 text-[#d6b893]"><p>部分筛选项加载失败，仍可搜索。</p><p>{dictionaries.error || dictionaries.data?.dictionary_errors.map(error => `${error.field}: ${error.error}`).join('；')}</p><button className={`${catalogButton} mt-2`} onClick={retryDictionaries}>重新加载筛选项</button></div>}
        {advanced && <div className="mt-4 border-2 border-black bg-[#1a2017] p-4"><div className="grid items-start gap-4 sm:grid-cols-2 xl:grid-cols-4">{fields.filter(field => !['game_versions', 'loaders', 'categories', 'sort'].includes(field.id)).map(field => <CatalogFilterField key={`${provider}:${resetEpoch}:${field.id}`} field={field} value={values[field.id] || []} onChange={next => change(field.id, next)} />)}</div>{caps.supported_fields.includes('groups') && groupFields.length > 0 ? <CatalogGroups fields={groupFields} groups={groups} onChange={changeGroups} /> : <p className="mt-3 text-xs text-[#8e9988]">当前平台不支持高级 OR / AND 条件组。</p>}</div>}
        <CatalogFilterChips fields={fields} values={editableValues} hasGroups={groups.length > 0} keyword={keyword} remove={(field, value) => { if (installContext && ['game_versions', 'loaders'].includes(field)) return; change(field, (values[field] || []).filter(item => item !== value)); }} clearKeyword={() => { setKeyword(''); setDraft(''); setOffset(0); }} reset={reset} />
        {!!groups.length && <div className="mt-3 space-y-2 text-xs text-[#c8edb6]"><p>高级组合与普通筛选同时满足（AND）：</p>{catalogGroupSummary(groups, groupFields).map((summary, index) => <button type="button" key={index} className="block max-w-full break-words border border-[#46543b] bg-[#25321e] px-2 py-1 text-left" onClick={() => changeGroups(groups.filter((_, item) => item !== index))} aria-label={`移除第 ${index + 1} 个高级条件组`}>第 {index + 1} 组（{summary}） ×</button>)}</div>}
        {issue && <p role="alert" className="mt-3 text-xs leading-6 text-[#edb49a]">{issue} 当前搜索已暂停，条件未被忽略。</p>}
      </>}
    </section>
    <main className="p-4 sm:p-6">
      <CatalogStatus loading={result.loading} error={result.error} retry={() => setRevision(value => value + 1)} />
      {result.data && <><CatalogResults hits={result.data.hits} provider={provider} open={setProject} /><CatalogPagination page={result.data.pagination} provider={provider} offset={offset} setOffset={setOffset} /></>}
    </main>
    {project && (
      <CatalogDetail
        hidden={hidden}
        onMinimize={onMinimize}
        provider={provider}
        hit={project}
        initialGames={installContext ? [installContext.mcVersion] : common.game_versions || []}
        initialLoaders={installContext ? [normalizeLoader(installContext.loader)] : common.loaders || []}
        dictionaries={dictionaries.data}
        caps={caps}
        chooser={mapping ? { ...mapping.chooser, back: '返回项目列表' } : undefined}
        onClose={() => setProject(null)}
        installContext={installContext}
      />
    )}
  </WorkspaceDialog>;
}
