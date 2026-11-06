import { useState, useEffect, useCallback, useRef } from 'react';
import {
  Activity,
  AlertTriangle,
  Archive,
  CheckCircle2,
  Database,
  FolderTree,
  History,
  Home,
  ListChecks,
  Package,
  ScrollText,
  Settings,
  ShieldCheck,
  Terminal,
} from 'lucide-react';

import { ModpackInstallerModal } from './components/installer/ModpackInstallerModal';
import { ModpackDetailModal } from './components/installer/ModpackDetailModal';
import type { ModpackItem } from './types/installer';
import { InstanceSelector, type InstanceSelectItem } from './components/layout/InstanceSelector';
import { InstanceSidebar } from './components/layout/InstanceSidebar';
import { SystemAdminPage } from './components/admin/SystemAdminPage';
import { HomePanel, type ServerState } from './components/workspace/HomePanel';
import { ConsolePanel } from './components/workspace/ConsolePanel';
import { EventsPanel } from './components/workspace/EventsPanel';
import { LogsPanel } from './components/workspace/LogsPanel';
import { ServiceConfigPanel } from './components/workspace/ServiceConfigPanel';
import { ModsPanel } from './components/workspace/ModsPanel';
import { PlaceholderPanel } from './components/workspace/PlaceholderPanel';
import { TaskDrawer, type InstallerSession } from './components/tasks/TaskDrawer';
import { useTaskStream } from './components/tasks/useTaskStream';

const TOAST_DURATION_MS = 3000;

type WorkspaceTab =
  | 'home'
  | 'console'
  | 'world'
  | 'backup'
  | 'service-config'
  | 'modpack'
  | 'mods'
  | 'files'
  | 'monitor'
  | 'events'
  | 'logs';

interface WorkspaceTabDef {
  id: WorkspaceTab;
  label: string;
  icon: typeof Home;
  implemented: boolean;
}

const WORKSPACE_TABS: WorkspaceTabDef[] = [
  { id: 'home', label: '首页', icon: Home, implemented: true },
  { id: 'console', label: '控制台', icon: Terminal, implemented: true },
  { id: 'world', label: '世界与数据', icon: Database, implemented: false },
  { id: 'backup', label: '快照备份', icon: Archive, implemented: false },
  { id: 'service-config', label: '服务配置', icon: Settings, implemented: true },
  { id: 'modpack', label: '整合包管理', icon: Package, implemented: false },
  { id: 'mods', label: '模组管理', icon: Package, implemented: true },
  { id: 'files', label: '文件管理', icon: FolderTree, implemented: false },
  { id: 'monitor', label: '监控', icon: Activity, implemented: false },
  { id: 'events', label: '事件', icon: History, implemented: true },
  { id: 'logs', label: '日志', icon: ScrollText, implemented: true },
];

const PLACEHOLDER_REGIONS: Record<string, string[]> = {
  world: ['世界存档', '玩家数据', '维度数据', '数据包'],
  backup: ['备份列表', '自动备份策略', '恢复点'],
  modpack: ['已安装整合包', '模组列表', '更新检查', '依赖树'],
  files: ['目录浏览', '文件编辑器', '上传 / 下载'],
  monitor: ['TPS 与性能', '玩家在线', 'JVM 指标', '网络流量'],
};

const PLACEHOLDER_SUBTITLE: Record<string, string> = {};

/**
 * The installer modal is owned by another agent and is being extended with
 * `onMinimize` / `onSessionChange`. App keeps it always mounted and controls
 * visibility via `isOpen`. The cast lets App adopt the agreed props before the
 * other agent lands them; the extra props are simply ignored until then.
 */
interface InstallerModalProps {
  isOpen: boolean;
  onClose: () => void;
  onMinimize: () => void;
  onInstanceCreated: (instance: { id: string; name: string; loader: string; mc_version: string }) => void;
  onSessionChange: (session: InstallerSession | null) => void;
}
const InstallerModal = ModpackInstallerModal as unknown as React.FC<InstallerModalProps>;

/**
 * Instance row as stored in App state. Extends the shared select item with the
 * backend's top-level `last_error`, which is shown when an instance has crashed.
 */
type InstanceWithError = InstanceSelectItem & { last_error?: string | null };

const SERVER_STATES: readonly ServerState[] = ['RUNNING', 'STOPPED', 'STARTING', 'STOPPING', 'CRASHED'];

/** Normalizes the upper-case backend state string to the UI `ServerState`. */
function toServerState(state: string | null | undefined): ServerState {
  const upper = (state ?? '').toUpperCase();
  return (SERVER_STATES as readonly string[]).includes(upper) ? (upper as ServerState) : 'STOPPED';
}

export default function App() {
  const [activeTab, setActiveTab] = useState<WorkspaceTab>('home');
  const [instanceList, setInstanceList] = useState<InstanceWithError[]>([]);
  const [selectedInstanceId, setSelectedInstanceId] = useState<string>('');
  const [serverState, setServerState] = useState<ServerState>('STOPPED');
  const [isInstallerModalOpen, setIsInstallerModalOpen] = useState(false);
  const [installerSession, setInstallerSession] = useState<InstallerSession | null>(null);
  const [isSidebarOpen, setIsSidebarOpen] = useState(true);
  // Default collapsed: the drawer is opened on demand from the header 任务 button.
  const [isTaskDrawerOpen, setIsTaskDrawerOpen] = useState(false);
  const [activeView, setActiveView] = useState<'workspace' | 'admin'>('workspace');
  const [detailModpack, setDetailModpack] = useState<(ModpackItem & { raw_id: string }) | null>(null);
  // Log id to focus in the 日志 tab when jumping from an event (e.g. a crash).
  const [focusedLogId, setFocusedLogId] = useState<string | null>(null);
  const handleLogFocusHandled = useCallback(() => setFocusedLogId(null), []);

  // Guards for the live instance poll. `refreshSeqRef` is a monotonically
  // increasing request id so a slow response can never overwrite a newer one;
  // `selectedInstanceIdRef` mirrors the current selection so an in-flight
  // response can be dropped if the user switched instances meanwhile.
  const refreshSeqRef = useRef(0);
  const selectedInstanceIdRef = useRef(selectedInstanceId);
  useEffect(() => {
    selectedInstanceIdRef.current = selectedInstanceId;
  }, [selectedInstanceId]);

  // Live background-task feed (WebSocket with polling fallback).
  const { tasks, mode: taskMode } = useTaskStream();

  // 模态弹窗状态
  const [dialogInfo, setDialogInfo] = useState<{ open: boolean; title: string; desc: string; onConfirm?: () => void } | null>(null);
  const [toast, setToast] = useState<string | null>(null);

  const showToastMsg = (msg: string) => {
    setToast(msg);
    setTimeout(() => setToast(null), TOAST_DURATION_MS);
  };

  // Applies an authoritative server list, preserving the current selection when
  // it still exists and otherwise falling back to the first instance / empty.
  const applyInstanceList = useCallback((list: InstanceWithError[]) => {
    setInstanceList(list);
    setSelectedInstanceId((current) => {
      if (current && list.some((i) => i.id === current)) return current;
      return list.length > 0 ? list[0].id : '';
    });
  }, []);

  // 1. 拉取后端真实实例列表 (/api/instances)。轮询、手动刷新与删除后刷新共用。
  //    `force` skips the selection-changed guard (used right after a delete).
  const refreshInstances = useCallback(
    async (options?: { force?: boolean }) => {
      const seq = ++refreshSeqRef.current;
      const selectionAtRequest = selectedInstanceIdRef.current;
      try {
        const res = await fetch('/api/instances', { credentials: 'include' });
        if (!res.ok) return;
        const data = await res.json();
        const list: InstanceWithError[] = (Array.isArray(data) ? data : []).map((item: any) => {
          const meta = item?.metadata ?? item ?? {};
          return {
            id: String(meta.id ?? ''),
            name: String(meta.name ?? meta.id ?? ''),
            loader: meta.loader ? String(meta.loader) : 'vanilla',
            loader_version: meta.loader_version ?? null,
            mc_version: String(meta.mc_version ?? ''),
            state: String(meta.state ?? 'stopped').toUpperCase(),
            pid: meta.pid ?? null,
            modpack_info: meta.modpack_info ?? null,
            launch_spec: meta.launch_spec ?? null,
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
    [applyInstanceList],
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
      stopTimer();
      document.removeEventListener('visibilitychange', handleVisibility);
      window.removeEventListener('focus', handleFocus);
    };
  }, [refreshInstances]);

  const currentInstance = instanceList.find((i) => i.id === selectedInstanceId) || null;

  // Keep the header state in sync with the selected instance.
  useEffect(() => {
    if (!currentInstance) {
      setServerState('STOPPED');
      return;
    }
    setServerState(toServerState(currentInstance.state));
  }, [currentInstance?.id, currentInstance?.state]);

  // 切换实例
  const handleSelectInstance = (id: string) => {
    setSelectedInstanceId(id);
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
        setServerState('RUNNING');
        showToastMsg('服务器实例成功启动！');
      } else {
        const err = await res.json().catch(() => ({}));
        setServerState('STOPPED');
        showToastMsg(`启动失败: ${err.message || '预检或状态冲突'}`);
      }
    } catch (e: any) {
      setServerState('STOPPED');
      showToastMsg(`网络异常: ${e.message}`);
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
      showToastMsg(`网络异常: ${e.message}`);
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
        desc: '该实例处于崩溃状态。此操作会先调用恢复接口，明确确认崩溃进程已经停止（若进程仍在运行，服务端会拒绝），然后再重新启动实例。',
        onConfirm: () => {
          void recoverAndStartInstance();
        },
      });
      return;
    }
    void startInstance();
  };

  // 真实停止实例
  const handleStopServer = async () => {
    if (!selectedInstanceId) return;
    showToastMsg('正在安全断开与保存世界数据...');

    try {
      const res = await fetch(`/api/instances/${selectedInstanceId}/stop`, {
        method: 'POST',
        headers: {
          Origin: window.location.origin,
          'X-MCS-Request': '1',
        },
        credentials: 'include',
      });
      if (res.ok) {
        setServerState('STOPPED');
        showToastMsg('服务器已优雅停服并安全持久化。');
        refreshInstances();
      } else {
        const err = await res.json().catch(() => ({}));
        showToastMsg(`停服响应: ${err.message || '操作未执行'}`);
      }
    } catch (e: any) {
      showToastMsg(`网络异常: ${e.message}`);
    }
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

  const activeTabDef = WORKSPACE_TABS.find((tab) => tab.id === activeTab) ?? WORKSPACE_TABS[0];

  return (
    <div className="h-screen overflow-hidden bg-[#121411] text-[#e8ece1] flex flex-col">
      {activeView === 'admin' ? (
        <SystemAdminPage onBack={() => setActiveView('workspace')} />
      ) : (
        <>
      {/* 顶部主导航栏 (Top Bar) */}
      <header className="bg-[#242823] border-b-4 border-[#10120f] shadow-md px-4 py-3 flex flex-wrap items-center justify-between gap-4">
        <div className="flex items-center gap-4">
          <div className="flex items-center gap-2.5">
            <div className="w-8 h-8 bg-[#447a32] border-2 border-black flex items-center justify-center shadow-inner font-pixel text-lg text-white">
              ⛏
            </div>
            <div>
              <div className="font-pixel text-sm text-[#e5c158] flex items-center gap-1.5">
                MCS
                <span className="text-[9px] bg-[#1a1c18] text-[#55ff55] px-1.5 py-0.5 border border-[#10120f]">CONSOLE</span>
              </div>
              <div className="text-[11px] text-[#8e9988] font-mono-code">Minecraft Server Management Platform</div>
            </div>
          </div>

          <div className="h-6 w-[2px] bg-[#3b4238] hidden sm:block" />

          <InstanceSelector
            instances={instanceList}
            selectedId={selectedInstanceId}
            onSelect={handleSelectInstance}
            onOpenNewInstance={() => setIsInstallerModalOpen(true)}
          />
        </div>

        <div className="flex items-center gap-3">
          <div className="h-6 w-[2px] bg-[#3b4238]" />

          {/* 任务面板切换 */}
          <button
            type="button"
            onClick={() => setIsTaskDrawerOpen((v) => !v)}
            className="mc-panel-sub px-2.5 py-1.5 border-2 border-black flex items-center gap-1.5 text-[10px] font-pixel text-[#a4ad9f] hover:text-white hover:border-[#55ff55] transition-colors"
            title="切换任务面板"
          >
            <ListChecks size={13} /> 任务
          </button>

          {/* 系统管理（系统配置 / Bridge 文件） */}
          <button
            type="button"
            onClick={() => setActiveView('admin')}
            className="mc-panel-sub px-2.5 py-1.5 border-2 border-black flex items-center gap-1.5 text-[10px] font-pixel text-[#a4ad9f] hover:text-white hover:border-[#55ff55] transition-colors"
            title="系统管理（系统配置 / Bridge 文件）"
          >
            <ShieldCheck size={13} /> 系统管理
          </button>
        </div>
      </header>

      {/* 核心内容区：左侧实例概览 + 右侧列（实例菜单 + 内容） */}
      <div className="flex-1 min-h-0 flex overflow-hidden">
        {currentInstance ? (
          <>
          <InstanceSidebar
            instance={currentInstance}
            isOpen={isSidebarOpen}
            onToggle={() => setIsSidebarOpen(!isSidebarOpen)}
          />

          <div className="flex-1 min-w-0 flex flex-col min-h-0">
            {/* 实例菜单：位于实例概览右侧、内容之上 */}
            <nav className="bg-[#1b1e19] px-4 border-b-2 border-black flex gap-1 overflow-x-auto mc-scrollbar shrink-0">
              {WORKSPACE_TABS.map((tab) => {
                const Icon = tab.icon;
                const isActive = activeTab === tab.id;
                return (
                  <button
                    key={tab.id}
                    onClick={() => setActiveTab(tab.id)}
                    className={`px-4 py-2.5 text-xs font-mono-code flex items-center gap-2 border-b-2 transition-all cursor-pointer whitespace-nowrap ${
                      isActive
                        ? 'border-[#55ff55] bg-[#242823] text-white font-bold'
                        : 'border-transparent text-[#8e9988] hover:text-[#d3d9ce] hover:bg-[#20241e]'
                    }`}
                  >
                    <Icon size={14} className={isActive ? 'text-[#e5c158]' : 'text-[#7d8679]'} />
                    <span>{tab.label}</span>
                    {!tab.implemented && (
                      <span className="text-[9px] bg-[#121411] text-[#717d6b] px-1 py-0.5 border border-black">
                        待接入
                      </span>
                    )}
                  </button>
                );
              })}
            </nav>

            <div className="flex-1 min-h-0 flex overflow-hidden">
              <main
                className={`flex-1 mc-scrollbar p-4 ${
                  activeTab === 'console' ? 'flex flex-col min-h-0 overflow-hidden' : 'overflow-y-auto'
                }`}
              >
                <div
                  className={`w-full mx-auto flex flex-col gap-4 max-w-6xl ${
                    activeTab === 'console' ? 'flex-1 min-h-0' : ''
                  }`}
                >
                  {activeTab === 'home' && (
                    <HomePanel
                      instance={currentInstance}
                      serverState={serverState}
                      onStart={handleStartServer}
                      onStop={handleStopServer}
                      onOpenModpackDetail={setDetailModpack}
                      showToast={showToastMsg}
                      onInstanceDeleted={handleInstanceDeleted}
                    />
                  )}

                  {activeTab === 'events' && (
                    <EventsPanel
                      instanceId={currentInstance.id}
                      serverState={serverState}
                      onOpenLog={(logId) => {
                        setFocusedLogId(logId);
                        setActiveTab('logs');
                      }}
                    />
                  )}

                  {activeTab === 'logs' && (
                    <LogsPanel
                      instanceId={currentInstance.id}
                      serverState={serverState}
                      focusedLogId={focusedLogId}
                      onLogFocusHandled={handleLogFocusHandled}
                    />
                  )}

                  {activeTab === 'service-config' && (
                    <ServiceConfigPanel instanceId={currentInstance.id} serverState={serverState} />
                  )}

                  {activeTab === 'mods' && (
                    <ModsPanel instanceId={currentInstance.id} serverState={serverState} />
                  )}

                  {activeTab === 'console' && (
                    <ConsolePanel
                      instanceId={currentInstance.id}
                      instanceName={currentInstance.name}
                      serverState={
                        serverState === 'RUNNING' || serverState === 'STARTING' ? serverState : 'STOPPED'
                      }
                      isActive={activeTab === 'console'}
                    />
                  )}

                  {!activeTabDef.implemented && (
                    <PlaceholderPanel
                      title={activeTabDef.label}
                      subtitle={PLACEHOLDER_SUBTITLE[activeTabDef.id]}
                      regions={PLACEHOLDER_REGIONS[activeTabDef.id] ?? []}
                    />
                  )}
                </div>
              </main>

            </div>
          </div>
          </>
        ) : (
        /* 未选择实例时的优雅空状态占位 */
        <div className="flex-1 flex flex-col items-center justify-center p-8 text-center space-y-4">
          <div className="w-16 h-16 bg-[#1f241d] border-2 border-black flex items-center justify-center text-[#55ff55] shadow-lg">
            ⛏
          </div>
          <div className="space-y-1">
            <h3 className="font-pixel text-sm text-[#e5c158]">尚未选中任何 Minecraft 实例</h3>
            <p className="text-xs text-[#8e9988] font-mono-code max-w-sm mx-auto leading-relaxed">
              请在顶部下拉选单中选择已有运行实例，或点击 “新建实例” 部署全新的官方原版或模组服。
            </p>
          </div>
          <button
            type="button"
            onClick={() => setIsInstallerModalOpen(true)}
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
          onResumeInstaller={() => setIsInstallerModalOpen(true)}
        />
      </div>
        </>
      )}


      {/* 确认执行对话框 */}
      {dialogInfo && dialogInfo.open && (
        <div className="fixed inset-0 z-50 bg-black/75 flex items-center justify-center p-4">
          <div className="mc-panel bg-[#242823] p-5 max-w-md w-full border-4 border-black text-[#e8ece1]">
            <div className="flex items-center gap-2 text-[#e5c158] font-pixel text-sm mb-2">
              <AlertTriangle size={18} />
              <span>{dialogInfo.title}</span>
            </div>
            <p className="text-xs text-[#b8c2b3] font-mono-code leading-relaxed mb-4">{dialogInfo.desc}</p>
            <div className="flex justify-end gap-2 mt-2">
              <button onClick={() => setDialogInfo(null)} className="mc-btn mc-btn-gray py-2 px-4 text-xs">
                取消
              </button>
              <button
                onClick={() => {
                  dialogInfo.onConfirm?.();
                  setDialogInfo(null);
                }}
                className="mc-btn mc-btn-red py-2 px-4 text-xs"
              >
                确认执行
              </button>
            </div>
          </div>
        </div>
      )}

      {/* MC 风格 Toast 浮窗 */}
      {toast && (
        <div className="fixed bottom-12 right-6 z-50 mc-panel bg-[#1d2b1a] border-2 border-[#55ff55] p-3 flex items-center gap-2.5 shadow-2xl">
          <CheckCircle2 size={16} className="text-[#55ff55]" />
          <span className="font-pixel text-xs text-[#f1f3ec]">{toast}</span>
        </div>
      )}

      {/* 整合包详情（只读浏览，不触发安装） */}
      <ModpackDetailModal
        modpack={detailModpack}
        selectedVersion={undefined}
        isOpen={!!detailModpack}
        onClose={() => setDetailModpack(null)}
        onSelectAndInstall={() => setDetailModpack(null)}
      />

      {/* 整合包与通用服务端安装向导弹窗：始终挂载，用 isOpen 控制可见性 */}
      <InstallerModal
        isOpen={isInstallerModalOpen}
        onClose={() => setIsInstallerModalOpen(false)}
        onMinimize={() => setIsInstallerModalOpen(false)}
        onInstanceCreated={(newInstance) => {
          showToastMsg(`新实例 ${newInstance.name} 创建完毕！`);
          refreshInstances();
        }}
        onSessionChange={setInstallerSession}
      />
    </div>
  );
}
