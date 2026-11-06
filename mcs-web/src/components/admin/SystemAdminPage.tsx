import { useState } from 'react';
import { ArrowLeft, ExternalLink, HardDrive, Settings, ShieldCheck, Wrench } from 'lucide-react';

import { BridgeFilesSection } from '../workspace/BridgeFilesPanel';
import { ConfigSection } from '../workspace/ConfigPanel';
import { DataAdminSection } from './DataAdminSection';

/**
 * Full-page 系统管理 view.
 *
 * This replaces the old top-right admin identity card plus its two modal
 * dialogs: the global/system configuration and the bridge artifact file
 * manager are now in-page sections selected from the left submenu. The page
 * owns its own header (with the admin identity and a 返回 button) so it can
 * replace the workspace header entirely while it is open.
 */
interface SystemAdminPageProps {
  onBack: () => void;
}

type AdminSectionId = 'config' | 'bridge' | 'data';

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
];

export function SystemAdminPage({ onBack }: SystemAdminPageProps) {
  const [activeSection, setActiveSection] = useState<AdminSectionId>('config');

  return (
    <div className="flex-1 min-h-0 flex flex-col bg-[#121411] text-[#e8ece1] overflow-hidden">
      {/* 页面头：替换工作区头部，左为标题，右为管理员身份 + 返回 */}
      <header className="bg-[#242823] border-b-4 border-[#10120f] shadow-md px-4 py-3 flex flex-wrap items-center justify-between gap-4 shrink-0">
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

        <div className="flex items-center gap-3">
          {/* Mini-Auth 管理员身份（自旧右上角身份卡迁移至此） */}
          <div className="flex items-center gap-2 bg-[#1b1f19] px-2.5 py-1 border border-[#3b4238]">
            <ShieldCheck size={16} className="text-[#e5c158]" />
            <div className="text-left">
              <div className="text-[11px] font-pixel text-[#e8ece1]">admin</div>
              <div className="text-[9px] text-[#6eb553] font-mono-code">MCS Administrator</div>
            </div>
            <a
              href="https://auth.kczhang.x"
              target="_blank"
              rel="noreferrer"
              className="text-[#9aa495] hover:text-white ml-1"
              title="Mini-Auth 认证中心"
            >
              <ExternalLink size={12} />
            </a>
          </div>

          {/* 返回工作区 */}
          <button
            type="button"
            onClick={onBack}
            className="mc-panel-sub px-3 py-1.5 border-2 border-black flex items-center gap-1.5 text-[10px] font-pixel text-[#e8ece1] hover:text-white hover:border-[#55ff55] transition-colors"
            title="返回工作区"
          >
            <ArrowLeft size={13} /> 返回
          </button>
        </div>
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
        </div>
      </div>
    </div>
  );
}
