import './workspace-shell.css';
import { PlusSquare } from 'lucide-react';
import { InstanceHeaderInfo } from './components/layout/InstanceHeaderInfo';
import { isActivePhase, normalizePhase } from './components/tasks/taskStatus';
import { useState, useEffect, useCallback, useRef, lazy, Suspense } from 'react';
import {
  Archive,
  Info,
  History,
  Clock3,
  Home,
  ListChecks,
  Package,
  Earth,
  Folder,
  Settings,
  LogOut,
  Terminal,
  MessageSquare,
} from 'lucide-react';

import type { ModpackItem } from './types/installer';
import { InstanceSelector, type InstanceSelectItem } from './components/layout/InstanceSelector';
import { HomePanel, type ServerState } from './components/workspace/HomePanel';
import { fetchOperationActivity, type ActivitySummary } from './components/workspace/operationsTypes';
import type { InstancePendingRequests } from './components/workspace/additions/useAdditionBatch';
import type { LeaveGuard } from './components/workspace/files/FileManager';
import { DialogVisibility, WorkspaceDialog } from './components/workspace/WorkspaceDialog';
import { TaskDrawer, type InstallerSession } from './components/tasks/TaskDrawer';
import { useTaskStream } from './components/tasks/useTaskStream';
import type { PackUpgrade } from './components/installer/PackUpgrade';

const SystemAdminPage = lazy(() => import('./components/admin/SystemAdminPage').then(module => ({ default: module.SystemAdminPage })));
const ModCatalogDialog = lazy(() => import('./components/catalog/ModCatalogDialog').then(module => ({ default: module.ModCatalogDialog })));
const ModpackDetailModal = lazy(() => import('./components/installer/ModpackDetailModal').then(module => ({ default: module.ModpackDetailModal })));
const ModpackInstallerModal = lazy(() => import('./components/installer/ModpackInstallerModal').then(module => ({ default: module.ModpackInstallerModal })));
const ConsolePanel = lazy(() => import('./components/workspace/ConsolePanel').then(module => ({ default: module.ConsolePanel })));
const GameMessagesPanel = lazy(() => import('./components/workspace/GameMessagesPanel').then(module => ({ default: module.GameMessagesPanel })));
const EventsPanel = lazy(() => import('./components/workspace/EventsPanel').then(module => ({ default: module.EventsPanel })));
const ServiceConfigPanel = lazy(() => import('./components/workspace/ServiceConfigPanel').then(module => ({ default: module.ServiceConfigPanel })));
const WorldPanel = lazy(() => import('./components/workspace/world/WorldPanel'));
const ModsPanel = lazy(() => import('./components/workspace/ModsPanel').then(module => ({ default: module.ModsPanel })));
const JvmParametersPanel = lazy(() => import('./components/workspace/JvmParametersPanel').then(module => ({ default: module.JvmParametersPanel })));
const BackupPanel = lazy(() => import('./components/workspace/backups/BackupPanel'));
const RestartSettingsPanel = lazy(() => import('./components/workspace/RestartSettingsPanel'));
const FileManager = lazy(() => import('./components/workspace/files/FileManager').then(module => ({ default: module.FileManager })));
const TOAST_DURATION_MS = 3000;
const INSTANCE_SELECTION_KEY = 'mcs.selectedInstanceId';

const WORKSPACE_TABS = [
  { id: 'home', label: '首页', icon: Home },
  { id: 'console', label: '控制台', icon: Terminal },
  { id: 'game-messages', label: '游戏消息', icon: MessageSquare },
  { id: 'service-config', label: '服务配置', icon: Settings },
  { id: 'jvm', label: '启动参数', icon: ListChecks },
  { id: 'world', label: '世界管理', icon: Earth },
  { id: 'mods', label: '模组管理', icon: Package },
  { id: 'backups', label: '备份管理', icon: Archive },
  { id: 'restart-settings', label: '定时重启', icon: Clock3 },
  { id: 'files', label: '实例文件', icon: Folder },
  { id: 'events', label: '操作与事件', icon: History },
] as const;
type WorkspaceTab = (typeof WORKSPACE_TABS)[number]['id'];

/**
 * Instance row as stored in App state. Extends the shared select item with the
 * backend's top-level `last_error`, which is shown when an instance has crashed.
 */
type InstanceWithError = InstanceSelectItem & { last_error?: string | null };

const SERVER_STATES: readonly ServerState[] = ['RUNNING', 'STOPPED', 'STARTING', 'STOPPING', 'CRASHED'];

import type { TerrainTarget } from './components/workspace/world/TerrainAction';
/** Normalizes the upper-case backend state string to the UI `ServerState`. */
function toServerState(state: string | null | undefined): ServerState {
  const upper = (state ?? '').toUpperCase();
  return (SERVER_STATES as readonly string[]).includes(upper) ? (upper as ServerState) : 'STOPPED';
}

export default function App({ onSignedOut }: { onSignedOut: () => void }) {
  const [showAdmin, setShowAdmin] = useState(false);
  const [showCommunityCatalog, setShowCommunityCatalog] = useState(false);
  const [loggingOut, setLoggingOut] = useState(false);
  const fileLeaveGuard = useRef<LeaveGuard | null>(null);
  const missingInstancePrompted = useRef<string | null>(null);
  const registerFileGuard = useCallback((guard: LeaveGuard | null) => { fileLeaveGuard.current = guard; }, []);
  const leaveFiles = (next: () => void) => { if (fileLeaveGuard.current) fileLeaveGuard.current(next); else next(); };
  const [activeTab, setActiveTab] = useState<WorkspaceTab>(() => {
    try {
      const tab = sessionStorage.getItem('mcs.workspace.taskTab');
      if (tab === 'mods' || tab === 'backups') return tab;
      return sessionStorage.getItem('mcs.workspace.backups') === '1' ? 'backups' : 'home';
    } catch { return 'home'; }
  });
  useEffect(() => {
    try {
      sessionStorage.removeItem('mcs.workspace.backups');
      if (activeTab === 'backups' || activeTab === 'mods') sessionStorage.setItem('mcs.workspace.taskTab', activeTab);
      else sessionStorage.removeItem('mcs.workspace.taskTab');
    } catch { /* restricted browser storage */ }
  }, [activeTab]);
  const [instanceList, setInstanceList] = useState<InstanceWithError[]>([]);
  const [selectedInstanceId, setSelectedInstanceId] = useState<string>('');
  // A minimized additions wizard can still own browser File objects and an upload queue.
  const [mountedModsInstance, setMountedModsInstance] = useState('');
  const [terrainTrip, setTerrainTrip] = useState<{ instanceId: string; dimension: string; target?: TerrainTarget } | null>(null);
  const worldDimension = useRef<{ instanceId: string; id: string } | null>(null);
  useEffect(() => {
    if (activeTab !== 'mods' || terrainTrip?.instanceId !== selectedInstanceId) setTerrainTrip(null);
  }, [activeTab, selectedInstanceId, terrainTrip]);
  const keepModsMounted = useCallback((keep: boolean) => {
    setMountedModsInstance(id => keep ? selectedInstanceId : id === selectedInstanceId ? '' : id);
  }, [selectedInstanceId]);
  const [serverState, setServerState] = useState<ServerState>('STOPPED');
  const [wizardGeneration, setWizardGeneration] = useState(0);
  const [upgrade, setUpgrade] = useState<PackUpgrade | null>(null);
  const [installerVisibility, setInstallerVisibility] = useState<'unopened' | 'open' | 'hidden'>('unopened');
  const [installerSession, setInstallerSession] = useState<InstallerSession | null>(null);
  // Default collapsed: the drawer is opened on demand from the header 任务 button.
  const [isTaskDrawerOpen, setIsTaskDrawerOpen] = useState(false);
  const [detailModpack, setDetailModpack] = useState<(ModpackItem & { raw_id: string }) | null>(null);
  // Log id to focus in the 日志 tab when jumping from an event (e.g. a crash).
  const [focusedLogId, setFocusedLogId] = useState<string | null>(null);
  const handleLogFocusHandled = useCallback(() => setFocusedLogId(null), []);
  const [focusedOperationId, setFocusedOperationId] = useState<string | null>(null);
  const handleOperationFocusHandled = useCallback(() => setFocusedOperationId(null), []);
  const [activityNonce, setActivityNonce] = useState(0);
  const [instanceActivity, setInstanceActivity] = useState<ActivitySummary | null>(null);
  const [globalActivity, setGlobalActivity] = useState<ActivitySummary | null>(null);
  // Guards for the live instance poll. `refreshSeqRef` is a monotonically
  // increasing request id so a slow response can never overwrite a newer one;
  // `selectedInstanceIdRef` mirrors the current selection so an in-flight
  // response can be dropped if the user switched instances meanwhile.
  const refreshSeqRef = useRef(0);
  const iconRevisions = useRef(new Map<string, number>());
  const selectedInstanceIdRef = useRef(selectedInstanceId);
  useEffect(() => {
    selectedInstanceIdRef.current = selectedInstanceId;
    if (selectedInstanceId) {
      try { localStorage.setItem(INSTANCE_SELECTION_KEY, selectedInstanceId); } catch { /* Storage may be disabled. */ }
    }
  }, [selectedInstanceId]);

  // Live background-task feed (WebSocket with polling fallback).
  const { tasks, mode: taskMode } = useTaskStream();
  const activeTaskCount = tasks.filter(task => isActivePhase(normalizePhase(task.status))).length + (installerSession?.active ? 1 : 0);

  // 模态弹窗状态
  const [dialogInfo, setDialogInfo] = useState<{ open: boolean; title: string; desc: string; confirmLabel?: string; onConfirm?: () => void } | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const [pendingLocksByInstance, setPendingLocksByInstance] = useState<Record<string, InstancePendingRequests>>({});

  const showToastMsg = (msg: string) => {
    setToast(msg);
    setTimeout(() => setToast(null), TOAST_DURATION_MS);
  };

  // Applies an authoritative server list, preserving the current selection when
  // it still exists and otherwise falling back to the first instance / empty.
  const applyInstanceList = useCallback((list: InstanceWithError[]) => {
    // Preserve the whole old context when a background poll loses the edited
    // instance. Updating only selectedId would still unmount the editor.
    const apply = () => {
      missingInstancePrompted.current = null;
      setInstanceList(list);
      let remembered: string | null = null;
      if (!selectedInstanceIdRef.current) {
        try { remembered = localStorage.getItem(INSTANCE_SELECTION_KEY); } catch { /* Use the default selection. */ }
      }
      setSelectedInstanceId((current) => {
        if (current && list.some((i) => i.id === current)) return current;
        if (!current && remembered && list.some((i) => i.id === remembered)) return remembered;
        return list.length > 0 ? list[0].id : '';
      });
    };
    const current = selectedInstanceIdRef.current;
    if (current && !list.some(instance => instance.id === current) && fileLeaveGuard.current) {
      // 留在此处 must leave time to copy the draft, not reopen every 3 seconds.
      if (missingInstancePrompted.current === current) return;
      if (fileLeaveGuard.current(apply)) missingInstancePrompted.current = current;
    } else apply();
  }, []);

  // 1. 拉取后端真实实例列表 (/api/instances)。轮询、手动刷新与删除后刷新共用。
  //    `force` skips the selection-changed guard (used right after a delete).
  const refreshInstances = useCallback(
    async (options?: { force?: boolean }) => {
      const seq = ++refreshSeqRef.current;
      const selectionAtRequest = selectedInstanceIdRef.current;
      try {
        const res = await fetch('/api/instances', { credentials: 'include' });
        if (res.status === 401 && seq === refreshSeqRef.current) { onSignedOut(); return; }
        if (!res.ok) return;
        const data = await res.json();
        const list: InstanceWithError[] = (Array.isArray(data) ? data : []).map((item: any) => {
          const meta = item?.metadata ?? item ?? {};
          const revision = iconRevisions.current.get(meta.id);
          const iconUrl = item?.icon_url && revision ? `${item.icon_url}?v=${revision}` : item?.icon_url ?? null;
          return {
            id: String(meta.id ?? ''),
            name: String(meta.name ?? meta.id ?? ''),
            loader: meta.loader ? String(meta.loader) : 'vanilla',
            loader_version: meta.loader_version ?? null,
            mc_version: String(meta.mc_version ?? ''),
            state: String(meta.state ?? 'stopped').toUpperCase(),
            pid: meta.pid ?? null,
            syncing_mod_info: item?.syncing_mod_info === true,
            recovery_required: item?.recovery_required === true,
            icon_url: iconUrl,
            modpack_info: item?.icon_url && item.icon_url === meta.modpack_info?.icon_url
              ? { ...meta.modpack_info, icon_url: iconUrl } : meta.modpack_info ?? null,
            last_error:
              typeof item?.last_error === 'string'
                ? item.last_error
                : typeof meta.last_error === 'string'
                  ? meta.last_error
                  : null,
          };
        });
        // Drop a response a newer request has already superseded.
        if (seq !== refreshSeqRef.current) return;
        // Drop a response if the user switched instances while it was in flight,
        // so stale data can never clobber the newly selected instance.
        if (!options?.force && selectedInstanceIdRef.current !== selectionAtRequest) return;
        applyInstanceList(list);
      } catch (e) {
        console.warn('Failed to load instances from backend:', e);
      }
    },
    [applyInstanceList, onSignedOut],
  );

  // Live refresh: poll /api/instances every ~3s while the workspace is visible,
  // pause while the tab is hidden, and refresh immediately on visibilitychange
  // (tab becomes visible) and window focus. The interval is cleared on unmount.
  useEffect(() => {
    void refreshInstances();

    let timer: ReturnType<typeof setInterval> | null = null;
    const startTimer = () => {
      if (timer !== null) return;
      timer = setInterval(() => {
        if (!document.hidden) void refreshInstances();
      }, 3000);
    };
    const stopTimer = () => {
      if (timer !== null) {
        clearInterval(timer);
        timer = null;
      }
    };

    if (!document.hidden) startTimer();

    const handleVisibility = () => {
      if (document.hidden) {
        stopTimer();
      } else {
        void refreshInstances();
        startTimer();
      }
    };
    const handleFocus = () => {
      if (!document.hidden) void refreshInstances();
    };

    document.addEventListener('visibilitychange', handleVisibility);
    window.addEventListener('focus', handleFocus);

    return () => {
      ++refreshSeqRef.current; // Ignore late poll responses after logout.
      stopTimer();
      document.removeEventListener('visibilitychange', handleVisibility);
      window.removeEventListener('focus', handleFocus);
    };
  }, [refreshInstances]);

  // Poll authoritative operation activity counts (excluding `run`) for global & current instance.
  useEffect(() => {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;

    const loadActivity = async () => {
      try {
        const [globalAct, instAct] = await Promise.all([
          fetchOperationActivity(undefined, controller.signal).catch(() => null),
          selectedInstanceId
            ? fetchOperationActivity(selectedInstanceId, controller.signal).catch(() => null)
            : Promise.resolve(null),
        ]);
        if (controller.signal.aborted) return;
        if (globalAct) setGlobalActivity(globalAct);
        setInstanceActivity(instAct);
      } finally {
        if (!controller.signal.aborted) {
          timer = setTimeout(() => {
            if (!document.hidden) void loadActivity();
            else timer = setTimeout(() => void loadActivity(), 4000);
          }, 4000);
        }
      }
    };

    void loadActivity();
    return () => {
      controller.abort();
      if (timer) clearTimeout(timer);
    };
  }, [selectedInstanceId, serverState, activityNonce]);
  const currentInstance = instanceList.find((i) => i.id === selectedInstanceId) || null;

  // Keep the header state in sync with the selected instance.
  useEffect(() => {
    if (!currentInstance) {
      setServerState('STOPPED');
      return;
    }
    setServerState(toServerState(currentInstance.state));
  }, [currentInstance]);

  // 切换实例
  const handleSelectInstance = (id: string) => {
    if (id !== selectedInstanceId) leaveFiles(() => setSelectedInstanceId(id));
  };

  // Real start (assumes the backend state is `stopped`).
  const startInstance = async () => {
    if (!selectedInstanceId) return;
    setServerState('STARTING');
    showToastMsg('正在发送实例启动指令...');

    try {
      const res = await fetch(`/api/instances/${selectedInstanceId}/start`, {
        method: 'POST',
        headers: {
          Origin: window.location.origin,
          'X-MCS-Request': '1',
        },
        credentials: 'include',
      });
      if (res.ok) {
        showToastMsg('启动请求已受理，正在刷新实例状态。');
      } else {
        const err = await res.json().catch(() => ({}));
        showToastMsg(`启动失败: ${err.message || '预检或状态冲突'}`);
      }
    } catch (e: any) {
      showToastMsg(`启动结果尚未确认，请查看实例状态或日志：${e.message}`);
    }
    refreshInstances();
  };

  // Crashed path: explicitly acknowledge the crashed process, then start.
  // `recover` fails closed (409) when the old process is still live/unreaped.
  const recoverAndStartInstance = async () => {
    if (!selectedInstanceId) return;
    setServerState('STARTING');
    showToastMsg('正在确认崩溃进程已停止...');

    try {
      const recoverRes = await fetch(`/api/instances/${selectedInstanceId}/recover`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Origin: window.location.origin,
          'X-MCS-Request': '1',
        },
        credentials: 'include',
        body: JSON.stringify({ confirm_stopped: true }),
      });
      if (!recoverRes.ok) {
        const err = await recoverRes.json().catch(() => ({}));
        showToastMsg(`确认崩溃失败: ${err.message || '崩溃进程可能仍在运行，无法确认已停止'}`);
        refreshInstances();
        return;
      }
    } catch (e: any) {
      showToastMsg(`恢复结果尚未确认，请查看实例状态后重试：${e.message}`);
      refreshInstances();
      return;
    }

    // Recovery succeeded (backend state is now `stopped`): proceed to start.
    await startInstance();
  };

  // Entry point for every start control. A CRASHED instance must be explicitly
  // acknowledged first, so route it through a confirmation dialog rather than
  // silently starting (which the backend would reject with 409 anyway).
  const handleStartServer = () => {
    if (!selectedInstanceId) return;
    if (serverState === 'CRASHED') {
      setDialogInfo({
        open: true,
        title: '确认崩溃并重启？',
        desc: '将先确认崩溃进程已停止，再重新启动实例。若进程仍在运行，将拒绝重启。',
        onConfirm: () => {
          void recoverAndStartInstance();
        },
      });
      return;
    }
    void startInstance();
  };

  // After a successful delete, clear the selection if the deleted instance was
  // selected, then refresh the authoritative list (picking another instance or
  // the empty state). `force` bypasses the selection-changed guard because we
  // intentionally changed the selection ourselves.
  const handleInstanceDeleted = useCallback(
    (id: string) => {
      setSelectedInstanceId((current) => (current === id ? '' : current));
      void refreshInstances({ force: true });
    },
    [refreshInstances],
  );

  const logout = async () => {
    setLoggingOut(true);
    try {
      const response = await fetch('/api/auth/logout', {
        method: 'POST', credentials: 'same-origin', headers: { 'X-MCS-Request': '1' },
      });
      if (!response.ok && response.status !== 401) throw new Error();
      onSignedOut();
    } catch {
      showToastMsg('退出失败，请检查连接后重试。');
      setLoggingOut(false);
    }
  };

  const requestLogout = () => setDialogInfo({
    open: true, title: '退出登录', desc: '确定退出当前账号并返回登录页吗？', confirmLabel: '确认退出',
    onConfirm: () => leaveFiles(logout),
  });
  const openPackUpgrade = (request: PackUpgrade) => {
    if (installerSession?.active) return false;
    setWizardGeneration(n => n + 1);
    setUpgrade(request);
    setInstallerVisibility('open');
    return true;
  };

  return (
    <div className="workspace-shell h-screen overflow-hidden bg-[#121411] text-[#e8ece1] flex flex-col">
      {showAdmin && (
        <Suspense fallback={<p role="status" className="p-4">加载系统管理…</p>}>
          <SystemAdminPage onBack={() => setShowAdmin(false)} />
        </Suspense>
      )}
      {/* Keep workspace jobs and minimized transfers mounted while visiting system settings. */}
      <DialogVisibility visible={!showAdmin}>
      <div className={showAdmin ? 'hidden' : 'contents'}>
      {/* 顶部主导航栏 (Top Bar) */}
      <header className="workspace-header">
        <div className="workspace-header-context">
          <InstanceSelector
            instances={instanceList}
            selectedId={selectedInstanceId}
            onSelect={handleSelectInstance}
            globalActivity={globalActivity}
          />
          {currentInstance && <InstanceHeaderInfo key={currentInstance.id} instance={currentInstance} onUpgrade={openPackUpgrade} onOpenDetail={setDetailModpack} />}
        </div>
        <div className="workspace-header-actions">
          <button
            type="button"
            onClick={() => setIsTaskDrawerOpen(v => !v)}
            className="ui-btn"
            aria-expanded={isTaskDrawerOpen}
            aria-controls="task-drawer"
            title="切换任务面板"
          >
            <ListChecks size={16} /><span className="workspace-action-label">任务</span>
            {activeTaskCount > 0 && <span className="workspace-task-count" aria-label={`${activeTaskCount} 个进行中的任务`}>{activeTaskCount}</span>}
          </button>
          <button type="button" onClick={requestLogout} disabled={loggingOut} className="ui-btn" aria-label="退出登录" title="退出登录">
            <LogOut size={16} /><span className="workspace-action-label">退出登录</span>
          </button>
          <button type="button" onClick={() => leaveFiles(() => setShowAdmin(true))} className="ui-btn" aria-label="系统管理" title="系统管理">
            <Settings size={16} /><span className="workspace-action-label">系统管理</span>
          </button>
          <button type="button" onClick={() => setShowCommunityCatalog(true)} className="ui-btn" title="浏览三方平台模组" aria-label="浏览三方平台模组">
            <Package size={16} /><span className="workspace-action-label">浏览三方平台模组</span>
          </button>
          <button type="button" onClick={() => setInstallerVisibility('open')} title="新建实例" className="ui-btn mc-btn mc-btn-green">
            <PlusSquare size={16} />新建实例
          </button>
        </div>
      </header>

      <div className="workspace-body flex-1 min-h-0 flex overflow-hidden">
        {currentInstance ? (

          <div className="flex-1 min-w-0 flex flex-col min-h-0">
            <nav aria-label="实例管理" className="workspace-tabs bg-[#1b1e19] px-4 border-b-2 border-black flex gap-1 overflow-x-auto mc-scrollbar shrink-0">
              {WORKSPACE_TABS.map((tab) => {
                const Icon = tab.icon;
                const isActive = activeTab === tab.id;
                const eventBadgeCount =
                  tab.id === 'events' && instanceActivity
                    ? instanceActivity.blocked + instanceActivity.running + instanceActivity.cleanup_pending
                    : 0;
                return (
                  <button
                    key={tab.id}
                    type="button"
                    aria-current={isActive ? 'page' : undefined}
                    onClick={() => { if (tab.id !== activeTab) leaveFiles(() => setActiveTab(tab.id)); }}
                    className={`px-4 py-2.5 text-xs font-mono-code flex items-center gap-2 border-b-2 transition-all cursor-pointer whitespace-nowrap ${
                      isActive
                        ? 'border-[#55ff55] bg-[#242823] text-white font-bold'
                        : 'border-transparent text-[#8e9988] hover:text-[#d3d9ce] hover:bg-[#20241e]'
                    }`}
                  >
                    <Icon size={14} className={isActive ? 'text-[#e5c158]' : 'text-[#7d8679]'} />
                    <span>{tab.label}</span>
                    {eventBadgeCount > 0 && (
                      <span
                        className={`px-1.5 py-0.2 text-[9px] font-pixel border border-black ${
                          instanceActivity && instanceActivity.blocked > 0
                            ? 'bg-[#e5c158] text-[#121411]'
                            : 'bg-[#447a32] text-white'
                        }`}
                      >
                        {eventBadgeCount}
                      </span>
                    )}
                  </button>
                );
              })}
            </nav>

            <div className="flex-1 min-h-0 flex overflow-hidden">
              <main
                className={`flex-1 min-w-0 mc-scrollbar ${
                  (activeTab === 'files' || activeTab === 'world')
                    ? 'flex flex-col min-h-0 overflow-hidden p-0'
                    : (activeTab === 'console' || activeTab === 'game-messages') ? 'flex flex-col min-h-0 overflow-hidden p-4' : 'overflow-y-auto p-4'
                }`}
              >
                <div
                  className={`w-full mx-auto flex flex-col ${
                    (activeTab === 'files' || activeTab === 'world')
                      ? 'flex-1 min-h-0 max-w-none h-full'
                      : `gap-4 max-w-6xl ${(activeTab === 'console' || activeTab === 'game-messages') ? 'flex-1 min-h-0' : ''}`
                  }`}
                >
                  {(activeTab === 'mods' || mountedModsInstance === currentInstance.id) && (
                    <div hidden={activeTab !== 'mods'}>
                      <DialogVisibility visible={activeTab === 'mods'}>
                        <Suspense fallback={<p role="status">加载模组管理…</p>}>
                          <ModsPanel key={currentInstance.id} instanceId={currentInstance.id}
                            terrainTrip={activeTab === 'mods' && terrainTrip?.instanceId === currentInstance.id ? terrainTrip : undefined}
                            onBackToWorld={() => { setTerrainTrip(null); setActiveTab('world'); }}
                            onKeepMountedChange={keepModsMounted} serverState={serverState}
                            recoveryNeeded={currentInstance.recovery_required === true}
                            externalPendingLocks={pendingLocksByInstance[currentInstance.id]}
                            onExternalPendingLocksChange={locks => setPendingLocksByInstance(prev => ({
                              ...prev, [currentInstance.id]: { ...locks, instanceId: currentInstance.id },
                            }))} />
                        </Suspense>
                      </DialogVisibility>
                    </div>
                  )}
                  <Suspense fallback={<p role="status" className="text-sm text-[#8e9988]">加载工作区…</p>}>
                    {activeTab === 'home' && (
                      <HomePanel
                        instance={currentInstance}
                        serverState={serverState}
                        onStart={handleStartServer}
                        onLifecycleAccepted={() => { void refreshInstances(); setActivityNonce(v => v + 1); }}
                        onOpenLogs={() => { setFocusedLogId(null); setFocusedOperationId(null); setActiveTab('events'); }}
                        onBasicInfoSaved={(iconChanged) => {
                          if (iconChanged) iconRevisions.current.set(currentInstance.id, Date.now());
                          void refreshInstances();
                        }}
                        onManageMods={() => setActiveTab('mods')}
                        showToast={showToastMsg}
                        onInstanceDeleted={handleInstanceDeleted}
                        activity={instanceActivity}
                        activityNonce={activityNonce}
                        onOpenOperations={() => { setFocusedLogId(null); setFocusedOperationId(null); setActiveTab('events'); }}
                        onOpenOperation={(opId) => {
                          setFocusedLogId(null);
                          setFocusedOperationId(opId);
                          setActiveTab('events');
                        }}
                      />
                    )}
                    {activeTab === 'jvm' && <JvmParametersPanel key={currentInstance.id} instanceId={currentInstance.id} serverState={serverState} onSaved={() => { void refreshInstances(); }} />}

                    {activeTab === 'events' && (
                      <EventsPanel
                        instanceId={currentInstance.id}
                        serverState={serverState}
                        mcVersion={currentInstance.mc_version}
                        loader={currentInstance.loader}
                        focusedLogId={focusedLogId}
                        onLogFocusHandled={handleLogFocusHandled}
                        focusedOperationId={focusedOperationId}
                        onOperationFocusHandled={handleOperationFocusHandled}
                        onOperationsChanged={() => setActivityNonce((v) => v + 1)}
                        instancePendingLocks={pendingLocksByInstance[currentInstance.id]}
                        onPendingLocksChange={(locks) =>
                          setPendingLocksByInstance((prev) => ({
                            ...prev,
                            [currentInstance.id]: { ...locks, instanceId: currentInstance.id },
                          }))
                        }
                      />
                    )}

                    {activeTab === 'service-config' && (
                      <ServiceConfigPanel instanceId={currentInstance.id} serverState={serverState} />
                    )}

                    {activeTab === 'world' && (
                      <WorldPanel key={currentInstance.id} instanceId={currentInstance.id} version={currentInstance.mc_version} loader={currentInstance.loader}
                        instanceState={currentInstance.state} recoveryNeeded={currentInstance.recovery_required === true} onGuard={registerFileGuard}
                        initialDimension={worldDimension.current?.instanceId === currentInstance.id ? worldDimension.current.id : undefined}
                        resumeAddition={mountedModsInstance === currentInstance.id}
                        onManageMods={() => leaveFiles(() => setActiveTab('mods'))}
                        onTerrainOpen={(dimension, target) => leaveFiles(() => {
                          worldDimension.current = { instanceId: currentInstance.id, id: dimension };
                          setTerrainTrip({ instanceId: currentInstance.id, dimension, target }); setActiveTab('mods');
                        })} />
                    )}


                    {activeTab === 'backups' && <BackupPanel key={currentInstance.id} instanceId={currentInstance.id} origin={currentInstance.modpack_info} instances={instanceList} state={currentInstance.state} recoveryRequired={!!currentInstance.recovery_required} />}
                    {activeTab === 'restart-settings' && <RestartSettingsPanel key={currentInstance.id} instanceId={currentInstance.id} />}
                    {activeTab === 'files' && (
                      <FileManager key={currentInstance.id} instanceId={currentInstance.id} serverState={serverState} recoveryNeeded={currentInstance.recovery_required === true} onGuard={registerFileGuard} />
                    )}

                    {activeTab === 'console' && (
                      <ConsolePanel
                        instanceId={currentInstance.id}
                        instanceName={currentInstance.name}
                        serverState={serverState}
                        onOpenLog={(logId) => { setFocusedLogId(logId); setActiveTab('events'); }}
                        isActive={activeTab === 'console'}
                      />
                    )}
                    {activeTab === 'game-messages' && (
                      <GameMessagesPanel key={currentInstance.id} instanceId={currentInstance.id} serverState={serverState} />
                    )}
                  </Suspense>

                </div>
              </main>

            </div>
          </div>
        ) : (
        /* 未选择实例时的优雅空状态占位 */
        <div className="flex-1 flex flex-col items-center justify-center p-8 text-center space-y-4">
          <div className="w-16 h-16 bg-[#1f241d] border-2 border-black flex items-center justify-center text-[#55ff55] shadow-lg">
            ⛏
          </div>
          <div className="space-y-1">
            <h3 className="font-pixel text-sm text-[#e5c158]">尚未选中任何 Minecraft 实例</h3>
            <p className="text-xs text-[#8e9988] font-mono-code max-w-sm mx-auto leading-relaxed">
              选择已有实例或点击“新建实例”开始管理服务器。无需选择实例也可以浏览三方平台模组。
            </p>
          </div>
          <button
            type="button"
            onClick={() => setInstallerVisibility('open')}
            className="mc-btn mc-btn-green text-xs py-2 px-5 shadow-md flex items-center gap-1.5"
          >
            <span>立即新建或安装实例</span>
          </button>
        </div>
        )}

        <TaskDrawer
          isOpen={isTaskDrawerOpen}
          onToggle={() => setIsTaskDrawerOpen((v) => !v)}
          tasks={tasks}
          mode={taskMode}
          installerSession={installerSession}
          onResumeInstaller={() => setInstallerVisibility('open')}
        />
      </div>
      </div>
      {showCommunityCatalog && <Suspense fallback={null}>
        <ModCatalogDialog onClose={() => setShowCommunityCatalog(false)} />
      </Suspense>}
      </DialogVisibility>


      {/* 确认执行对话框 */}
      {dialogInfo && dialogInfo.open && (
        <WorkspaceDialog title={dialogInfo.title} compact danger onClose={() => setDialogInfo(null)} footer={<>
          <button type="button" onClick={() => setDialogInfo(null)} className="ui-btn mc-btn mc-btn-gray">
            取消
          </button>
          <button
            type="button"
            onClick={() => {
              dialogInfo.onConfirm?.();
              setDialogInfo(null);
            }}
            className="ui-btn mc-btn mc-btn-red"
          >
            {dialogInfo.confirmLabel ?? '确认执行'}
          </button>
        </>}>
          <p className="text-sm text-[#bdc7b7] leading-7">{dialogInfo.desc}</p>
        </WorkspaceDialog>
      )}

      {/* MC 风格 Toast 浮窗 */}
      {toast && (
        <div role="status" className="fixed bottom-12 right-6 z-50 mc-panel bg-[#242823] border-2 border-black p-3 flex items-center gap-2.5 shadow-2xl">
          <Info size={16} className="shrink-0 text-[#e5c158]" />
          <span className="font-pixel text-xs text-[#f1f3ec]">{toast}</span>
        </div>
      )}

      <Suspense fallback={<p role="status" className="fixed bottom-6 right-6 z-50 mc-panel p-3 text-sm">加载中…</p>}>

        {/* 整合包详情（只读浏览，不触发安装） */}
        {detailModpack && (
          <ModpackDetailModal
            modpack={detailModpack}
            selectedVersion={undefined}
            isOpen
            onClose={() => setDetailModpack(null)}
          />
        )}

        {/* Mount on first open, then keep the installation session alive while minimized. */}
        {installerVisibility !== 'unopened' && (
          <ModpackInstallerModal
            key={wizardGeneration}
            upgrade={upgrade}
            isOpen={installerVisibility === 'open'}
            onClose={() => { setUpgrade(null); setInstallerSession(null); setInstallerVisibility('unopened'); }}
            onMinimize={() => setInstallerVisibility('hidden')}
            onInstanceCreated={(newInstance) => {
              showToastMsg(`新实例 ${newInstance.name} 创建完毕！`);
              refreshInstances();
            }}
            onSessionChange={setInstallerSession}
          />
        )}
      </Suspense>
    </div>
  );
}
