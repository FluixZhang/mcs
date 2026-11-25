import { useMemo, useState } from 'react';
import { ArrowLeft, Database, HardDrive, Layers, LogOut, Settings, Wrench } from 'lucide-react';

import type { TaskRecord } from '../tasks/taskTypes';
import { normalizePhase } from '../tasks/taskStatus';
import { ConfigSection } from '../workspace/ConfigPanel';
import { CompatibilitySection } from './CompatibilitySection';
import { DataAdminSection } from './DataAdminSection';
import { FoundationCacheSection } from './FoundationCacheSection';
import { ServerMetadataSection } from './ServerMetadataSection';

interface SystemAdminPageProps {
  onBack: () => void;
  onLogout: () => void;
  loggingOut: boolean;
  tasks?: readonly TaskRecord[];
}

export type AdminSectionId = 'config' | 'metadata' | 'bridge' | 'foundation' | 'data';

interface AdminSectionDef {
  id: AdminSectionId;
  label: string;
  description: string;
  icon: typeof Settings;
}

const ADMIN_SECTIONS: AdminSectionDef[] = [
  {
    id: 'config',
    label: '系统配置',
    description: '全局配置中心、数据源与灰度开关',
    icon: Settings,
  },
  {
    id: 'metadata',
    label: '服务端版本元数据',
    description: '本地版本目录同步、上游状态与排障检视',
    icon: Layers,
  },
  {
    id: 'bridge',
    label: 'Bridge 文件与兼容性验证',
    description: '管理 Bridge 文件、验证目标与自动匹配任务',
    icon: Wrench,
  },
  {
    id: 'foundation',
    label: '服务端基础缓存',
    description: '浏览和维护全局服务端基础文件',
    icon: Database,
  },
  {
    id: 'data',
    label: '数据管理',
    description: '浏览并安全清理后端全局数据区域',
    icon: HardDrive,
  },
];

export function SystemAdminPage({
  onBack,
  onLogout,
  loggingOut,
  tasks = [],
}: SystemAdminPageProps) {
  const [activeSection, setActiveSection] = useState<AdminSectionId>('config');
  const [configFilter, setConfigFilter] = useState<string>('');

  const metadataSyncing = useMemo(
    () => tasks.some((t) => t.kind === 'server_metadata_sync' && normalizePhase(t.status) === 'running'),
    [tasks],
  );

  const openConfigWithFilter = (filter = '') => {
    setConfigFilter(filter);
    setActiveSection('config');
  };

  return (
    <div className="flex-1 min-h-0 flex flex-col bg-[#121411] text-[#e8ece1] overflow-hidden select-text">
      <header className="mc-page-header border-b-4 border-[#10120f] shadow-md">
        <div className="flex items-center gap-3">
          <div className="w-8 h-8 bg-[#447a32] border-2 border-black flex items-center justify-center shadow-inner text-white">
            <Settings size={18} />
          </div>
          <div>
            <h1 className="ui-panel-title">系统管理</h1>
            <div className="text-xs text-[#8e9988] font-mono-code">
              平台级系统配置、版本元数据目录、Bridge 验证、基础缓存与全局数据管理
            </div>
          </div>
        </div>

        <button
          type="button"
          onClick={onLogout}
          disabled={loggingOut}
          className="ui-btn ml-auto shrink-0"
          aria-label="退出登录"
          title="退出登录"
        >
          <LogOut size={14} />
          <span className="workspace-action-label">退出登录</span>
        </button>
        <button type="button" onClick={onBack} className="ui-btn shrink-0" title="返回工作区">
          <ArrowLeft size={14} /> 返回
        </button>
      </header>

      {/* 页面主体：左侧子菜单 + 右侧内容区（内容区独立滚动） */}
      <div className="flex-1 min-h-0 flex flex-col min-[900px]:flex-row overflow-hidden">
        <nav
          className="flex flex-row min-[900px]:flex-col min-[900px]:w-64 shrink-0 bg-[#1b1e19] border-b-2 min-[900px]:border-b-0 min-[900px]:border-r-2 border-black overflow-x-auto min-[900px]:overflow-x-visible min-[900px]:overflow-y-auto mc-scrollbar"
          aria-label="系统管理子菜单"
        >
          {ADMIN_SECTIONS.map((section) => {
            const Icon = section.icon;
            const isActive = activeSection === section.id;
            const showPulse = section.id === 'metadata' && metadataSyncing;
            return (
              <button
                key={section.id}
                type="button"
                onClick={() => {
                  if (section.id === 'config') setConfigFilter('');
                  setActiveSection(section.id);
                }}
                aria-current={isActive ? 'page' : undefined}
                className={`flex shrink-0 items-center gap-2.5 px-3 py-2.5 text-left border-l-4 whitespace-nowrap min-[900px]:whitespace-normal transition-colors ${
                  isActive
                    ? 'border-[#55ff55] bg-[#20241e] text-[#55ff55]'
                    : 'border-transparent text-[#a4ad9f] hover:text-white hover:bg-[#20241e]'
                }`}
              >
                <Icon size={16} className="shrink-0" />
                <span className="flex flex-col min-w-0 flex-1">
                  <span className="font-semibold text-[13px] flex items-center gap-1.5">
                    <span>{section.label}</span>
                    {showPulse && (
                      <span
                        className="w-2 h-2 rounded-full bg-[#55ff55] animate-pulse shrink-0"
                        title="元数据同步进行中"
                      />
                    )}
                  </span>
                  <span className="hidden min-[900px]:block text-xs font-mono-code text-[#717d6b]">
                    {section.description}
                  </span>
                </span>
              </button>
            );
          })}
        </nav>

        <div className="flex-1 min-w-0 min-h-0 overflow-y-auto mc-scrollbar bg-[#242823]">
          {activeSection === 'config' && (
            <ConfigSection key={`cfg:${configFilter}`} initialFilter={configFilter} />
          )}
          {activeSection === 'metadata' && (
            <ServerMetadataSection
              tasks={tasks}
              onOpenConfig={openConfigWithFilter}
              onOpenFoundationCache={() => setActiveSection('foundation')}
            />
          )}
          {activeSection === 'bridge' && (
            <CompatibilitySection
              onOpenCache={() => setActiveSection('foundation')}
              onOpenMetadata={() => setActiveSection('metadata')}
            />
          )}
          {activeSection === 'foundation' && <FoundationCacheSection />}
          {activeSection === 'data' && (
            <DataAdminSection
              onOpenSection={(section) => setActiveSection(section)}
            />
          )}
        </div>
      </div>
    </div>
  );
}
