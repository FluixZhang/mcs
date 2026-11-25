import { useCallback, useEffect, useRef, useState } from 'react';
import { Database, Layers, RefreshCw, ShieldCheck } from 'lucide-react';
import { BridgeFilesSection } from '../workspace/BridgeFilesPanel';
import { useBridgeCancel } from './useBridgeCancel';
import { AutoMatchPanel } from './AutoMatchPanel';
import { BridgeRunPanel } from './BridgeRunPanel';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import { BridgeValidationTree, type MatchTarget } from './BridgeValidationTree';
import { BridgeValidationDialog } from './BridgeValidationDialog';
import { validationLabel, active, loaderName, maintainedMcVersion, needsCatalog, newest, readActivity, readCatalog, readMcVersions, submit, type Catalog, type Target } from './bridgeValidation';

export function CompatibilitySection({
  onOpenCache,
  onOpenMetadata,
}: {
  onOpenCache?: () => void;
  onOpenMetadata?: () => void;
}) {
  const [catalog, setCatalog] = useState<Catalog | null>(null);
  const [mc, setMc] = useState('');
  const [official, setOfficial] = useState<string[]>([]);
  const [versionsError, setVersionsError] = useState(false);
  const [target, setTarget] = useState<Target | null>(null);
  const [trialLoader, setTrialLoader] = useState('fabric');
  const [trialVersion, setTrialVersion] = useState('');
  const [match, setMatch] = useState<MatchTarget | null>(null);
  const [stopOnUnmatched, setStopOnUnmatched] = useState(true);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [activityError, setActivityError] = useState('');
  const [notice, setNotice] = useState('');
  const read = useRef<AbortController | null>(null);
  const mounted = useRef(false);
  const lock = useRef(false);

  const refresh = useCallback(async () => {
    read.current?.abort();
    const controller = new AbortController(); read.current = controller;
    setLoading(true); setError('');
    try {
      const result = await readCatalog(controller.signal);
      if (!controller.signal.aborted) setCatalog(result);
    } catch (e) { if (!controller.signal.aborted) setError(`读取验证目录失败：${(e as Error).message}`); }
    finally { if (!controller.signal.aborted) setLoading(false); }
  }, []);

  useEffect(() => {
    mounted.current = true; void refresh();
    const versions = new AbortController();
    void readMcVersions(versions.signal).then(ids => { if (!versions.signal.aborted) setOfficial(ids); })
      .catch(() => { if (!versions.signal.aborted) setVersionsError(true); });
    return () => { mounted.current = false; read.current?.abort(); versions.abort(); };
  }, [refresh]);

  useEffect(() => {
    if (busy || loading || !catalog) return;
    const controller = new AbortController();
    const delay = catalog.auto_match_jobs?.some(j => active(j.status)) || catalog.runs.some(r => active(r.status)) || catalog.sync_jobs.some(j => active(j.status)) ? 2000 : 10000;
    let timer: number, reading = false;
    const schedule = () => {
      window.clearTimeout(timer);
      if (!controller.signal.aborted && !document.hidden) timer = window.setTimeout(poll, delay);
    };
    async function poll() {
      if (reading || document.hidden) return;
      reading = true;
      try {
        const activity = await readActivity(controller.signal);
        if (controller.signal.aborted) return;
        setActivityError('');
        if (needsCatalog(catalog!, activity)) { await refresh(); return; }
        const { run, sync_jobs, auto_match_jobs } = activity;
        setCatalog(prev => prev && ({ ...prev, sync_jobs, auto_match_jobs, runs: run ? prev.runs.map(r => r.id === run.id ? run : r) : prev.runs }));
      } catch (e) { if (!controller.signal.aborted) setActivityError(`读取活动状态失败：${(e as Error).message}`); }
      finally { reading = false; schedule(); }
    }
    const visibility = () => { window.clearTimeout(timer); if (!document.hidden) void poll(); };
    document.addEventListener('visibilitychange', visibility); schedule();
    return () => { controller.abort(); window.clearTimeout(timer); document.removeEventListener('visibilitychange', visibility); };
  }, [busy, loading, catalog, refresh]);

  const mutate = async (action: 'sync' | 'verify' | 'auto-match', body: { mc_version: string; stop_on_unmatched?: boolean } | (Target & { artifact_id: string })) => {
    if (lock.current) return;
    lock.current = true; setBusy(true); setError(''); setNotice('');
    try {
      await submit(action, body);
      if (!mounted.current) return;
      setTarget(null); setMatch(null); setNotice(action === 'sync' ? '已提交版本同步任务。' : action === 'auto-match' ? '已提交自动匹配任务。' : '已提交验证。');
      await refresh();
    } catch (e) { if (mounted.current) setError(`操作失败：${(e as Error).message}`); }
    finally { lock.current = false; if (mounted.current) setBusy(false); }
  };

  const blocked = busy || loading;
  const declaredVersions = versionsError ? catalog?.artifacts.flatMap(a => a.mc_versions.filter(v => /^\d+(?:\.\d+)+$/.test(v))) ?? [] : [];
  const options = [...new Set([...official, ...declaredVersions, ...(catalog?.targets ?? []).map(t => t.mc_version),
    ...(catalog?.runs ?? []).map(r => r.mc_version), ...(catalog?.sync_jobs ?? []).map(j => j.mc_version)])].filter(maintainedMcVersion).sort(newest);
  const selectedMC = options.includes(mc) ? mc : options[0] ?? '';
  useEffect(() => { if (selectedMC !== mc) setMc(selectedMC); }, [mc, selectedMC]);

  const targets = catalog?.targets.filter(t => t.mc_version === selectedMC) ?? [];
  const runs = catalog?.runs ?? [];
  const selectedRuns = runs.filter(r => r.mc_version === selectedMC);
  const jobs = catalog?.sync_jobs.filter(j => j.mc_version === selectedMC) ?? [];
  const cancelSync = useBridgeCancel('sync');
  const syncing = catalog?.sync_jobs.find(job => active(job.status));

  return (
    <section
      className="flex flex-col bg-[#242823] text-[#e8ece1] min-h-full text-[13px]"
      aria-labelledby="compatibility-title"
    >
      {/* Part 1: Bridge Files Inventory */}
      <div className="border-b-4 border-black">
        <BridgeFilesSection onRemoved={refresh} />
      </div>

      {/* Part 2: Bridge Compatibility Validation Lab */}
      <div className="mc-section-header px-4 py-3 flex-wrap gap-3">
        <div className="flex items-start gap-2.5 min-w-0">
          <ShieldCheck size={18} className="shrink-0 text-[#8fdf76] mt-0.5" />
          <div className="min-w-0">
            <h2 id="compatibility-title" className="ui-panel-title">Bridge 兼容性验证</h2>
            <p className="mt-0.5 text-xs font-mono-code text-[#8e9988]">
              目标目录与服务端版本元数据应用层规则保持一致（标准正式版、MC 精确依赖与 Fabric 120 小时截止约束），以隔离真服实测结果为准。
            </p>
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-2 ml-auto">
          {onOpenMetadata && (
            <button type="button" className="mc-btn mc-btn-gray ui-btn ui-btn-sm flex items-center gap-1" onClick={onOpenMetadata}>
              <Layers size={12} /> 服务端版本元数据
            </button>
          )}
          {onOpenCache && (
            <button type="button" className="mc-btn mc-btn-gray ui-btn ui-btn-sm flex items-center gap-1" onClick={onOpenCache}>
              <Database size={12} /> 查看服务端基础缓存
            </button>
          )}
          <button
            type="button"
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm flex items-center gap-1"
            disabled={blocked}
            onClick={() => void refresh()}
          >
            <RefreshCw size={12} className={loading ? 'animate-spin' : ''} /> 刷新目录
          </button>
        </div>
      </div>

      {/* Control Toolbar */}
      <div className="mc-toolbar border-t-0 border-x-0 border-b-2 border-black flex-wrap gap-3 px-4 py-2.5">
        <label className="flex items-center gap-2 text-xs font-mono-code text-[#a4ad9f]">
          <span>MC 版本</span>
          <select
            className="mc-select !py-1 min-w-[140px]"
            value={selectedMC}
            disabled={!options.length || busy}
            onChange={e => { setMc(e.target.value); setNotice(''); }}
          >
            {!options.length && <option value="">暂无可选版本</option>}
            {options.map(v => <option value={v} key={v}>{v}</option>)}
          </select>
        </label>
        <button
          type="button"
          className="mc-btn mc-btn-green ui-btn ui-btn-sm"
          disabled={!selectedMC || blocked || !catalog || !!syncing}
          onClick={() => void mutate('sync', { mc_version: selectedMC })}
        >
          {syncing ? `${syncing.status === 'cancelling' ? '正在取消同步' : '正在同步'} MC ${syncing.mc_version}…` : '同步版本列表'}
        </button>
        {syncing?.status === 'running' && cancelSync(syncing.id)}
        {syncing?.status === 'cancelling' && (
          <p role="status" className="text-xs font-mono-code text-[#e5c158]">
            正在等待当前加载器请求结束（最多 30 秒），不会同步后续加载器。
          </p>
        )}
      </div>

      <div className="p-4 space-y-4">
        {versionsError && (
          <div className="border border-[#5a4a1e] bg-[#241f10] px-3 py-2 text-xs font-mono-code text-[#e5c158]">
            未能读取官方 MC 版本列表，仅显示本地目录中的版本。
          </div>
        )}
        {(busy || loading || notice) && (
          <p role="status" className="border border-[#2f5623] bg-[#162213] px-3 py-2 text-xs font-mono-code text-[#9fdf86]">
            {busy ? '正在执行操作…' : loading ? '正在读取验证目录…' : notice}
          </p>
        )}
        {activityError && (
          <p role="status" className="border border-[#5a4a1e] bg-[#241f10] px-3 py-2 text-xs font-mono-code text-[#e5c158]">
            {activityError}
          </p>
        )}
        {error && !match && !target && (
          <p role="alert" className="border-2 border-[#6b2b2b] bg-[#2a1717] px-3 py-2 text-xs font-mono-code text-[#ffa99c]">
            {error}
          </p>
        )}

        {catalog && <AutoMatchPanel jobs={catalog.auto_match_jobs ?? []} capabilities={catalog.capabilities} />}

        {catalog && selectedMC && (
          <div className="grid gap-4 lg:grid-cols-2 items-start">
            <section className="min-w-0 border-2 border-black bg-[#1b1f19]">
              <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center justify-between">
                <h3 className="ui-panel-title">目标目录</h3>
                <span className="text-xs font-mono-code text-[#8e9988]">MC {selectedMC} · {targets.length} 个目标</span>
              </div>
              <div className="p-3 space-y-3">
                <p className="text-xs font-mono-code text-[#8e9988]">
                  右键或打开行末菜单：可对整个加载器目录自动匹配，也可对单个版本自动匹配或手动选择文件验证。
                </p>

                <details className="border border-[#2e352a] bg-[#151813] p-2.5 text-xs font-mono-code">
                  <summary className="cursor-pointer text-[#e5c158] font-semibold">
                    手动验证未列出的加载器版本
                  </summary>
                  <form
                    className="mt-2.5 flex flex-wrap items-end gap-2"
                    onSubmit={e => {
                      e.preventDefault(); if (blocked) return;
                      const loader_version = trialVersion.trim();
                      setError(''); setTarget({ mc_version: selectedMC, loader: trialLoader, loader_version });
                    }}
                  >
                    <label className="flex flex-col gap-1 text-[#a4ad9f]">
                      <span>加载器</span>
                      <select className="mc-select !py-1" value={trialLoader} onChange={e => setTrialLoader(e.target.value)}>
                        {['fabric', 'forge', 'neoforge'].map(l => <option key={l} value={l}>{loaderName(l)}</option>)}
                      </select>
                    </label>
                    <label className="flex flex-col gap-1 text-[#a4ad9f] flex-1 min-w-[140px]">
                      <span>准确的版本号</span>
                      <input
                        required
                        maxLength={100}
                        className="mc-input !py-1 w-full"
                        placeholder="例如 0.10.7"
                        value={trialVersion}
                        onChange={e => setTrialVersion(e.target.value)}
                      />
                    </label>
                    <button
                      className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                      disabled={blocked || !/^\d[0-9A-Za-z._+-]*$/.test(trialVersion.trim())}
                    >
                      选择文件验证
                    </button>
                  </form>
                  <p className="mt-2 text-[#7f8a78]">未同步的构建可用通配工件尝试验证。验证不会启动或修改现有实例。</p>
                </details>

                {jobs.map(job => (
                  <div key={job.id} className="border border-[#2e352a] bg-[#151813] p-2.5 text-xs font-mono-code break-words space-y-1">
                    <p className="font-semibold text-[#e8ece1]">
                      同步任务 {job.id} · <span className="text-[#8fdf76]">{validationLabel(job.status)}</span>
                    </p>
                    <ul className="space-y-0.5 pl-3 list-disc text-[#a4ad9f]">
                      {job.lines.map(line => (
                        <li key={line.loader}>
                          {loaderName(line.loader)} · {validationLabel(line.status)}
                          {line.count != null && ` · ${line.count} 个版本`}
                          {line.error && `：${line.error}`}
                        </li>
                      ))}
                    </ul>
                  </div>
                ))}

                <BridgeValidationTree
                  key={selectedMC}
                  mcVersion={selectedMC}
                  targets={targets}
                  runs={selectedRuns}
                  busy={blocked}
                  matching={!!catalog.auto_match_jobs?.some(j => active(j.status))}
                  autoMatch={t => { setError(''); setStopOnUnmatched(true); setMatch(t); }}
                  choose={t => { setError(''); setTarget(t); }}
                />
              </div>
            </section>

            <div className="min-w-0">
              <BridgeRunPanel
                autoRunIds={(catalog.auto_match_jobs ?? []).flatMap(j => j.current_run_id ? [j.current_run_id] : [])}
                key={selectedMC}
                runs={runs}
                mcVersion={selectedMC}
                capabilities={catalog.capabilities}
              />
            </div>
          </div>
        )}
      </div>

      {match && (
        <WorkspaceDialog
          title="自动匹配 Bridge"
          onClose={() => { if (!busy) { setMatch(null); setError(''); } }}
          footer={
            <>
              <button className="ui-btn" disabled={busy} onClick={() => { setMatch(null); setError(''); }}>取消</button>
              <button
                className="ui-btn"
                disabled={busy}
                onClick={() => void mutate('auto-match', match.loader_version ? match : { ...match, stop_on_unmatched: stopOnUnmatched })}
              >
                开始匹配
              </button>
            </>
          }
        >
          <p>目标：MC {match.mc_version} / {loaderName(match.loader)} / {match.loader_version ?? '整个加载器目录'}</p>
          {!match.loader_version && <p>从高到低检查加载器版本，跳过已匹配版本和带有 build、beta、alpha、test 等标记的非标准版本。</p>}
          {!match.loader_version && (
            <label className="flex items-start gap-2">
              <input type="checkbox" checked={stopOnUnmatched} disabled={busy} onChange={e => setStopOnUnmatched(e.target.checked)} />
              遇到未匹配版本时停止（取消勾选则继续匹配后续版本）
            </label>
          )}
          <p>每个版本最多验证两个推荐文件；首个文件完全兼容后不再尝试其他文件。任务由服务端保存，关闭页面不会中止任务。</p>
          <p>将按管理员授权在独立临时服设置 <code>eula=true</code>（<a href="https://aka.ms/MinecraftEULA" target="_blank" rel="noreferrer" className="underline">Minecraft EULA</a>）。</p>
          {error && <p role="alert">{error}</p>}
        </WorkspaceDialog>
      )}
      {target && catalog && (
        <BridgeValidationDialog
          target={target}
          artifacts={catalog.artifacts}
          busy={busy}
          error={error}
          onClose={() => { if (!busy) { setTarget(null); setError(''); } }}
          verify={artifact_id => void mutate('verify', { ...target, artifact_id })}
        />
      )}
    </section>
  );
}
