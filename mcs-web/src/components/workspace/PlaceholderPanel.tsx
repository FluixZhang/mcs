import React from 'react';
import { Box } from 'lucide-react';

interface PlaceholderPanelProps {
  title: string;
  subtitle?: string;
  regions: string[];
}

/**
 * Consistent, honestly-labelled placeholder for workspace tabs that are not yet
 * wired to the backend. Each named region is an explicit empty slot — no fake
 * data and no unfinished-demo wording.
 */
export const PlaceholderPanel: React.FC<PlaceholderPanelProps> = ({ title, subtitle, regions }) => (
  <div className="mc-panel p-5" data-testid="workspace-placeholder">
    <div className="flex items-center gap-2 mb-1">
      <Box size={16} className="text-[#e5c158]" />
      <h2 className="font-pixel text-sm text-[#e5c158]">{title}</h2>
      <span className="text-[9px] font-pixel bg-[#121411] text-[#717d6b] px-1.5 py-0.5 border border-black">
        未接入
      </span>
    </div>
    <p className="text-[11px] font-mono-code text-[#8e9988] mb-4">
      {subtitle || '该模块尚未接入后端接口，以下区域等待填充，未展示任何占位数据。'}
    </p>
    <div className="grid gap-3 sm:grid-cols-2">
      {regions.map((region) => (
        <section key={region} className="border-2 border-black bg-[#1b1f19]">
          <div className="bg-[#171a15] px-3 py-2 border-b-2 border-black flex items-center gap-2">
            <span className="w-2 h-2 bg-[#5a6355] inline-block shrink-0" />
            <span className="font-pixel text-[10px] text-[#cdd6c6]">{region}</span>
          </div>
          <div className="px-3 py-6 text-center text-[10px] font-mono-code italic text-[#5f6958]">
            空区域 · 待接入
          </div>
        </section>
      ))}
    </div>
  </div>
);
