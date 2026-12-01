import React, { useEffect, useMemo, useState } from 'react';
import { ArrowUpCircle, BookOpen, Download, ExternalLink, Loader2 } from 'lucide-react';
import { renderMarkdownToHtml, sanitizeHtmlLinks } from '../../../utils/markdown-renderer';
import { AnalysisFindings } from '../AnalysisFindings';
import { ArchiveIdentities, type ArchiveFact, type DuplicateGroup } from '../ArchiveIdentities';
import { ModDependenciesView } from '../ModDependenciesView';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { analyzeMod, environment, installedVersion } from '../modAnalysis';
import { CatalogDetail } from '../../catalog/CatalogDetail';
import { directCatalogHit } from '../../catalog/catalog-api';
import { ModCatalogDialog } from '../../catalog/ModCatalogDialog';
import { catalogHint, projectProviders } from '../upgrades/UpgradeVersionChooser';
import { ModHeading } from './ModVisuals';
import { BUTTON_CLASS, platformLabel, requestModApi, safeLink, type Mod } from './modsTypes';

export interface ModDetailsDialogProps {
  mod: Mod;
  base: string;
  onClose: () => void;
  allMods?: Mod[];
  onSelectMod?: (file: string) => void;
  groups: DuplicateGroup[];
  fact?: ArchiveFact;
  onUpgrade: () => void;
  upgradeBlocked?: string;
}

export const ModDetailsDialog: React.FC<ModDetailsDialogProps> = ({
  mod,
  base,
  onClose,
  allMods = [],
  onSelectMod,
  onUpgrade,
  upgradeBlocked,
  groups,
  fact,
}) => {
  const { issues } = analyzeMod(mod, groups);
  const [detailTab, setDetailTab] = useState<'description' | 'dependencies'>('description');
  const handleSelectMod = (file: string) => {
    setProvider('');
    setExternal(null);
    onSelectMod?.(file);
  };
  const [description, setDescription] = useState<{ body: string; format: string } | null>(null);
  const [provider, setProvider] = useState('');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');
  const [retry, setRetry] = useState(0);
  const [external, setExternal] = useState<string | null>(null);
  const providers = projectProviders(mod);
  const catalogProject = catalogHint(mod);
  const [browseCatalog, setBrowseCatalog] = useState(false);

  const website = useMemo(() => {
    const association = mod.platforms.find(item => item.provider === provider);
    try {
      const url = new URL(association?.url || '');
      const hosts =
        provider === 'curseforge'
          ? ['curseforge.com', 'www.curseforge.com']
          : provider === 'modrinth'
          ? ['modrinth.com', 'www.modrinth.com']
          : [];
      return url.protocol === 'https:' &&
        !url.username &&
        !url.password &&
        !url.port &&
        hosts.includes(url.hostname)
        ? url.href
        : undefined;
    } catch {
      return undefined;
    }
  }, [mod.platforms, provider]);

  const openLink = (raw: string) => {
    const url = safeLink(raw);
    if (!url) {
      setExternal('该链接不受支持，仅允许 HTTP / HTTPS 地址。');
      return;
    }
    const association = mod.platforms.find(
      item => safeLink(item.url) === url && providers.some(source => source === item.provider)
    );
    if (association) {
      setProvider(association.provider);
      setRetry(value => value + 1);
    } else {
      setExternal(url);
    }
  };

  useEffect(() => {
    if (!provider) return;
    const controller = new AbortController();
    setLoading(true);
    setError('');
    setDescription(null);
    void requestModApi<{ body: string; format: string }>(
      `${base}/${encodeURIComponent(mod.file)}/description?provider=${encodeURIComponent(provider)}`,
      'GET',
      undefined,
      controller.signal
    )
      .then(value => {
        if (!['html', 'markdown'].includes(value.format) || typeof value.body !== 'string') {
          throw new Error('平台介绍格式无法识别');
        }
        if (!controller.signal.aborted) setDescription(value);
      })
      .catch(cause => {
        if (!controller.signal.aborted) {
          setError(cause instanceof Error ? cause.message : '读取介绍失败');
        }
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, [provider, base, mod.file, retry]);

  const html = useMemo(
    () =>
      description
        ? description.format === 'html'
          ? sanitizeHtmlLinks(description.body)
          : renderMarkdownToHtml(description.body)
        : '',
    [description]
  );

  return (
    <>
      <WorkspaceDialog
        title="模组详情"
        width="90rem"
        onClose={onClose}
        footer={
          <div className="flex w-full items-center justify-end">
            <span className="mr-auto font-mono-code text-xs text-[#8e9988] truncate max-w-sm">
              {mod.file} {installedVersion(mod) ? `(v${installedVersion(mod)})` : ''}
            </span>
            <button type="button" onClick={onClose} className="ui-btn mc-btn mc-btn-gray">
              返回模组列表
            </button>
          </div>
        }
      >
        <section className="border-2 border-black bg-[#1d231b] p-4 sm:p-5">
          <ModHeading mod={mod} />
        </section>
        <div className="mt-4 flex flex-wrap items-center gap-2">
          <button
            type="button"
            className="ui-btn ui-btn-sm mc-btn-cyan"
            title={!providers.length && !catalogProject ? '在 CurseForge 搜索模组介绍' : undefined}
            onClick={() => {
              if (!providers.length) setBrowseCatalog(true);
              else {
                setProvider(providers[0]);
                setRetry(value => value + 1);
              }
            }}
          >
            <BookOpen size={14} />
            模组详细介绍
          </button>
          <button
            type="button"
            className="ui-btn ui-btn-sm"
            disabled={!!upgradeBlocked || (!providers.length && !mod.mod_id && !mod.upgrade_projects?.length)}
            title={
              upgradeBlocked ||
              (!providers.length ? (mod.mod_id ? '手动选择对应项目' : '无法核实模组标识') : undefined)
            }
            onClick={onUpgrade}
          >
            <ArrowUpCircle size={14} />
            版本升级
          </button>
          <a
            href={`${base}/${encodeURIComponent(mod.file)}/download`}
            download={mod.file}
            className="ui-btn ui-btn-sm"
            title={`下载 ${mod.file}`}
          >
            <Download size={14} />
            下载模组文件
          </a>
        </div>
        {groups.length > 0 && (
          <section className="mt-4 space-y-2.5 border border-[#665638] bg-[#231f18] p-3.5 text-xs">
            <h4 className="font-bold text-[#e5c158]">重复安装的文件或顶层模组</h4>
            {groups.map(group => (
              <details key={`${group.kind}:${group.key}`} className="mc-disclosure">
                <summary className="break-all">
                  {group.kind === 'sha512' ? '文件内容相同（SHA-512）' : `顶层模组 ID 相同 · ${group.key}`} ·{' '}
                  {group.files.length} 份（{group.enabled_count} 份已启用）
                </summary>
                <ul className="mt-2 space-y-1 pl-3">
                  {group.files.map(file => {
                    const member = allMods.find(m => m.file === file);
                    return (
                      <li key={file}>
                        <button
                          className="break-all text-left text-[#bdc7b7] underline disabled:no-underline"
                          disabled={!member || file === mod.file}
                          onClick={() => handleSelectMod(file)}
                        >
                          {file}
                          {member &&
                            ` · ${installedVersion(member) || '版本未知'} · ${member.enabled ? '已启用' : '已停用'}`}
                        </button>
                      </li>
                    );
                  })}
                </ul>
              </details>
            ))}
          </section>
        )}
        <section className="mt-4 border-2 border-black bg-[#1a2017] p-4">
          {issues.length > 0 && (
            <div className="mb-3">
              <AnalysisFindings issues={issues} />
            </div>
          )}
          <ModDependenciesView mod={mod} allMods={allMods} onSelectMod={handleSelectMod} />
        </section>
        <details className="mc-disclosure mt-4 border border-[#2b3b23] bg-[#161a14] p-3 text-xs">
          <summary className="font-medium text-[#cdd6c6] hover:text-white">
            <span>本地文件与校验信息</span>
            <span className="ml-auto font-mono-code text-[11px] text-[#8e9988]">
              {(mod.size / 1024 / 1024).toFixed(2)} MiB
            </span>
          </summary>
          <div className="mt-3 space-y-3">
            <dl className="grid gap-3 text-xs sm:grid-cols-2 xl:grid-cols-4">
              {[
                ['文件', mod.file],
                ['本地描述符版本', mod.version || '未声明'],
                ['模组 ID', mod.mod_id || '未声明'],
                ['作者', mod.authors?.join('、') || '未提供'],
              ].map(([label, value]) => (
                <div key={label} className="min-w-0">
                  <dt className="text-[#8e9988]">{label}</dt>
                  <dd className="mt-0.5 break-all text-[#c8d6bf]">{value}</dd>
                </div>
              ))}
            </dl>
            <ArchiveIdentities fact={fact} />
            <div className="border-t border-[#2b3b23] pt-2.5 space-y-1 font-mono-code text-[11px] text-[#829577]">
              <div className="break-all">SHA-1: {mod.hashes.sha1}</div>
              <div className="break-all">SHA-512: {mod.hashes.sha512}</div>
              {mod.synced_ms && <div>同步时间：{new Date(mod.synced_ms).toLocaleString()}</div>}
              {mod.parse_error && <div className="text-[#c5ad88]">{mod.parse_error}</div>}
            </div>
          </div>
        </details>
      </WorkspaceDialog>

      {browseCatalog &&
        (catalogProject ? (
          <CatalogDetail
            provider={catalogProject.provider}
            hit={directCatalogHit(catalogProject.project_id, mod.name || mod.file)}
            dictionaries={null}
            initialGames={[]}
            initialLoaders={[]}
            backLabel="返回模组信息"
            onClose={() => setBrowseCatalog(false)}
          />
        ) : (
          <ModCatalogDialog
            initialKeyword={mod.name || mod.mod_id || ''}
            onClose={() => setBrowseCatalog(false)}
          />
        ))}

      {provider && (
        <WorkspaceDialog
          title="模组详细介绍"
          layout="detail"
          onClose={() => setProvider('')}
          footer={
            <button type="button" onClick={() => setProvider('')} className="ui-btn mc-btn mc-btn-gray">
              返回模组信息
            </button>
          }
        >
          <section className="border-b-2 border-black bg-[#1d231b] px-5 py-6 sm:px-8 sm:py-8">
            <ModHeading mod={mod} provider={provider} />
          </section>
          <div className="grid items-start gap-6 p-4 sm:p-8 lg:grid-cols-[minmax(0,1fr)_300px] lg:gap-8">
            <aside className="order-last min-w-0 border-2 border-black bg-[#1a2017] p-4 sm:p-5 lg:sticky lg:top-6">
              <h4 className="font-pixel text-xs text-[#e5c158]">介绍来源与本地版本</h4>
              <div role="group" aria-label="介绍平台" className="mt-5 flex flex-wrap gap-2">
                {providers.map(source => (
                  <button
                    key={source}
                    aria-pressed={provider === source}
                    className={`${BUTTON_CLASS} ${provider === source ? '!border-[#87cf69] !text-[#c8edb6]' : ''}`}
                    onClick={() => setProvider(source)}
                  >
                    {platformLabel(source)}
                  </button>
                ))}
              </div>
              {website ? (
                <a
                  className={`${BUTTON_CLASS} mt-3 w-full`}
                  href={website}
                  target="_blank"
                  rel="noopener noreferrer"
                  title="在新标签页打开对应模组页面"
                >
                  <ExternalLink size={14} />
                  访问 {platformLabel(provider)} 网页
                </a>
              ) : (
                <button
                  className={`${BUTTON_CLASS} mt-3 w-full`}
                  disabled
                  title="平台尚未提供有效的对应模组网页链接"
                >
                  <ExternalLink size={14} />
                  访问 {platformLabel(provider)} 网页
                </button>
              )}
              <dl className="mt-5 space-y-3 text-xs">
                {[
                  ['安装版本', installedVersion(mod) || '未声明'],
                  ['环境', environment(mod)],
                  ['作者', mod.authors?.join('、') || '未提供'],
                  ['文件', mod.file],
                ].map(([label, value]) => (
                  <div key={label} className="flex justify-between gap-4">
                    <dt className="shrink-0 text-[#8e9988]">{label}</dt>
                    <dd className="min-w-0 break-all text-right">{value}</dd>
                  </div>
                ))}
              </dl>
              <button
                className={`${BUTTON_CLASS} mt-6 w-full`}
                disabled={loading}
                onClick={() => setRetry(value => value + 1)}
              >
                重新获取介绍
              </button>
              <button
                onClick={() => setDetailTab(t => (t === 'description' ? 'dependencies' : 'description'))}
                className={`${BUTTON_CLASS} mt-3 w-full`}
              >
                {detailTab === 'description' ? '查看依赖关系' : '返回详细介绍与玩法'}
              </button>
            </aside>
            <main className="min-w-0">
              <div className="mb-6 flex flex-wrap items-center justify-between gap-3 border-b-2 border-black">
                <div className="flex gap-2">
                  <button
                    type="button"
                    aria-pressed={detailTab === 'description'}
                    onClick={() => setDetailTab('description')}
                    className={`px-3 py-3 text-xs sm:px-5 sm:text-sm font-medium border-b-2 transition-colors ${
                      detailTab === 'description'
                        ? 'border-[#87cf69] bg-[#2a3524] text-[#c8edb6]'
                        : 'border-transparent text-[#8e9988] hover:text-[#cad8c2]'
                    }`}
                  >
                    介绍与玩法
                  </button>
                  <button
                    type="button"
                    aria-pressed={detailTab === 'dependencies'}
                    onClick={() => setDetailTab('dependencies')}
                    className={`px-3 py-3 text-xs sm:px-5 sm:text-sm font-medium border-b-2 transition-colors ${
                      detailTab === 'dependencies'
                        ? 'border-[#87cf69] bg-[#2a3524] text-[#c8edb6]'
                        : 'border-transparent text-[#8e9988] hover:text-[#cad8c2]'
                    }`}
                  >
                    依赖关系
                  </button>
                </div>
              </div>
              {detailTab === 'dependencies' ? (
                <div className="border-2 border-black bg-[#1a2017] p-4">
                  <ModDependenciesView mod={mod} allMods={allMods} onSelectMod={handleSelectMod} />
                </div>
              ) : loading ? (
                <div role="status" className="flex items-center gap-2 py-12 text-sm text-[#8e9988]">
                  <Loader2 size={18} className="animate-spin" />
                  正在读取平台详细介绍…
                </div>
              ) : error ? (
                <div role="alert" className="border border-[#684333] bg-[#2b211a] p-4 text-sm text-[#edb49a]">
                  <p>{error}</p>
                  <button className={`${BUTTON_CLASS} mt-3`} onClick={() => setRetry(value => value + 1)}>
                    重试
                  </button>
                </div>
              ) : (
                description &&
                (description.body.trim() ? (
                  <div
                    className="break-words text-sm leading-7 text-[#bdc7b7] [&_h1]:my-5 [&_h1]:text-xl [&_h1]:text-white [&_h2]:my-4 [&_h2]:text-lg [&_h2]:text-[#e5c158] [&_h3]:my-3 [&_h3]:text-base [&_p]:my-3 [&_ul]:list-disc [&_ul]:pl-5 [&_ol]:list-decimal [&_ol]:pl-5 [&_a]:text-[#87cf69] [&_a]:underline [&_img]:max-w-full [&_img]:h-auto [&_pre]:overflow-x-auto [&_pre]:bg-[#141812] [&_pre]:p-3 [&_code]:font-mono-code [&_table]:block [&_table]:overflow-x-auto [&_td]:border [&_td]:border-[#35402e] [&_td]:p-2 [&_th]:border [&_th]:border-[#35402e] [&_th]:p-2"
                    onClick={event => {
                      const anchor = (event.target as Element).closest('a');
                      if (anchor) {
                        event.preventDefault();
                        openLink(anchor.getAttribute('href') || '');
                      }
                    }}
                    onAuxClick={event => {
                      if ((event.target as Element).closest('a')) event.preventDefault();
                    }}
                    dangerouslySetInnerHTML={{ __html: html }}
                  />
                ) : (
                  <p className="py-12 text-sm text-[#8e9988]">该模组在平台上暂未提供详细介绍。</p>
                ))
              )}
            </main>
          </div>
        </WorkspaceDialog>
      )}

      {external && (
        <WorkspaceDialog
          title="外部链接"
          compact
          onClose={() => setExternal(null)}
          footer={
            <button type="button" className="ui-btn mc-btn mc-btn-gray" onClick={() => setExternal(null)}>
              返回介绍
            </button>
          }
        >
          <p className="text-sm leading-7 text-[#bdc7b7]">
            此链接不会自动打开。可复制地址后自行访问，或返回阅读已关联平台的详细介绍。
          </p>
          <label className="mt-4 block text-xs text-[#8e9988]">
            链接地址
            <input
              aria-label="外部链接地址"
              readOnly
              value={external}
              onFocus={event => event.currentTarget.select()}
              className="mt-2 w-full border-2 border-[#46543b] bg-[#12170f] p-3 font-mono-code text-xs text-[#e8ece1]"
            />
          </label>
        </WorkspaceDialog>
      )}
    </>
  );
};
