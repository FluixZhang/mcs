import { installedVersion } from '../modAnalysis';
import { useState } from 'react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { ModCatalogDialog } from '../../catalog/ModCatalogDialog';
import { CatalogDetail } from '../../catalog/CatalogDetail';
import { catalogButton, platformLabel } from '../../catalog/CatalogUi';
import { directCatalogHit, type CatalogProjectRef, type CatalogProvider } from '../../catalog/catalog-api';

export type Release = { provider: CatalogProvider; project_id: string; version_id: string; manual_project?: true };
export type UpgradeProject = { provider: string; project_id: string; version_id?: string | null; file_id?: string | null };
export type UpgradeMod = { file: string; name?: string; version?: string; mod_id?: string; hashes: { sha512: string }; catalog_projects?: CatalogProjectRef[]; platforms: UpgradeProject[]; upgrade_projects?: UpgradeProject[] };
const sources: CatalogProvider[] = ['modrinth', 'curseforge'];

export const catalogHint = (mod: UpgradeMod, provider?: CatalogProvider) => mod.catalog_projects?.find(
  project => project.project_id && sources.includes(project.provider) && (!provider || project.provider === provider),
);

export function projectProviders(mod: UpgradeMod): CatalogProvider[] {
  // Prefer a verified project, then a display association. Never infer a project ID from the file name.
  return [...new Set([mod.upgrade_projects ?? [], mod.platforms].flatMap(projects =>
    sources.filter(p => projects.some(project => project.provider === p && !!project.project_id))))];
}

/** Display associations can suggest a project, but only verified file facts authorize an automatic mapping. */
export function UpgradeVersionChooser({ instanceId, mod, mcVersion, loader, disabled, error, onSelect, onClose, mode = 'create' }: {
  instanceId: string; mod: UpgradeMod; mcVersion: string; loader: string; disabled: boolean; error: string;
  onSelect: (release: Release) => void; onClose: () => void; mode?: 'create' | 'root' | 'linked';
}) {
  const verifiedIds = (p: CatalogProvider) => new Set((mod.upgrade_projects || []).filter(s => s.provider === p && s.project_id).map(s => s.project_id));
  const association = (p: CatalogProvider): UpgradeProject | undefined => {
    const ids = verifiedIds(p);
    const verified = mod.upgrade_projects?.find(s => s.provider === p && s.project_id);
    return (ids.size === 1 ? mod.platforms.find(s => s.provider === p && s.project_id === verified?.project_id) || verified : undefined)
      || mod.platforms.find(s => s.provider === p && !!s.project_id)
      || catalogHint(mod, p);
  };
  const isVerified = (p: CatalogProvider, project: string) => { const ids = verifiedIds(p); return ids.size === 1 && ids.has(project); };
  const [provider, setProvider] = useState<CatalogProvider>(() => projectProviders(mod)[0] ?? catalogHint(mod)?.provider ?? 'curseforge');
  const selected = association(provider);
  const title = mode === 'linked' ? '选择联动版本' : mode === 'root' ? '改选主版本' : '版本升级';
  const context = { instanceId, mcVersion, loader, onSelectVersion: (release: Release) => {
    if (isVerified(release.provider, release.project_id)) onSelect(release); else setMapping(release);
  } };
  const [mapping, setMapping] = useState<Release | null>(null);
  const [manual, setManual] = useState<CatalogProvider | null>(null);
  const back = mode === 'create' ? '返回模组详情' : '返回升级计划';
  const version = installedVersion(mod);
  const fileInfo = <span className="break-all text-xs text-[#b6cbaa]">{mod.file}{version && ` · ${version}`}</span>;
  const note = error && <p role="alert" className="text-xs text-[#edb49a]">{error}</p>;
  const chooser = { title, label: mode === 'create' ? '使用此版本升级' : '更新升级计划', back, disabled, header: <div className="space-y-2 px-4 py-3">{fileInfo}{note}</div> };
  const confirmation = mapping && <WorkspaceDialog title="确认对应项目" compact onClose={() => setMapping(null)} footer={<>
      <button className="ui-btn" onClick={() => setMapping(null)}>重新选择</button>
      <button className="ui-btn mc-btn-green" disabled={disabled || verifiedIds(mapping.provider).size > 0 || !mod.mod_id} onClick={() => onSelect({ ...mapping, manual_project: true })}>{mode === 'create' ? '确认并升级' : '确认并更新计划'}</button></>}>
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 break-all text-sm"><dt>本地文件</dt><dd>{mod.file}</dd><dt>模组标识</dt><dd>{mod.mod_id || '未知'}</dd><dt>平台项目</dt><dd>{platformLabel(mapping.provider)} · {mapping.project_id}</dd><dt>目标版本</dt><dd>{mapping.version_id}</dd></dl>
      <p className="mt-3 text-xs text-[#d8bd92]">{verifiedIds(mapping.provider).size ? '与已核实的项目不符' : !mod.mod_id ? '无法核实模组标识' : '仅在新旧文件的模组标识一致时升级。'}</p>{note}
    </WorkspaceDialog>;
  if (manual || !selected) return <>
    <ModCatalogDialog key={manual || provider} hidden={!!mapping} initialKeyword={mod.name || mod.mod_id || ''} installContext={context} mapping={{ provider: manual || provider, file: mod.file, chooser }}
      onClose={() => { if (manual && selected) setManual(null); else onClose(); }} />
    {confirmation}
  </>;
  const hit = directCatalogHit(selected.project_id, mod.name || mod.file);
  return <><CatalogDetail initialTab="versions" hidden={!!mapping} key={`${provider}:${hit.project_id}`} provider={provider} hit={hit} dictionaries={null}
    initialGames={[mcVersion]} initialLoaders={[loader]} installContext={context} onClose={onClose}
    chooser={{ ...chooser, installed: isVerified(provider, selected.project_id) ? selected.version_id || selected.file_id : null, header: <div className="space-y-2 border-b border-black bg-[#1a2017] px-4 py-3 sm:px-6">
      <div className="flex flex-wrap items-center justify-between gap-3"><div className="flex flex-wrap items-center gap-2">{fileInfo}
        {!isVerified(provider, selected.project_id) && <button className={catalogButton} onClick={() => setManual(provider)}>手动选择项目</button>}</div>
        <div role="group" aria-label="版本来源" className="flex gap-2">{sources.map(p => <button key={p} type="button" aria-pressed={p === provider}
          title={!association(p) ? '手动选择对应项目' : undefined} className={`${catalogButton} ${p === provider ? '!border-[#87cf69]' : ''}`}
          onClick={() => association(p) ? setProvider(p) : setManual(p)}>{platformLabel(p)}</button>)}</div></div>{note}
    </div> }} />{confirmation}</>;
}
