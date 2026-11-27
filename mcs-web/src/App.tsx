import './workspace-shell.css';
import { PlusSquare } from 'lucide-react';
import { InstanceHeaderInfo } from './components/layout/InstanceHeaderInfo';
import { activeTaskCount } from './components/tasks/taskStatus';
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
import type { ModpackOriginInfo } from './components/workspace/instanceTypes';
import { HomePanel, type ServerState } from './components/workspace/HomePanel';
import { useWorkspaceStream, type WorkspaceSnapshot } from './components/workspace/useWorkspaceStream';
import type { InstancePendingRequests } from './components/workspace/additions/useAdditionBatch';
import type { LeaveGuard } from './components/workspace/files/FileManager';
import { DialogVisibility, WorkspaceDialog } from './components/workspace/WorkspaceDialog';
import { TaskDrawer, type InstallerSession } from './components/tasks/TaskDrawer';
import { useTaskStream } from './components/tasks/useTaskStream';
import type { PackUpgrade } from './components/installer/PackUpgrade';
import type { TerrainTarget } from './components/workspace/world/TerrainAction';
import {
  formatWorkspaceLocation,
  parseWorkspaceRoute,
  resolveInitialWorkspaceRoute,
  syncBrowserUrl,
  type WorkspaceRoute,
  type WorkspaceTab,
} from './utils/workspace-route';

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

const WORKSPACE_TABS: ReadonlyArray<{ id: WorkspaceTab; label: string; icon: typeof Home }> = [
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
];

/**
 * Instance row as stored in App state. Extends the shared select item with the
 * backend's top-level `last_error`, which is shown when an instance has crashed.
 */
type InstanceWithError = InstanceSelectItem & { last_error?: string | null };

interface RawInstanceMetadata {
  id?: string | number | null;
  name?: string | null;
  loader?: string | null;
  loader_version?: string | null;
  mc_version?: string | null;
  state?: string | null;
  pid?: number | null;
  modpack_info?: ModpackOriginInfo | null;
  last_error?: string | null;
}

interface RawWorkspaceInstance extends RawInstanceMetadata {
  metadata?: RawInstanceMetadata | null;
  syncing_mod_info?: boolean;
  recovery_required?: boolean;
  icon_url?: string | null;
}

interface ConfirmDialogState {
  open: boolean;
  title: string;
  desc: string;
  confirmLabel?: string;
  onConfirm?: () => void;
}

const SERVER_STATES: readonly ServerState[] = ['RUNNING', 'STOPPED', 'STARTING', 'STOPPING', 'CRASHED'];

/** Normalizes the upper-case backend state string to the UI `ServerState`. */
function toServerState(state: string | null | undefined): ServerState {
  const upper = (state ?? '').toUpperCase();
  return (SERVER_STATES as readonly string[]).includes(upper) ? (upper as ServerState) : 'STOPPED';
}

function isRawWorkspaceInstance(value: unknown): value is RawWorkspaceInstance {
  return !!value && typeof value === 'object';
}

function mapWorkspaceInstance(
  raw: unknown,
  iconRevisions: ReadonlyMap<string, number>,
): InstanceWithError {
  const item: RawWorkspaceInstance = isRawWorkspaceInstance(raw) ? raw : {};
  const meta: RawInstanceMetadata = item.metadata && typeof item.metadata === 'object' ? item.metadata : item;
  const id = String(meta.id ?? '');
  const revision = iconRevisions.get(id);
  const iconUrl = item.icon_url && revision ? `${item.icon_url}?v=${revision}` : item.icon_url ?? null;
  const modpackInfo =
    item.icon_url && meta.modpack_info && item.icon_url === meta.modpack_info.icon_url
      ? { ...meta.modpack_info, icon_url: iconUrl }
      : meta.modpack_info ?? null;

  return {
    id,
    name: String(meta.name ?? meta.id ?? ''),
    loader: meta.loader ? String(meta.loader) : 'vanilla',
    loader_version: meta.loader_version ?? null,
    mc_version: String(meta.mc_version ?? ''),
    state: String(meta.state ?? 'stopped').toUpperCase(),
    pid: meta.pid ?? null,
    syncing_mod_info: item.syncing_mod_info === true,
    recovery_required: item.recovery_required === true,
    icon_url: iconUrl,
    modpack_info: modpackInfo,
    last_error:
      typeof item.last_error === 'string'
        ? item.last_error
        : typeof meta.last_error === 'string'
          ? meta.last_error
          : null,
  };
}

function readInitialRouteState() {
  let storedInstanceId = '';
  let storedTaskTab: string | null = null;
  let legacyBackupsFlag: string | null = null;
  try {
    storedInstanceId = localStorage.getItem(INSTANCE_SELECTION_KEY) || '';
    storedTaskTab = sessionStorage.getItem('mcs.workspace.taskTab');
    legacyBackupsFlag = sessionStorage.getItem('mcs.workspace.backups');
  } catch { /* restricted browser storage */ }
  const pathname = typeof window !== 'undefined' ? window.location.pathname : '/';
  return resolveInitialWorkspaceRoute(pathname, {
    storedInstanceId,
    storedTaskTab,
    legacyBackupsFlag,
  });
}

export default function App({ onSignedOut }: { onSignedOut: () => void }) {
  const [initialRoute] = useState(readInitialRouteState);
  const [showAdmin, setShowAdmin] = useState(initialRoute.showAdmin);
  const [activeTab, setActiveTab] = useState<WorkspaceTab>(initialRoute.tab);
  const [selectedInstanceId, setSelectedInstanceId] = useState<string>(initialRoute.instanceId);
  // Server selection is a result, not a new subscription request. In particular,
  // resolving the default first instance must not repeat the initial GET/WS.
  const [requestedInstanceId, setRequestedInstanceId] = useState<string>(initialRoute.instanceId);

  const [showCommunityCatalog, setShowCommunityCatalog] = useState(false);
  const [loggingOut, setLoggingOut] = useState(false);
  const fileLeaveGuard = useRef<LeaveGuard | null>(null);
  const missingInstancePrompted = useRef<string | null>(null);
  const deferredSelection = useRef<(() => void) | null>(null);
  const registerFileGuard = useCallback((guard: LeaveGuard | null) => {
    fileLeaveGuard.current = guard;
    if (!guard) deferredSelection.current?.();
  }, []);
  const leaveFiles = useCallback((next: () => void) => {
    if (fileLeaveGuard.current) fileLeaveGuard.current(next);
    else next();
  }, []);

  const showAdminRef = useRef(showAdmin);
  showAdminRef.current = showAdmin;
  const activeTabRef = useRef(activeTab);
  activeTabRef.current = activeTab;
  const selectedInstanceIdRef = useRef(selectedInstanceId);
  const requestedInstanceIdRef = useRef(requestedInstanceId);
  const pendingHistoryMode = useRef<'push' | 'replace' | 'none'>('replace');
  const committedPathRef = useRef<string>(
    formatWorkspaceLocation({
      showAdmin: initialRoute.showAdmin,
      instanceId: initialRoute.instanceId,
      tab: initialRoute.tab,
    }),
  );

  useEffect(() => {
    try {
      sessionStorage.removeItem('mcs.workspace.backups');
      if (activeTab === 'backups' || activeTab === 'mods') sessionStorage.setItem('mcs.workspace.taskTab', activeTab);
      else sessionStorage.removeItem('mcs.workspace.taskTab');
    } catch { /* restricted browser storage */ }
  }, [activeTab]);

  useEffect(() => {
    if (selectedInstanceId) {
      try { localStorage.setItem(INSTANCE_SELECTION_KEY, selectedInstanceId); } catch { /* Storage may be disabled. */ }
    }
  }, [selectedInstanceId]);

  // Keep browser URL synchronized with active admin/instance/tab state.
  useEffect(() => {
    const targetPath = formatWorkspaceLocation({
      showAdmin,
      instanceId: selectedInstanceId,
      tab: activeTab,
    });
    const mode = pendingHistoryMode.current;
    pendingHistoryMode.current = 'replace';
    committedPathRef.current = targetPath;
    if (mode !== 'none') syncBrowserUrl(targetPath, mode);
  }, [showAdmin, selectedInstanceId, activeTab]);

  const [instanceList, setInstanceList] = useState<InstanceWithError[]>([]);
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

  const [startingId, setStartingId] = useState('');
  const startRequest = useRef<AbortController | null>(null);
  useEffect(() => () => startRequest.current?.abort(), []);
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
  const [snapshot, setSnapshot] = useState<WorkspaceSnapshot | null>(null);
  const [unavailable, setUnavailable] = useState(false);
  const markUnavailable = useCallback(() => setUnavailable(true), []);
  const iconRevisions = useRef(new Map<string, number>());

  // Live background-task feed (WebSocket with polling fallback).
  const { tasks, mode: taskMode } = useTaskStream();
  const activeCount = activeTaskCount(tasks, installerSession);

  // 模态弹窗状态
  const [dialogInfo, setDialogInfo] = useState<ConfirmDialogState | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const toastTimer = useRef<number | null>(null);
  const [pendingLocksByInstance, setPendingLocksByInstance] = useState<Record<string, InstancePendingRequests>>({});

  useEffect(() => () => {
    if (toastTimer.current !== null) window.clearTimeout(toastTimer.current);
  }, []);

  const showToastMsg = useCallback((msg: string) => {
    setToast(msg);
    if (toastTimer.current !== null) window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => {
      toastTimer.current = null;
      setToast(null);
    }, TOAST_DURATION_MS);
  }, []);

  const changeSelection = useCallback((id: string) => {
    deferredSelection.current = null;
    startRequest.current?.abort();
    startRequest.current = null;
    selectedInstanceIdRef.current = id;
    setSelectedInstanceId(id);
    setSnapshot(null);
    setStartingId('');
    setFocusedOperationId(null);
    setFocusedLogId(null);
    setDialogInfo(null);
    missingInstancePrompted.current = null;
  }, []);

  const navigateToTab = useCallback((tab: WorkspaceTab, beforeCommit?: () => void) => {
    if (tab === activeTabRef.current && !showAdminRef.current) {
      beforeCommit?.();
      return;
    }
    leaveFiles(() => {
      pendingHistoryMode.current = 'push';
      beforeCommit?.();
      setShowAdmin(false);
      setActiveTab(tab);
    });
  }, [leaveFiles]);

  const openAdmin = useCallback(() => {
    if (showAdminRef.current) return;
    leaveFiles(() => {
      pendingHistoryMode.current = 'push';
      setShowAdmin(true);
    });
  }, [leaveFiles]);

  const leaveAdmin = useCallback(() => {
    if (!showAdminRef.current) return;
    pendingHistoryMode.current = 'push';
    setShowAdmin(false);
  }, []);

  const applyPoppedRoute = useCallback((route: WorkspaceRoute) => {
    pendingHistoryMode.current = 'replace';
    if (route.kind === 'admin') {
      setShowAdmin(true);
      return;
    }
    if (route.kind === 'instance') {
      setShowAdmin(false);
      setActiveTab(route.tab);
      if (route.instanceId !== selectedInstanceIdRef.current) {
        requestedInstanceIdRef.current = route.instanceId;
        changeSelection(route.instanceId);
        setRequestedInstanceId(route.instanceId);
      }
      return;
    }
    setShowAdmin(false);
    setActiveTab('home');
  }, [changeSelection]);

  // Listen to browser back/forward navigation while respecting unsaved-file guards.
  useEffect(() => {
    const handlePopState = () => {
      const targetRoute = parseWorkspaceRoute(window.location.pathname);
      const isSameLocation =
        (targetRoute.kind === 'admin' && showAdminRef.current) ||
        (targetRoute.kind === 'instance' &&
          !showAdminRef.current &&
          targetRoute.instanceId === selectedInstanceIdRef.current &&
          targetRoute.tab === activeTabRef.current) ||
        (targetRoute.kind === 'root' &&
          !showAdminRef.current &&
          activeTabRef.current === 'home' &&
          !selectedInstanceIdRef.current);

      if (isSameLocation) {
        syncBrowserUrl(committedPathRef.current, 'replace');
        return;
      }

      if (fileLeaveGuard.current) {
        // Restore the visible URL while the confirmation dialog is open; if the user
        // cancels, the address bar stays on the guarded view.
        syncBrowserUrl(committedPathRef.current, 'push');
        fileLeaveGuard.current(() => applyPoppedRoute(targetRoute));
        return;
      }

      applyPoppedRoute(targetRoute);
    };

    window.addEventListener('popstate', handlePopState);
    return () => window.removeEventListener('popstate', handlePopState);
  }, [applyPoppedRoute]);

  const receive = useCallback((data: WorkspaceSnapshot, requested: string) => {
    if (requested !== requestedInstanceIdRef.current) return;
    const list: InstanceWithError[] = data.instances.map(item => mapWorkspaceInstance(item, iconRevisions.current));
    const current = selectedInstanceIdRef.current;
    const next = data.selected_instance_id || '';
    const apply = () => {
      if (requested !== requestedInstanceIdRef.current) return;
      if (next !== selectedInstanceIdRef.current) {
        pendingHistoryMode.current = 'replace';
        changeSelection(next);
      }
      deferredSelection.current = null;
      missingInstancePrompted.current = null;
      setInstanceList(list);
      setSnapshot(data);
      setUnavailable(false);
    };
    // Never unmount an unsaved editor merely because its instance disappeared.
    if (current && current !== next && fileLeaveGuard.current) {
      deferredSelection.current = apply;
      if (missingInstancePrompted.current === current) return;
      missingInstancePrompted.current = current;
      if (!fileLeaveGuard.current(() => deferredSelection.current?.())) missingInstancePrompted.current = null;
    } else apply();
  }, [changeSelection]);

  const refreshInstances = useWorkspaceStream(requestedInstanceId, receive, markUnavailable, onSignedOut);
  const currentInstance = snapshot?.selected_instance_id === selectedInstanceId
    ? instanceList.find(i => i.id === selectedInstanceId) : null;
  const instanceActivity = snapshot?.instance_activity;
  const globalActivity = snapshot?.global_activity;
  const serverState = startingId && startingId === selectedInstanceId ? 'STARTING' : toServerState(currentInstance?.state);

  const handleSelectInstance = (id: string) => {
    if (id !== selectedInstanceId) leaveFiles(() => {
      pendingHistoryMode.current = 'push';
      requestedInstanceIdRef.current = id;
      changeSelection(id);
      setRequestedInstanceId(id);
    });
  };

  const mayStart = !unavailable && !snapshot?.lifecycle_operation && (serverState === 'CRASHED' || serverState === 'STOPPED');
  const startContext = useRef({ id: selectedInstanceId, serverState, mayStart });
  startContext.current = { id: selectedInstanceId, serverState, mayStart };
  const startInstance = async (recover: boolean) => {
    const context = startContext.current;
    if (startRequest.current || !context.mayStart || selectedInstanceId !== context.id || recover !== (context.serverState === 'CRASHED')) return;
    const controller = new AbortController();
    startRequest.current = controller; setStartingId(context.id);
    const path = `/api/instances/${encodeURIComponent(context.id)}`;
    const post = async (action: string, body?: string) => {
      const response = await fetch(`${path}/${action}`, { method: 'POST', credentials: 'include', signal: controller.signal,
        headers: { 'X-MCS-Request': '1', ...(body ? { 'Content-Type': 'application/json' } : {}) }, body });
      if (!response.ok) throw Error((await response.json().catch(() => null))?.message || `HTTP ${response.status}`);
    };
    try {
      if (recover) await post('recover', JSON.stringify({ confirm_stopped: true }));
      if (controller.signal.aborted) return;
      await post('start');
      if (!controller.signal.aborted) showToastMsg('启动请求已受理，正在刷新实例状态。');
    } catch (e) {
      if (!controller.signal.aborted) showToastMsg(`启动未确认，请查看实例状态或日志：${e instanceof Error ? e.message : '请求失败'}`);
    } finally {
      if (!controller.signal.aborted) {
        await refreshInstances();
        if (startRequest.current === controller) { startRequest.current = null; setStartingId(''); }
      }
    }
  };
  const handleStartServer = () => {
    if (!mayStart) return;
    if (serverState === 'CRASHED') setDialogInfo({
      open: true, title: '确认崩溃并重启？', desc: '将先确认崩溃进程已停止，再重新启动实例。若进程仍在运行，将拒绝重启。',
      onConfirm: () => void startInstance(true),
    });
    else void startInstance(false);
  };

  const handleInstanceDeleted = useCallback((id: string) => {
    if (selectedInstanceIdRef.current === id) {
      pendingHistoryMode.current = 'replace';
      changeSelection('');
      if (requestedInstanceIdRef.current) {
        requestedInstanceIdRef.current = ''; setRequestedInstanceId(''); return;
      }
    }
    refreshInstances();
  }, [changeSelection, refreshInstances]);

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
          <SystemAdminPage
            onBack={leaveAdmin}
            onLogout={requestLogout}
            loggingOut={loggingOut}
            tasks={tasks}
            activeTaskCount={activeCount}
            isTaskDrawerOpen={isTaskDrawerOpen}
            onToggleTaskDrawer={() => setIsTaskDrawerOpen(v => !v)}
          />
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
            globalActivity={globalActivity ?? null}
          />
          {currentInstance && <InstanceHeaderInfo key={currentInstance.id} instance={currentInstance} onUpgrade={openPackUpgrade} onOpenDetail={setDetailModpack} />}
        </div>
        <div className="workspace-header-actions">
          <button
            type="button"
            onClick={() => setIsTaskDrawerOpen(v => !v)}
            className={`ui-btn ${isTaskDrawerOpen ? 'mc-btn-toggle-active' : ''}`}
            aria-expanded={isTaskDrawerOpen}
            aria-controls="task-drawer"
            title="切换任务面板"
          >
            <ListChecks size={16} /><span className="workspace-action-label">任务</span>
            {activeCount > 0 && <span className="workspace-task-count" aria-label={`${activeCount} 个进行中的任务`}>{activeCount}</span>}
          </button>
          <button type="button" onClick={requestLogout} disabled={loggingOut} className="ui-btn" aria-label="退出登录" title="退出登录">
            <LogOut size={16} /><span className="workspace-action-label">退出登录</span>
          </button>
          <button type="button" onClick={openAdmin} className="ui-btn" aria-label="系统管理" title="系统管理">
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

      {snapshot && unavailable && <p role="status" className="px-4 py-1 text-xs text-[#e5c158]">
        工作区状态暂未同步，显示上次快照。 <button type="button" className="underline" onClick={refreshInstances}>重新获取</button>
      </p>}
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
                    onClick={() => navigateToTab(tab.id)}
                    className={`px-4 py-2.5 text-xs font-mono-code flex items-center gap-2 border-b-2 transition-all cursor-pointer whitespace-nowrap ${
                      isActive
                        ? 'border-[#e5c158] bg-[#242823] text-[#f1f3ec] font-bold'
                        : 'border-transparent text-[#8e9988] hover:text-[#d3d9ce] hover:bg-[#20241e]'
                    }`}
                  >
                    <Icon size={14} className={isActive ? 'text-[#e5c158]' : 'text-[#7d8679]'} />
                    <span>{tab.label}</span>
                    {eventBadgeCount > 0 && (
                      <span
                        className={`px-1.5 py-0.2 text-[9px] font-pixel border border-black ${
                          instanceActivity && instanceActivity.blocked > 0
                            ? 'bg-[#e8c252] text-[#121411]'
                            : 'bg-[#1b4a5c] text-[#dff7ff]'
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
                          <ModsPanel key={currentInstance.id} instanceId={currentInstance.id} visible={!showAdmin && activeTab === 'mods'}
                            terrainTrip={activeTab === 'mods' && terrainTrip?.instanceId === currentInstance.id ? terrainTrip : undefined}
                            onBackToWorld={() => navigateToTab('world', () => setTerrainTrip(null))}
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
                      <HomePanel key={currentInstance.id}
                        instance={currentInstance}
                        serverState={serverState}
                        metricsVisible={!showAdmin}
                        actionsUnavailable={unavailable}
                        onStart={handleStartServer}
                        onLifecycleAccepted={refreshInstances}
                        onOpenLogs={() => navigateToTab('events', () => { setFocusedLogId(null); setFocusedOperationId(null); })}
                        onBasicInfoSaved={(iconChanged) => {
                          if (iconChanged) iconRevisions.current.set(currentInstance.id, Date.now());
                          void refreshInstances();
                        }}
                        onManageMods={() => navigateToTab('mods')}
                        showToast={showToastMsg}
                        onInstanceDeleted={handleInstanceDeleted}
                        activity={instanceActivity}
                        recentOperations={snapshot!.recent_operations}
                        lifecycleOperation={unavailable ? undefined : snapshot!.lifecycle_operation}
                        onOpenOperations={() => navigateToTab('events', () => { setFocusedLogId(null); setFocusedOperationId(null); })}
                        onOpenOperation={(opId) => navigateToTab('events', () => {
                          setFocusedLogId(null);
                          setFocusedOperationId(opId);
                        })}
                      />
                    )}
                    {activeTab === 'jvm' && <JvmParametersPanel key={currentInstance.id} instanceId={currentInstance.id} serverState={serverState} onSaved={() => { void refreshInstances(); }} />}

                    {activeTab === 'events' && (
                      <EventsPanel key={currentInstance.id} visible={!showAdmin} activity={instanceActivity}
                        recentOperations={snapshot!.recent_operations}
                        instanceId={currentInstance.id}
                        serverState={serverState}
                        mcVersion={currentInstance.mc_version}
                        loader={currentInstance.loader}
                        focusedLogId={focusedLogId}
                        onLogFocusHandled={handleLogFocusHandled}
                        focusedOperationId={focusedOperationId}
                        onOperationFocusHandled={handleOperationFocusHandled}
                        onOperationsChanged={refreshInstances}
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
                        onManageMods={() => navigateToTab('mods')}
                        onTerrainOpen={(dimension, target) => navigateToTab('mods', () => {
                          worldDimension.current = { instanceId: currentInstance.id, id: dimension };
                          setTerrainTrip({ instanceId: currentInstance.id, dimension, target });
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
                        onOpenLog={(logId) => navigateToTab('events', () => setFocusedLogId(logId))}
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
        ) : !snapshot ? (
          <p role="status" className="m-auto">{unavailable ? '工作区暂不可用' : '正在读取工作区…'} <button className="ui-btn" onClick={refreshInstances}>刷新</button></p>
        ) : (
        /* 未选择实例时的优雅空状态占位 */
        <div className="flex-1 flex flex-col items-center justify-center p-8 text-center space-y-4">
          <div className="w-16 h-16 bg-[#1f241d] border-2 border-black flex items-center justify-center text-[#e5c158] shadow-lg">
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
      </div>
      </div>
      {showCommunityCatalog && <Suspense fallback={null}>
        <ModCatalogDialog onClose={() => setShowCommunityCatalog(false)} />
      </Suspense>}
      </DialogVisibility>

      <TaskDrawer
        isOpen={isTaskDrawerOpen}
        onToggle={() => setIsTaskDrawerOpen((v) => !v)}
        tasks={tasks}
        mode={taskMode}
        installerSession={installerSession}
        onResumeInstaller={() => {
          leaveAdmin();
          setInstallerVisibility('open');
        }}
      />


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
        <div role="status" className="mc-toast-enter fixed bottom-8 right-6 z-50 mc-panel bg-[#242823] border-2 border-black px-3.5 py-2.5 flex items-center gap-2.5 shadow-2xl">
          <Info size={15} className="shrink-0 text-[#e5c158]" />
          <span className="text-xs font-medium text-[#f1f3ec]">{toast}</span>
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
            tasks={tasks}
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
