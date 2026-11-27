import React from 'react';
import { Package } from 'lucide-react';
import { clientDisableFinding, environment, installedVersion, servicePolicy } from '../modAnalysis';
import { platformLabel, type Mod } from './modsTypes';

export function ModEnvironment({ mod }: { mod: Mod }) {
  const note = servicePolicy(mod);
  return (
    <span className="inline-flex flex-col items-start gap-1 whitespace-nowrap">
      <span>{environment(mod)}</span>
      {note && note !== clientDisableFinding && (
        <span className="text-[11px] text-[#c5b795]">{note}</span>
      )}
    </span>
  );
}

// Only use the authenticated local asset URL already supplied by the inventory.
export const ModIcon: React.FC<{ mod?: Pick<Mod, 'icon_url'>; large?: boolean }> = ({
  mod,
  large = false,
}) => {
  const src =
    mod?.icon_url && /^\/api\/instances\/[A-Za-z0-9_-]+\/mod-assets\/[A-Za-z0-9._-]+$/.test(mod.icon_url)
      ? mod.icon_url
      : undefined;
  return (
    <span
      aria-hidden="true"
      className={`relative flex shrink-0 items-center justify-center overflow-hidden border-2 border-black bg-[#151813] text-[#718465] ${
        large ? 'h-16 w-16 sm:h-24 sm:w-24' : 'h-10 w-10'
      }`}
    >
      <Package size={large ? 32 : 22} />
      {src && (
        <img
          key={src}
          src={src}
          alt=""
          className="absolute inset-0 h-full w-full object-contain"
          onError={event => {
            event.currentTarget.style.display = 'none';
          }}
        />
      )}
    </span>
  );
};

export const ModHeading: React.FC<{ mod: Mod; provider?: string }> = ({ mod, provider }) => (
  <div className="flex items-start gap-4 sm:gap-6">
    <ModIcon mod={mod} large />
    <div className="min-w-0 flex-1">
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-mono-code text-[10px] uppercase tracking-wider text-[#8e9988]">
          {provider
            ? platformLabel(provider)
            : mod.platforms.map(item => platformLabel(item.provider)).join(' / ') || '本地模组'}
        </span>
        {mod.archive_kind === 'loader_library' && (
          <span
            className="border border-[#35535c] bg-[#19262b] px-1.5 py-0.5 font-mono-code text-[10px] text-[#93d2df] cursor-help"
            title="由归档内 FMLModType 声明识别，不是普通 mods.toml 模组"
          >
            加载器运行库
          </span>
        )}
      </div>
      <h3 className="mt-2 break-words font-pixel text-base leading-relaxed text-[#e5c158] sm:text-xl">
        {mod.name || mod.file}
      </h3>
      <p className="mt-3 max-w-3xl whitespace-pre-wrap break-words text-sm leading-6 text-[#bdc7b7]">
        {mod.description || '该模组暂未提供摘要。'}
      </p>
      <div className="mt-4 flex flex-wrap gap-x-4 gap-y-1 font-mono-code text-xs text-[#96a58c]">
        <span className="break-all">版本 {installedVersion(mod) || '未声明'}</span>
        <ModEnvironment mod={mod} />
        <span>{mod.enabled ? '已启用' : '已停用'}</span>
      </div>
    </div>
  </div>
);
