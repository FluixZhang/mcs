import React, { useEffect, useRef, useState } from 'react';
import { TaskMinimizeButton } from '../ui/TaskMinimizeButton';
import { useInstallerTask } from './useInstallerTask';
import type { TaskRecord } from '../tasks/taskTypes';
import type { PackUpgrade } from './PackUpgrade';
import { InstallTargetType, ModpackItem } from '../../types/installer';
import { BaseLoaderPicker } from './BaseLoaderPicker';
import { ModpackPicker } from './ModpackPicker';
import { ModpackDetailModal } from './ModpackDetailModal';
import { InstallConfirmation } from './InstallConfigForm';
import { WorkspaceDialog } from '../workspace/WorkspaceDialog';
import {
  ImportJobPanel,
  ImportSnapshot,
  InstallationSnapshot,
  UploadProgress,
  BaseInstallKind,
  cancelImport,
  normalizeJobPhase,
  startBaseInstallation,
  startInstallation,
  startRemoteImport,
  uploadImport,
} from './ImportWorkflow';
import { ArrowLeft, ArrowRight, Box, Check, ChevronDown, FolderUp, Layers, Package, RefreshCw, X } from 'lucide-react';

interface ModpackInstallerModalProps {
  /** Controls overlay visibility only; the wizard stays mounted while hidden. */
  upgrade?: PackUpgrade | null;
  isOpen: boolean;
  tasks: readonly TaskRecord[];
  /** Cancel + full reset (user pressed 取消). */
  onClose: () => void;
  /** Hide the overlay but keep the running session alive. */
  onMinimize: () => void;
  onInstanceCreated: (instance: { id: string; name: string; loader: string; mc_version: string }) => void;
  /** Reports the live session summary (or null) so the host can show a task chip. */
  onSessionChange: (session: { active: boolean; label: string; step: string; taskId?: string } | null) => void;
}

type Step = 'TYPE' | 'SELECT' | 'ANALYZE' | 'CONFIRM' | 'INSTALL';
type Mode = 'remote' | 'local' | 'base';

const sourceLabel = (provider?: string) => provider?.replace('_', '').toLowerCase() === 'curseforge' ? 'CurseForge' : 'Modrinth';
// Base-server display name for the instance suggestion (family label + MC version).
const baseFamilyLabel = (target: InstallTargetType) => target === 'vanilla' ? 'Minecraft' : target === 'neoforge' ? 'NeoForge' : target === 'forge' ? 'Forge' : 'Fabric';
// Backend instance IDs are limited to [A-Za-z0-9_-]{1,64}; derive a sane default the user can edit.
const slugifyInstanceId = (value: string): string => {
  const slug = value.toLowerCase().replace(/[^a-z0-9_-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 64);
  return slug || 'server';
};
const versionId = (version: any) => version?.version_id || version?.versionId || '';
const versionName = (version: any) => version?.version_name || version?.versionName || version?.version_number || version?.versionNumber || '请选择版本';
const mcVersions = (version: any) => version?.game_versions || version?.gameVersions || [];
const loaderTypes = (version: any): string[] => (version?.loaders || []).map((loader: string) => (({ neoforge: 'NeoForge', forge: 'Forge', fabric: 'Fabric', quilt: 'Quilt' } as Record<string, string>)[loader.toLowerCase()] || loader));

export const ModpackInstallerModal: React.FC<ModpackInstallerModalProps> = ({ upgrade, isOpen, tasks, onClose, onMinimize, onInstanceCreated, onSessionChange }) => {
  const [step, setStep] = useState<Step>(upgrade ? 'SELECT' : 'TYPE');
  const [mode, setMode] = useState<Mode>('remote');
  const [target, setTarget] = useState<InstallTargetType>('modpack');
  const [pack, setPack] = useState<ModpackItem | null>(upgrade?.pack ?? null);
  const [version, setVersion] = useState<any>(null);
  const [versions, setVersions] = useState<any[]>([]);
  const [loadingVersions, setLoadingVersions] = useState(false);
  const [versionsError, setVersionsError] = useState('');
  const [detailOpen, setDetailOpen] = useState(false);
  const [upgradeSelection, setUpgradeSelection] = useState<any>(null);
  // Base-server artifact selection only. Runtime settings belong to the backend, not this wizard.
  const [baseArtifact, setBaseArtifact] = useState({ mcVersion: '', loaderVersion: '' });
  const [pickerRefreshToken, setPickerRefreshToken] = useState(0);
  const [staleSelectionNotice, setStaleSelectionNotice] = useState<string | null>(null);

  // Backend analysis job (upload / remote preview): durable snapshot + logs.
  const [importId, setImportId] = useState<string | null>(null);
  const [importSnapshot, setImportSnapshot] = useState<ImportSnapshot | null>(null);
  const [uploadProgress, setUploadProgress] = useState<UploadProgress | null>(null);
  const [analysisError, setAnalysisError] = useState('');
  const [starting, setStarting] = useState(false);

  // Backend installation job: durable progress + logs, real instance only on success.
  const [installId, setInstallId] = useState<string | null>(null);
  const [installSnapshot, setInstallSnapshot] = useState<InstallationSnapshot | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [installError, setInstallError] = useState('');
  const [completedInstance, setCompletedInstance] = useState<{ id: string; name: string; loader: string; mc_version: string } | null>(null);

  const fileInputRef = useRef<HTMLInputElement>(null);
  const analysisAbortRef = useRef<AbortController | null>(null);
  const installAbortRef = useRef<AbortController | null>(null);
  const importIdRef = useRef<string | null>(null);
  const installedRef = useRef(false);
  const submittingRef = useRef(false);
  // True once the analysis import has been handed to an installation; never delete it afterwards.
  const consumedRef = useRef(false);
  // Monotonic session token: any async result from a previous wizard session is discarded.
  const sessionRef = useRef(0);
  const onInstanceCreatedRef = useRef(onInstanceCreated);
  const onSessionChangeRef = useRef(onSessionChange);

  useEffect(() => { onInstanceCreatedRef.current = onInstanceCreated; }, [onInstanceCreated]);
  useEffect(() => { onSessionChangeRef.current = onSessionChange; }, [onSessionChange]);

  useEffect(() => {
    if (!isOpen) return;
    const previous = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    return () => { document.body.style.overflow = previous; };
  }, [isOpen]);

  // Full state reset. Aborts any in-flight request so no stale snapshot can land.
  const resetWizard = () => {
    sessionRef.current += 1;
    analysisAbortRef.current?.abort(); analysisAbortRef.current = null;
    installAbortRef.current?.abort(); installAbortRef.current = null;
    importIdRef.current = null;
    installedRef.current = false;
    consumedRef.current = false;
    setStep('TYPE');
    setMode('remote');
    setTarget('modpack');
    setPack(null);
    setVersion(null);
    setVersions([]);
    setLoadingVersions(false);
    setVersionsError('');
    setDetailOpen(false);
    setBaseArtifact({ mcVersion: '', loaderVersion: '' });
    setStaleSelectionNotice(null);
    setImportId(null);
    setImportSnapshot(null);
    setUploadProgress(null);
    setAnalysisError('');
    setStarting(false);
    setInstallId(null);
    setInstallSnapshot(null);
    setSubmitting(false);
    setSubmitError(null);
    setInstallError('');
    setCompletedInstance(null);
  };

  const trackingId = step === 'ANALYZE' ? importId : step === 'INSTALL' && !completedInstance ? installId : null;
  const trackingKind = step === 'INSTALL' ? 'installation' : 'import';
  const feedTask = tasks.find(task => task.kind === trackingKind && task.id === trackingId);
  const tracking = useInstallerTask(trackingKind, trackingId, feedTask);
  const analysisTask = trackingKind === 'import' ? tracking.snapshot : undefined;
  const installationTask = trackingKind === 'installation' ? tracking.snapshot : undefined;
  const installPhase = normalizeJobPhase(installSnapshot?.status);
  const backgroundOnly = !!installId && !tracking.missing && (installPhase === 'analyzing' || installPhase === 'blocked');

  // Before submission, cancel discards abandoned analysis. During the handoff
  // destructive close is blocked; running/blocked installations may only be minimized.
  const handleClose = () => {
    if (submittingRef.current) return;
    if (backgroundOnly) { onMinimize(); return; }
    const id = importIdRef.current;
    if (id && !consumedRef.current) void cancelImport(id);
    resetWizard();
    onClose();
  };

  // Minimize hides the overlay without touching state: the session (and any
  // running analysis/installation) keeps going in the background.
  const handleMinimize = () => { onMinimize(); };

  // Publish the live session to the host (used for the minimized task chip).
  // Active once a pack/kind is chosen (step !== 'TYPE'); cleared on reset or success.
  const sessionLabel = mode === 'base'
    ? `${target === 'vanilla' ? '原版' : baseFamilyLabel(target)} ${baseArtifact.mcVersion}`.trim()
    : (pack?.name || importSnapshot?.result?.name || completedInstance?.name || '整合包');
  const sessionActive = step !== 'TYPE' && !completedInstance;
  // A terminal or missing installation can be reset, unlike a running installation.
  const canMinimize = sessionActive && (!installId || backgroundOnly);
  const taskId = (step === 'INSTALL' ? installId : step === 'ANALYZE' || step === 'CONFIRM' ? importId : null) ?? undefined;

  useEffect(() => {
    onSessionChangeRef.current(sessionActive ? { active: true, label: sessionLabel, step, taskId } : null);
  }, [sessionActive, sessionLabel, step, taskId]);

  // Remote version list for the selected community modpack.
  useEffect(() => {
    if (!pack) return;
    const controller = new AbortController();
    const provider = pack.provider.toLowerCase().replace('_', '');
    const id = (pack as any).raw_id || pack.id.split(':').pop();
    setLoadingVersions(true);
    setVersionsError('');
    setVersions([]);
    fetch(`/api/modpacks/${provider}/${encodeURIComponent(id || '')}/versions`, { signal: controller.signal })
      .then(async (response) => {
        if (!response.ok) throw new Error('版本列表暂时不可用，请重新选择或稍后重试。');
        const data = await response.json();
        if (!Array.isArray(data)) throw new Error('版本列表格式无效');
        if (!upgrade) return data;
        const current = data.findIndex(item => versionId(item) === upgrade.currentVersionId);
        const choices = (current < 0 ? data : data.slice(0, current)).filter(item => versionId(item));
        if (!choices.length) throw new Error('暂无可升级的版本，请重新检查更新。');
        return choices;
      })
      .then((data) => {
        if (controller.signal.aborted) return;
        setVersions(data);
        setVersion((current: any) => data.find((item: any) => versionId(item) === versionId(current)) || data.find((item: any) => versionId(item) === upgrade?.latestVersionId) || data[0] || null);
      })
      .catch((error) => { if (!controller.signal.aborted) setVersionsError(error.message); })
      .finally(() => { if (!controller.signal.aborted) setLoadingVersions(false); });
    return () => controller.abort();
  }, [pack?.id, pack?.provider, upgrade]);

  useEffect(() => {
    if (step !== 'ANALYZE' || !analysisTask) return;
    const snapshot = analysisTask as ImportSnapshot;
    setImportSnapshot(snapshot);
    setAnalysisError('');
    const phase = normalizeJobPhase(snapshot.status);
    if (phase === 'ready') {
      setUploadProgress(null);
      if (snapshot.result) setStep('CONFIRM');
      else setAnalysisError('分析任务未返回整合包信息，请重新分析。');
    }
  }, [analysisTask, step]);

  useEffect(() => {
    if (!installationTask || installedRef.current) return;
    const snapshot = installationTask as InstallationSnapshot;
    setInstallSnapshot(snapshot);
    setInstallError('');
    if (normalizeJobPhase(snapshot.status) !== 'ready') return;
    const delivered = snapshot.result?.instance;
    const instance = delivered?.metadata || delivered;
    if (typeof instance?.id !== 'string' || !instance.id.trim()) {
      setInstallError('安装任务未返回已注册的实例信息，不能确认交付成功。');
      return;
    }
    // Reconnects and fallback polls can replay the same completion.
    installedRef.current = true;
    const normalized = { id: instance.id, name: String(instance.name ?? instance.id), loader: String(instance.loader ?? ''), mc_version: String(instance.mc_version ?? '') };
    setCompletedInstance(normalized);
    onInstanceCreatedRef.current(normalized);
  }, [installationTask]);

  const selectPack = (nextPack: ModpackItem, nextVersion?: any) => {
    const samePack = pack?.id === nextPack.id;
    setPack(nextPack);
    if (nextVersion) setVersion(nextVersion);
    else if (!samePack) setVersion(null);
  };

  const clearImportJob = () => {
    const id = importIdRef.current;
    if (id) { void cancelImport(id); importIdRef.current = null; setImportId(null); }
    setImportSnapshot(null);
    setUploadProgress(null);
    setAnalysisError('');
    setStarting(false);
  };

  // Remote pack/version: backend preview + analysis, then info confirmation.
  const startRemoteAnalysis = async (selected = version) => {
    if (!pack || !selected) return;
    clearImportJob();
    analysisAbortRef.current?.abort();
    const controller = new AbortController();
    analysisAbortRef.current = controller;
    const session = sessionRef.current;
    setStarting(true);
    setStep('ANALYZE');
    try {
      const projectId = (pack as any).raw_id || pack.id.split(':').pop() || '';
      const id = await startRemoteImport({ provider: pack.provider.toLowerCase().replace('_', ''), project_id: projectId, version_id: versionId(selected), name: pack.name }, controller.signal);
      if (controller.signal.aborted || sessionRef.current !== session) { void cancelImport(id); return; }
      importIdRef.current = id;
      setImportId(id);
    } catch (error: any) {
      if (error?.name === 'AbortError' || controller.signal.aborted || sessionRef.current !== session) return;
      setAnalysisError(error?.message || '无法启动整合包分析');
    } finally {
      if (analysisAbortRef.current === controller) setStarting(false);
    }
  };

  // Local ZIP/MRPACK: raw binary upload, then backend extraction + identification.
  const handleFileSelected = async (file: File) => {
    clearImportJob();
    analysisAbortRef.current?.abort();
    const controller = new AbortController();
    analysisAbortRef.current = controller;
    const session = sessionRef.current;
    setMode('local');
    setStep('ANALYZE');
    setStarting(true);
    setUploadProgress({ fileName: file.name, loaded: 0, total: file.size });
    try {
      const id = await uploadImport(file, {
        signal: controller.signal,
        onProgress: (loaded, total) => { if (sessionRef.current === session) setUploadProgress({ fileName: file.name, loaded, total }); },
      });
      if (controller.signal.aborted || sessionRef.current !== session) { void cancelImport(id); return; }
      importIdRef.current = id;
      setUploadProgress(null);
      setImportId(id);
    } catch (error: any) {
      if (error?.name === 'AbortError' || controller.signal.aborted || sessionRef.current !== session) return;
      setUploadProgress(null);
      setAnalysisError(error?.message || '整合包上传失败');
    } finally {
      if (analysisAbortRef.current === controller) setStarting(false);
    }
  };

  const cancelAnalysis = () => {
    analysisAbortRef.current?.abort(); analysisAbortRef.current = null;
    clearImportJob();
    if (mode === 'remote') { setStep('SELECT'); }
    else { setMode('remote'); setStep('TYPE'); }
  };

  const retryAnalysis = () => {
    const wasRemote = mode === 'remote';
    analysisAbortRef.current?.abort(); analysisAbortRef.current = null;
    clearImportJob();
    if (wasRemote) void startRemoteAnalysis();
    else { setMode('remote'); setStep('TYPE'); }
  };

  const goBack = () => {
    if (submittingRef.current) return;
    if (step === 'CONFIRM') {
      setSubmitError(null);
      if (mode === 'base' || mode === 'remote') setStep('SELECT');
      else setStep('TYPE');
      return;
    }
    setStep('TYPE');
  };

  const submitInstall = async ({ name, instanceId, agreeEula, syncModInfo }: { name: string; instanceId: string; agreeEula: boolean; syncModInfo: boolean }) => {
    // Client-side guard mirrors the backend contract: a precise loader build is
    // required for every non-vanilla family. Server 400/409 errors are surfaced
    // through startBaseInstallation's error message below.
    if (mode === 'base') {
      if (!baseArtifact.mcVersion) { setSubmitError('请先选择 Minecraft 版本'); return; }
      if (target !== 'vanilla' && !baseArtifact.loaderVersion) { setSubmitError('请先选择加载器构建版本'); return; }
    } else if (!importId) {
      return;
    }
    if (submittingRef.current) return;
    submittingRef.current = true;
    installAbortRef.current?.abort();
    const controller = new AbortController();
    installAbortRef.current = controller;
    const session = sessionRef.current;
    setSubmitting(true);
    setSubmitError(null);
    try {
      const id = mode === 'base'
        ? await startBaseInstallation({
            kind: target as BaseInstallKind,
            mc_version: baseArtifact.mcVersion,
            loader_version: target === 'vanilla' ? null : baseArtifact.loaderVersion,
            name,
            instance_id: instanceId,
            agree_eula: agreeEula,
          }, controller.signal)
        : await startInstallation({ import_id: importId!, name, instance_id: instanceId, agree_eula: agreeEula, sync_mod_info: syncModInfo }, controller.signal);
      if (controller.signal.aborted || sessionRef.current !== session) return;
      if (mode !== 'base') consumedRef.current = true;
      setInstallId(id);
      setStep('INSTALL');
    } catch (error: any) {
      if (error?.name === 'AbortError' || controller.signal.aborted || sessionRef.current !== session) return;
      const msg = error?.message || '无法启动安装';
      if (mode === 'base' && typeof msg === 'string' && msg.includes('selection_stale')) {
        setStaleSelectionNotice(msg.replace(/^selection_stale:\s*/i, ''));
      }
      setSubmitError(msg);
    } finally {
      if (installAbortRef.current === controller) { submittingRef.current = false; setSubmitting(false); }
    }
  };

  const isPack = mode === 'remote';
  const chosenMc = isPack ? mcVersions(version).join(', ') : baseArtifact.mcVersion;
  const chosenLoader = isPack ? loaderTypes(version).join(' / ') : target === 'vanilla' ? 'Vanilla' : target;
  const selectedName = isPack ? pack?.name : `${baseFamilyLabel(target)} ${baseArtifact.mcVersion}`;
  const baseSuggestedId = slugifyInstanceId(selectedName || '');
  const ready = isPack ? !!pack && !!version && !loadingVersions && !versionsError : !!baseArtifact.mcVersion && (target === 'vanilla' || !!baseArtifact.loaderVersion);
  const stepItems: { id: Step; label: string }[] = mode === 'base'
    ? [{ id: 'TYPE', label: '选择类型' }, { id: 'SELECT', label: '选择服务端版本' }, { id: 'CONFIRM', label: '信息确认' }, { id: 'INSTALL', label: '安装部署' }]
    : mode === 'local'
    ? [{ id: 'TYPE', label: '选择类型' }, { id: 'ANALYZE', label: '分析整合包' }, { id: 'CONFIRM', label: '信息确认' }, { id: 'INSTALL', label: '安装部署' }]
    : [{ id: 'TYPE', label: '选择类型' }, { id: 'SELECT', label: '选择整合包与版本' }, { id: 'ANALYZE', label: '分析整合包' }, { id: 'CONFIRM', label: '信息确认' }, { id: 'INSTALL', label: '安装部署' }];
  const stepIndex = stepItems.findIndex((item) => item.id === step);
  const packIcon = (size: string) => pack?.iconUrl
    ? <img src={pack.iconUrl} alt="" className={`${size} object-cover border-2 border-black shrink-0`} />
    : <div className={`${size} bg-[#26351f] border-2 border-black grid place-items-center shrink-0`}><Package className="text-[#80bf62]" size={28} /></div>;
  const versionSelector = (
    <div className="min-w-0 flex-1 sm:flex-none sm:w-64">
    <label htmlFor="selected-pack-version" className="block text-[10px] text-[#8e9988] mb-1">整合包版本</label>
    {loadingVersions ? <span className="text-xs flex items-center gap-1 text-[#a4dd87]"><RefreshCw size={12} className="animate-spin" />正在获取版本…</span> : <div className="relative"><select id="selected-pack-version" aria-label="已选整合包版本" value={versionId(version)} onChange={e => setVersion(versions.find(item => versionId(item) === e.target.value) || null)} className="appearance-none w-full bg-[#222c1c] border border-[#485c3a] text-[#dce8d2] text-xs py-2 pl-3 pr-8 truncate focus:outline-none focus:border-[#a4dd87]">{!version && <option value="">请选择版本</option>}{versions.map(item => <option key={versionId(item)} value={versionId(item)}>{versionName(item)}</option>)}</select><ChevronDown size={12} className="absolute right-2.5 top-3 pointer-events-none text-[#a4dd87]" /></div>}
    </div>
  );
  if (upgrade && step === 'SELECT' && ready) return isOpen && <>
    <ModpackDetailModal modpack={pack} isOpen selectedVersion={version} upgradeChoices={versions} onUpgrade={setUpgradeSelection} onClose={handleClose}/>
    {upgradeSelection && <WorkspaceDialog compact title="确认升级整合包？" onClose={() => setUpgradeSelection(null)} footer={<>
      <button className="ui-btn" onClick={() => setUpgradeSelection(null)}>取消</button>
      <button className="ui-btn mc-btn-green" onClick={() => { setVersion(upgradeSelection); void startRemoteAnalysis(upgradeSelection); setUpgradeSelection(null); }}>继续</button>
    </>}><p>将尝试为 {upgrade.pack.name}（{versionName(upgradeSelection)}）建立新实例，原实例和存档保持不变。</p></WorkspaceDialog>}
  </>;
  return (
    <div style={isOpen ? undefined : { display: 'none' }} role="dialog" aria-modal="true" aria-label="新建服务端" className="fixed inset-0 z-50 bg-[#1b2019] text-[#e8ece1] flex flex-col w-full h-[100dvh] overflow-hidden" data-testid="installer-wizard">
      <header className="mc-dialog-header">
        <div className="w-full max-w-[1600px] mx-auto flex items-center justify-between gap-4">
          <div className="flex items-center gap-3"><Box size={22} className="text-[#80bf62]" /><h2 className="mc-dialog-title">新建服务端</h2></div>
          <div className="flex items-center gap-1.5">
            {canMinimize ? <TaskMinimizeButton label="最小化安装向导" onClick={handleMinimize} /> :
              <button type="button" aria-label={installId ? '关闭安装向导' : '取消并关闭安装向导'} onClick={handleClose} className="ui-btn ui-btn-icon"><X size={18} /></button>}
          </div>
        </div>
      </header>

      <main className="mc-dialog-body-no-padding mc-scrollbar flex flex-col">
        <nav aria-label="安装步骤" className="w-full shrink-0 border-b border-[#293125] px-4 sm:px-8">
          <ol className="max-w-[1600px] mx-auto py-2 flex items-center gap-3 sm:gap-6 text-xs sm:text-sm">
            {stepItems.map((item, index) => <li key={item.id} aria-current={step === item.id ? 'step' : undefined} className={`flex items-center gap-2 ${step === item.id ? 'text-[#a4dd87]' : 'text-[#7e8977]'}`}><span className={`w-6 h-6 border grid place-items-center text-xs ${step === item.id ? 'border-[#598044] bg-[#2b4020]' : 'border-[#3a4434]'}`}>{stepIndex > index ? <Check size={13} /> : index + 1}</span><span className={step === item.id ? '' : 'hidden sm:inline'}>{item.label}</span></li>)}
          </ol>
        </nav>
        <div className={`w-full max-w-[1600px] mx-auto px-4 sm:px-8 py-5 sm:py-7 ${step === 'SELECT' && isPack ? 'flex-1 min-h-0 flex flex-col' : ''}`}>
          {upgrade && <section className="mc-card p-5 max-w-5xl w-full mx-auto mb-5 space-y-4" aria-label="整合包升级">
            <h3 className="text-xl font-bold">升级 {upgrade.pack.name}</h3>
            {step === 'SELECT' && <>{versionSelector}
              {version && <p className="text-sm text-[#a4dd87]">{[chosenMc && `Minecraft ${chosenMc}`, chosenLoader].filter(Boolean).join(' · ')}</p>}
            </>}
          </section>}
          {step === 'TYPE' && <section className="max-w-5xl mx-auto py-4 sm:py-10 space-y-6">
            <div><h3 className="text-xl font-bold">从哪里开始？</h3><p className="text-sm text-[#8e9988] mt-2">浏览社区整合包、导入本地文件，或选择原版与模组服务端。</p></div>
            <button type="button" onClick={() => { setMode('remote'); setStep('SELECT'); }} className="w-full text-left bg-[#242f1f] border-2 border-[#455c36] hover:border-[#80bf62] p-6 sm:p-8 flex items-center gap-5 group">
              <div className="p-4 bg-[#182114] border-2 border-black"><Package size={34} className="text-[#a4dd87]" /></div><div className="flex-1"><h4 className="text-lg font-bold text-[#e5c158]">社区整合包</h4><p className="text-sm text-[#a3af9b] mt-2">从 CurseForge、Modrinth 浏览并选择整合包与版本</p></div><ArrowRight size={22} className="text-[#80bf62]" />
            </button>
            <button type="button" onClick={() => fileInputRef.current?.click()} className="w-full text-left bg-[#1f2620] border-2 border-[#3d4a38] hover:border-[#80bf62] p-6 sm:p-8 flex items-center gap-5 group">
              <div className="p-4 bg-[#161b14] border-2 border-black"><FolderUp size={34} className="text-[#a4dd87]" /></div><div className="flex-1"><h4 className="text-lg font-bold text-[#e5c158]">本地文件导入</h4><p className="text-sm text-[#a3af9b] mt-2">上传 CurseForge <code>.zip</code> 或 Modrinth <code>.mrpack</code></p></div><ArrowRight size={22} className="text-[#80bf62]" />
            </button>
            <div className="grid sm:grid-cols-2 lg:grid-cols-4 gap-3">{(['vanilla', 'neoforge', 'forge', 'fabric'] as InstallTargetType[]).map(type => <button key={type} type="button" onClick={() => { setMode('base'); setTarget(type); setBaseArtifact({ mcVersion: '', loaderVersion: '' }); setStep('SELECT'); }} className="text-left p-5 bg-[#20261c] border-2 border-black hover:border-[#597346]"><Layers size={23} className="text-[#8eab7b] mb-3" /><h4 className="font-bold">{type === 'vanilla' ? '官方原版' : type === 'neoforge' ? 'NeoForge' : type === 'forge' ? 'Forge' : 'Fabric'}</h4><p className="text-xs text-[#8e9988] mt-2">{type === 'vanilla' ? '纯净 Minecraft 服务端' : '自行选择游戏与加载器版本'}</p></button>)}</div>
            <input ref={fileInputRef} type="file" accept=".zip,.mrpack" className="hidden" aria-hidden="true" tabIndex={-1} onChange={(event) => { const file = event.currentTarget.files?.[0]; event.currentTarget.value = ''; if (file) void handleFileSelected(file); }} />
          </section>}

          {step === 'SELECT' && !upgrade && (isPack ? <ModpackPicker selectedModpack={pack || undefined} selectedVersion={version} onSelect={selectPack} /> : <BaseLoaderPicker targetType={target} mcVersion={baseArtifact.mcVersion} loaderVersion={baseArtifact.loaderVersion} refreshToken={pickerRefreshToken} onChange={({ mcVersion, loaderVersion }) => { setStaleSelectionNotice(null); setBaseArtifact({ mcVersion, loaderVersion: loaderVersion || '' }); }} />)}

          {trackingId && tracking.notice && (
            <div className={`max-w-4xl mx-auto mb-4 border-2 px-4 py-3 text-xs flex flex-wrap items-center justify-between gap-3 ${tracking.missing ? 'border-[#6b5620] bg-[#2a2312] text-[#f0d27a]' : 'border-[#394534] bg-[#1a2018] text-[#cdd7c6]'}`}>
              <p role="status" className="flex-1 min-w-0 leading-relaxed">{tracking.notice}</p>
              <button type="button" className="ui-btn ui-btn-sm shrink-0" disabled={tracking.checking} onClick={tracking.retry}>
                <RefreshCw size={13} className={tracking.checking ? 'animate-spin' : ''} />
                <span>重新读取任务状态</span>
              </button>
            </div>
          )}
          {step === 'ANALYZE' && <ImportJobPanel
            title="整合包分析"
            snapshot={importSnapshot}
            uploadProgress={uploadProgress}
            error={analysisError || null}
            busyLabel={uploadProgress ? '正在上传整合包…' : starting && !importId ? '正在启动后端分析…' : '正在解包并识别整合包…'}
            onCancel={cancelAnalysis}
            cancelLabel={mode === 'remote' ? '取消分析' : '取消导入'}
            onRetry={retryAnalysis}
            retryLabel={mode === 'remote' ? '重新分析' : '重新选择文件'}
          />}

          {step === 'CONFIRM' && staleSelectionNotice && (
            <div className="max-w-3xl mx-auto mb-4 border-2 border-[#6b5620] bg-[#2a2312] px-4 py-3 text-xs font-mono-code text-[#f0d27a] flex flex-wrap items-center justify-between gap-3">
              <span>版本目录已更新：{staleSelectionNotice}</span>
              <button
                type="button"
                className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                onClick={() => {
                  setStaleSelectionNotice(null);
                  setSubmitError(null);
                  setBaseArtifact((prev) => ({ mcVersion: prev.mcVersion, loaderVersion: '' }));
                  setPickerRefreshToken((n) => n + 1);
                  setStep('SELECT');
                }}
              >
                返回并刷新版本列表
              </button>
            </div>
          )}
          {step === 'CONFIRM' && <InstallConfirmation
            key={importId ?? 'base'}
            importId={importId}
            sourceInstanceId={upgrade?.sourceId}
            result={mode === 'base' ? null : importSnapshot?.result ?? null}
            pack={isPack ? pack : null}
            onOpenDetail={() => setDetailOpen(true)}
            baseInfo={mode === 'base' ? { name: selectedName || '', mcVersion: chosenMc, loader: chosenLoader, suggestedId: baseSuggestedId } : null}
            submitting={submitting}
            submitError={submitError}
            onSubmit={submitInstall}
          />}

          {step === 'INSTALL' && <div className="space-y-5">
            {!tracking.missing && <ImportJobPanel
              title="实例安装"
              snapshot={installSnapshot}
              error={installError || null}
              busyLabel="正在下载依赖并部署实例…"
            />}
            {completedInstance && (
              <div className="max-w-4xl mx-auto border-2 border-[#3f632d] bg-[#1d2918] p-5 sm:p-6 flex flex-wrap items-center justify-between gap-4" data-testid="install-success">
                <div><h4 className="font-bold text-[#c8edb6]">实例创建成功</h4><p className="text-xs text-[#9bb78d] mt-1">{completedInstance.name}（{completedInstance.id}）</p></div>
                <button type="button" onClick={handleClose} className="ui-btn mc-btn mc-btn-green"><Check size={14} />完成</button>
              </div>
            )}
          </div>}
        </div>
      </main>

      <footer className="mc-dialog-footer">
        <div className="w-full max-w-[1600px] mx-auto flex flex-wrap items-center justify-end gap-3 sm:gap-5">
          {((step === 'SELECT' && !upgrade) || step === 'CONFIRM') && <button type="button" onClick={goBack} disabled={submitting} className="ui-btn"><ArrowLeft size={15} /><span>上一步</span></button>}
          {!upgrade && isPack && pack && step === 'SELECT' ? <div className="flex items-center gap-3 flex-1 min-w-0 basis-full sm:basis-auto order-first">
            <button type="button" title="查看已选整合包详情" aria-label={`查看 ${pack.name} 详情`} onClick={() => setDetailOpen(true)} className="flex items-center gap-3 text-left min-w-0 group">
              {packIcon('w-11 h-11')}<span className="min-w-0"><span className="block text-[10px] text-[#8e9988]">已选整合包 · {sourceLabel(pack.provider)}</span><strong className="block text-xs sm:text-sm text-[#dce8d2] group-hover:text-[#a4dd87] truncate max-w-[180px] lg:max-w-[320px]">{pack.name}</strong></span>
            </button>
            {versionSelector}
          </div> : <div className="order-first flex-1 text-xs text-[#8e9988]">{step === 'SELECT' && !isPack ? '请选择服务端版本' : step === 'ANALYZE' ? '正在分析…' : step === 'INSTALL' && backgroundOnly ? '正在安装…' : ''}</div>}
          {versionsError && isPack && step === 'SELECT' && <span role="alert" className="order-first text-xs text-[#ff9e88]">{versionsError}</span>}
          <div className="flex max-w-full flex-wrap items-center justify-end gap-3">
            {!backgroundOnly && <button type="button" onClick={handleClose} disabled={submitting} className={`ui-btn ${!installId && step !== 'TYPE' ? 'ui-btn-danger' : ''}`}>{installId ? '关闭' : '取消'}</button>}
            {step === 'SELECT' && isPack && !upgrade && (
              <button
                type="button"
                disabled={!ready || starting}
                title={
                  starting
                    ? '正在启动整合包分析'
                    : !pack
                      ? '请先选择整合包'
                      : loadingVersions
                        ? '正在获取版本列表'
                        : versionsError
                          ? versionsError
                          : !version
                            ? '请先选择整合包版本'
                            : '开始分析所选整合包'
                }
                onClick={() => void startRemoteAnalysis()}
                className="ui-btn mc-btn mc-btn-green"
              >
                <span>{starting ? '正在启动…' : '下一步：分析整合包'}</span><ArrowRight size={14} />
              </button>
            )}
            {step === 'SELECT' && mode === 'base' && (
              <button
                type="button"
                disabled={!ready}
                title={
                  !baseArtifact.mcVersion
                    ? '请先选择 Minecraft 版本'
                    : target !== 'vanilla' && !baseArtifact.loaderVersion
                      ? '请先选择加载器版本'
                      : '前往信息确认'
                }
                onClick={() => setStep('CONFIRM')}
                className="ui-btn mc-btn mc-btn-green"
              >
                <span>下一步：信息确认</span><ArrowRight size={14} />
              </button>
            )}
          </div>
        </div>
      </footer>
      <ModpackDetailModal modpack={pack} selectedVersion={version} isOpen={isOpen && detailOpen} onClose={() => setDetailOpen(false)} onSelectAndInstall={upgrade ? undefined : (nextPack, nextVersion) => { selectPack(nextPack, nextVersion); setDetailOpen(false); }} />
    </div>
  );
};
