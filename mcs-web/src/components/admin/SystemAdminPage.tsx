import { useState } from 'react';
import { ArrowLeft, Grid3X3, HardDrive, Settings, Wrench } from 'lucide-react';

import { BridgeFilesSection } from '../workspace/BridgeFilesPanel';
import { ConfigSection } from '../workspace/ConfigPanel';
import { CompatibilitySection } from './CompatibilitySection';
import { DataAdminSection } from './DataAdminSection';

interface SystemAdminPageProps {
  onBack: () => void;
}

type AdminSectionId = 'config' | 'bridge' | 'data' | 'compatibility';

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
    description: '系统 / 全局配置中心（服务端）',
    icon: Settings,
  },
  {
    id: 'bridge',
    label: 'Bridge 文件',
    description: '已导入的桥接模组构建（CAS）',
    icon: Wrench,
  },
  {
    id: 'data',
    label: '数据管理',
    description: '浏览并安全清理后端全局数据区域',
    icon: HardDrive,
  },
  {
    id: 'compatibility',
    label: '功能兼容矩阵',
    description: '按 MC 版本比较各加载器的实例功能',
    icon: Grid3X3,
  },
];

export function SystemAdminPage({ onBack }: SystemAdminPageProps) {
  const [activeSection, setActiveSection] = useState<AdminSectionId>('config');

  return (
    <div className="flex-1 min-h-0 flex flex-col bg-[#121411] text-[#e8ece1] overflow-hidden">
      <header className="mc-page-header border-b-4 border-[#10120f] shadow-md">
        <div className="flex items-center gap-3">
          <div className="w-8 h-8 bg-[#447a32] border-2 border-black flex items-center justify-center shadow-inner text-white">
            <Settings size={18} />
          </div>
          <div>
            <div className="font-pixel text-sm text-[#e5c158]">系统管理</div>
            <div className="text-[11px] text-[#8e9988] font-mono-code">
              平台级系统配置、Bridge 构建文件与全局数据管理（非实例级服务配置）
            </div>
          </div>
        </div>

        <button type="button" onClick={onBack} className="ui-btn ml-auto shrink-0" title="返回工作区">
          <ArrowLeft size={14} /> 返回
        </button>
      </header>

      {/* 页面主体：窄左侧子菜单 + 右侧内容区（内容区独立滚动） */}
      <div className="flex-1 min-h-0 flex flex-col min-[900px]:flex-row overflow-hidden">
        <nav
          className="flex flex-row min-[900px]:flex-col min-[900px]:w-60 shrink-0 bg-[#1b1e19] border-b-2 min-[900px]:border-b-0 min-[900px]:border-r-2 border-black overflow-x-auto min-[900px]:overflow-x-visible min-[900px]:overflow-y-auto mc-scrollbar"
          aria-label="系统管理子菜单"
        >
          {ADMIN_SECTIONS.map((section) => {
            const Icon = section.icon;
            const isActive = activeSection === section.id;
            return (
              <button
                key={section.id}
                type="button"
                onClick={() => setActiveSection(section.id)}
                aria-current={isActive ? 'page' : undefined}
                className={`flex items-center gap-2.5 px-3 py-2.5 text-left border-l-4 whitespace-nowrap min-[900px]:whitespace-normal transition-colors ${
                  isActive
                    ? 'border-[#55ff55] bg-[#20241e] text-[#55ff55]'
                    : 'border-transparent text-[#a4ad9f] hover:text-white hover:bg-[#20241e]'
                }`}
              >
                <Icon size={16} className="shrink-0" />
                <span className="flex flex-col">
                  <span className="font-pixel text-[11px]">{section.label}</span>
                  <span className="hidden min-[900px]:block text-[9px] font-mono-code text-[#717d6b]">
                    {section.description}
                  </span>
                </span>
              </button>
            );
          })}
        </nav>

        <div className="flex-1 min-w-0 min-h-0 overflow-y-auto mc-scrollbar">
          {activeSection === 'config' && <ConfigSection />}
          {activeSection === 'bridge' && <BridgeFilesSection />}
          {activeSection === 'data' && <DataAdminSection />}
          {activeSection === 'compatibility' && <CompatibilitySection />}
        </div>
      </div>
    </div>
  );
}
