import React, { useState, useEffect } from 'react';
import { InstallTargetType } from '../../types/installer';
import { 
  fetchOfficialMcVersions, 
  fetchRecommendedJava,
  fetchLoaderVersions, 
  RemoteGameVersion 
} from '../../data/remote-versions';
import { Check, ShieldAlert, Cpu, RefreshCw, Globe, HelpCircle } from 'lucide-react';

interface BaseLoaderPickerProps {
  targetType: InstallTargetType;
  mcVersion: string;
  loaderVersion?: string;
  onChange: (updates: { mcVersion: string; loaderVersion?: string; javaMajor?: number }) => void;
}

export const BaseLoaderPicker: React.FC<BaseLoaderPickerProps> = ({
  targetType,
  mcVersion,
  loaderVersion,
  onChange,
}) => {
  const [mcVersions, setMcVersions] = useState<RemoteGameVersion[]>([]);
  const [loadingMc, setLoadingMc] = useState(false);
  const [availableLoaderVersions, setAvailableLoaderVersions] = useState<string[]>([]);
  const [loadingLoader, setLoadingLoader] = useState(false);
  const [currentJava, setCurrentJava] = useState<number | undefined>(undefined);

  // 1. 首次加载实时拉取 Mojang 官方发行版列表 (不自动默认选中)
  useEffect(() => {
    let active = true;
    setLoadingMc(true);
    fetchOfficialMcVersions()
      .then((releases) => {
        if (!active) return;
        setMcVersions(releases);
      })
      .finally(() => {
        if (active) setLoadingMc(false);
      });
    return () => { active = false; };
  }, []);

  // 2. 当用户主动选择 mcVersion 时，向后端查询该版本对应的 Java 主版本。
  // 后端是唯一来源：仅上报后端返回值，无值时不发送任何本地推断。
  useEffect(() => {
    if (!mcVersion) {
      setCurrentJava(undefined);
      return;
    }
    let active = true;
    setCurrentJava(undefined);
    fetchRecommendedJava(mcVersion).then((javaVer) => {
      if (!active) return;
      setCurrentJava(javaVer);
      onChange({
        mcVersion,
        loaderVersion,
        ...(javaVer != null ? { javaMajor: javaVer } : {}),
      });
    });
    return () => { active = false; };
  }, [mcVersion]);

  // 3. 当 mcVersion 或 targetType 变动时，实时拉取对应 Loader (NeoForge / Forge / Fabric) 的版本列表
  useEffect(() => {
    if (!mcVersion) {
      setAvailableLoaderVersions([]);
      return;
    }

    if (targetType === 'neoforge' || targetType === 'forge' || targetType === 'fabric') {
      let active = true;
      setLoadingLoader(true);
      fetchLoaderVersions(targetType, mcVersion)
        .then((versions) => {
          if (!active) return;
          setAvailableLoaderVersions(versions);
        })
        .finally(() => {
          if (active) setLoadingLoader(false);
        });
      return () => { active = false; };
    } else if (targetType === 'vanilla') {
      setAvailableLoaderVersions(['official-vanilla']);
      onChange({
        mcVersion,
        loaderVersion: 'official-vanilla',
        ...(currentJava != null ? { javaMajor: currentJava } : {}),
      });
    }
  }, [mcVersion, targetType]);

  return (
    <div className="space-y-4">
      {/* 实时源与指示信息栏 */}
      <div className="bg-[#1e231c] border-2 border-[#10120f] p-3 text-xs flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <span className="w-2.5 h-2.5 bg-[#55ff55] inline-block shadow-inner" />
          <span className="text-[#e2e8dd] font-mono-code flex items-center gap-1.5">
            目标架构: <strong className="text-[#55ff55] uppercase">{targetType}</strong>
            <span className="text-[10px] text-[#8e9988] bg-[#121511] px-1.5 py-0.5 border border-[#2b3327] flex items-center gap-1">
              <Globe size={11} className="text-[#3b82f6]" />
              官方源实时拉取与动态校验
            </span>
          </span>
        </div>
        <div className="flex items-center gap-1.5 text-[#a8b3a0] font-mono-code text-[11px]">
          <Cpu size={13} className="text-[#e5c158]" />
          <span>
            官方指定运行时: {currentJava != null ? (
              <strong className="text-[#55ff55]">Java {currentJava}</strong>
            ) : mcVersion ? (
              <span className="text-[#7d8677] italic">Java 由后端在安装时确定</span>
            ) : (
              <span className="text-[#7d8677] italic">（请先选择 MC 版本）</span>
            )}
          </span>
        </div>
      </div>

      <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
        {/* Minecraft 官方正式版列表 (Mojang 实时) */}
        <div className="space-y-1.5">
          <div className="flex items-center justify-between text-[11px] font-pixel text-[#a4ad9f]">
            <span>1. MINECRAFT 游戏版本</span>
            {loadingMc && <RefreshCw size={12} className="animate-spin text-[#55ff55]" />}
          </div>

          {/* 选框上方清晰标明当前已选择的内容 */}
          <div className="bg-[#191d17] border border-black px-2.5 py-1 text-xs font-mono-code flex items-center justify-between">
            <span className="text-[#7d8777]">当前已选 MC:</span>
            {mcVersion ? (
              <span className="text-[#55ff55] font-bold flex items-center gap-1">
                <Check size={12} />
                <span>Minecraft {mcVersion}</span>
              </span>
            ) : (
              <span className="text-[#e5c158] italic flex items-center gap-1">
                <HelpCircle size={12} />
                <span>未选择 (请点击下方列表)</span>
              </span>
            )}
          </div>

          <div className="space-y-1 max-h-[220px] overflow-y-auto pr-1 mc-scrollbar border-2 border-black bg-[#151813] p-1.5">
            {mcVersions.map((meta) => {
              const isSelected = meta.id === mcVersion;
              return (
                <button
                  key={meta.id}
                  type="button"
                  onClick={() => onChange({ 
                    mcVersion: meta.id, 
                    loaderVersion: undefined, // 切换 MC 时清空 Loader 选中，交由用户显式选择
                  })}
                  className={`w-full text-left px-2.5 py-1.5 text-xs font-mono-code flex items-center justify-between transition-colors ${
                    isSelected
                      ? 'bg-[#3b5e28] text-white font-bold border border-[#6bb847]'
                      : 'text-[#c6d1bf] hover:bg-[#232920]'
                  }`}
                >
                  <div className="flex items-center gap-2">
                    {isSelected ? <Check size={12} className="text-[#55ff55]" /> : <span className="w-3" />}
                    <span>Minecraft {meta.id}</span>
                  </div>
                  {isSelected && currentJava != null && (
                    <span className="text-[10px] text-[#55ff55]">
                      Java {currentJava}
                    </span>
                  )}
                </button>
              );
            })}
          </div>
        </div>

        {/* Loader 独立构建版本选择 (NeoForge / Forge / Fabric 实时拉取) */}
        <div className="space-y-1.5">
          <div className="flex items-center justify-between text-[11px] font-pixel text-[#a4ad9f]">
            <span>2. {targetType.toUpperCase()} 构建版本</span>
            {loadingLoader && <RefreshCw size={12} className="animate-spin text-[#55ff55]" />}
          </div>

          {/* 选框上方清晰标明当前已选择的内容 */}
          <div className="bg-[#191d17] border border-black px-2.5 py-1 text-xs font-mono-code flex items-center justify-between">
            <span className="text-[#7d8777]">当前已选 Loader:</span>
            {targetType === 'vanilla' ? (
              <span className="text-[#55ff55] font-bold">Mojang 官方 Server.jar</span>
            ) : loaderVersion ? (
              <span className="text-[#55ff55] font-bold flex items-center gap-1">
                <Check size={12} />
                <span>{loaderVersion}</span>
              </span>
            ) : (
              <span className="text-[#e5c158] italic flex items-center gap-1">
                <HelpCircle size={12} />
                <span>未选择 (请点击下方构建)</span>
              </span>
            )}
          </div>

          {!mcVersion ? (
            <div className="bg-[#151813] border-2 border-black p-4 text-xs text-[#7d8777] font-mono-code flex flex-col items-center justify-center gap-1 h-[220px]">
              <HelpCircle size={20} className="text-[#555f4f]" />
              <span>请先在左侧选择目标 Minecraft 版本</span>
            </div>
          ) : targetType === 'vanilla' ? (
            <div className="bg-[#151813] border-2 border-black p-4 text-xs text-[#a2ae9d] font-mono-code flex flex-col justify-center h-[220px]">
              <div className="text-[#55ff55] font-bold mb-1">官方正版 Mojang 原版服务端</div>
              <p className="text-[11px] leading-relaxed text-[#7e8a78]">
                已选定 Minecraft {mcVersion}，{currentJava != null ? (
                  <>官方元数据中指定使用 <strong>Java {currentJava}</strong> 运行，安装器将自动获取对应的 <code>server.jar</code>。</>
                ) : (
                  <>运行时 Java 版本由后端在安装时确定，安装器将自动获取对应的 <code>server.jar</code>。</>
                )}
              </p>
            </div>
          ) : loadingLoader ? (
            <div className="bg-[#151813] border-2 border-black p-6 flex flex-col items-center justify-center gap-2 h-[220px] text-xs text-[#8e9988] font-mono-code">
              <RefreshCw size={20} className="animate-spin text-[#e5c158]" />
              <span>正在从 {targetType.toUpperCase()} 官方源实时拉取适配版本...</span>
            </div>
          ) : availableLoaderVersions.length > 0 ? (
            <div className="space-y-1 max-h-[220px] overflow-y-auto pr-1 mc-scrollbar border-2 border-black bg-[#151813] p-1.5">
              {availableLoaderVersions.map((ver, idx) => {
                const isSelected = ver === loaderVersion;
                return (
                  <button
                    key={ver}
                    type="button"
                    onClick={() => onChange({ 
                      mcVersion, 
                      loaderVersion: ver, 
                      ...(currentJava != null ? { javaMajor: currentJava } : {}),
                    })}
                    className={`w-full text-left px-2.5 py-1.5 text-xs font-mono-code flex items-center justify-between transition-colors ${
                      isSelected
                        ? 'bg-[#405436] text-white font-bold border border-[#72b55b]'
                        : 'text-[#c6d1bf] hover:bg-[#232920]'
                    }`}
                  >
                    <div className="flex items-center gap-2">
                      {isSelected ? <Check size={12} className="text-[#55ff55]" /> : <span className="w-3" />}
                      <span>{ver}</span>
                    </div>
                    {idx === 0 && (
                      <span className="text-[9px] bg-[#23351d] text-[#6feb52] px-1 py-0.2 border border-[#406830]">
                        LATEST
                      </span>
                    )}
                  </button>
                );
              })}
            </div>
          ) : (
            <div className="bg-[#241a1a] border-2 border-[#5c2424] p-4 text-xs text-[#e08989] font-mono-code flex items-start gap-2.5 h-[220px]">
              <ShieldAlert size={18} className="shrink-0 mt-0.5 text-[#ff5555]" />
              <div>
                <div className="font-bold text-[#ff8080]">{targetType.toUpperCase()} 暂无该版本适配</div>
                <div className="text-[11px] mt-1.5 leading-relaxed text-[#b57272]">
                  官方发布源中未检测到支持 Minecraft <strong>{mcVersion}</strong> 的正式构建包。
                  <br />
                  （请在左侧切换至支持的 Minecraft 游戏版本）。
                </div>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
