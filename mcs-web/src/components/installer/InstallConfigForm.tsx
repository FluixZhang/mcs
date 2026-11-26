import React, { useState } from 'react';
import { AlertTriangle, CheckCircle2, Cpu, FileArchive, Package } from 'lucide-react';
import { ModpackItem } from '../../types/installer';
import { ImportResult } from './ImportWorkflow';
import {
  MIN_SUPPORTED_MC_VERSION,
  isReleaseMcVersion,
  isSupportedMcVersion,
} from '../../utils/mc-version-policy';

// Backend-selected archive resource. The API agent defaults to a dedicated
// server pack file, then falls back to the pack's default file.
export interface SelectedResource {
  file_id?: string | number;
  filename?: string;
  size_bytes?: number;
  role?: 'server' | 'default' | string;
  selection_reason?: string;
}
// Keep the richer shape local to this form so ImportWorkflow stays untouched.
type ConfirmationResult = ImportResult & { resource?: SelectedResource | null };

// Information-only confirmation step.
// Every detected field (Java major, MC version, loader TYPE, pack version) is
// read-only and comes from the backend analysis. The instance display name and
// the suggested backend ID are editable; the server performs final collision
// validation. This wizard never collects runtime tuning options.
interface InstallConfirmationProps {
  sourceInstanceId?: string;
  importId?: string | null;
  result?: ConfirmationResult | null;
  pack?: ModpackItem | null;
  onOpenDetail?: () => void;
  baseInfo?: { name: string; mcVersion: string; loader: string; suggestedId?: string } | null;
  submitting?: boolean;
  submitError?: string | null;
  onSubmit?: (values: { name: string; instanceId: string; agreeEula: boolean; syncModInfo: boolean }) => void;
}

const providerLabel = (provider?: string): string => {
  if (!provider) return '服务端';
  const normalized = provider.toLowerCase().replace('_', '');
  if (normalized === 'curseforge') return 'CurseForge';
  if (normalized === 'modrinth') return 'Modrinth';
  if (normalized === 'local') return '本地文件';
  return provider;
};

const loaderLabel = (loader?: string): string => {
  if (!loader) return '未提供';
  // Only ever surface the loader family/type, never a precise build string.
  const family = loader.toLowerCase().replace('_', '').replace('-loader', '').match(/^(neoforge|forge|fabric|quilt|vanilla)/)?.[1] || loader.toLowerCase();
  const labels: Record<string, string> = { neoforge: 'NeoForge', forge: 'Forge', fabric: 'Fabric', quilt: 'Quilt', vanilla: 'Vanilla' };
  return labels[family] || family;
};

export const InstallConfirmation: React.FC<InstallConfirmationProps> = ({
  sourceInstanceId,
  importId,
  result,
  pack,
  onOpenDetail,
  baseInfo,
  submitting,
  submitError,
  onSubmit,
}) => {
  const isImport = !!result;
  const isBase = !isImport && !!baseInfo;
  const [name, setName] = useState(result?.name || pack?.name || baseInfo?.name || '');
  const [instanceId, setInstanceId] = useState(sourceInstanceId ? `${sourceInstanceId.slice(0, 56)}-upgrade` : result?.suggested_id || baseInfo?.suggestedId || '');
  const [agreeEula, setAgreeEula] = useState(false);
  const [syncModInfo, setSyncModInfo] = useState(true);
  const [nameError, setNameError] = useState('');
  const [idError, setIdError] = useState('');
  const [eulaError, setEulaError] = useState('');

  const iconUrl = result?.source?.icon_url || pack?.iconUrl;
  const title = result?.name || pack?.name || baseInfo?.name || '未命名整合包';
  const sourceText = result?.source?.provider ? providerLabel(result.source.provider) : pack?.provider ? providerLabel(pack.provider) : isImport ? '本地文件导入' : '服务端';
  const mcVersion = result?.mc_version || baseInfo?.mcVersion || '';
  const loader = result?.loader || baseInfo?.loader || '';
  const packVersion = result?.pack_version || '';
  const javaMajor = typeof result?.java_major === 'number' ? result.java_major : null;
  // The base endpoint resolves the Java runtime server-side, so the wizard must
  // never surface a fabricated number for base installations.
  const javaText = isBase ? '自动选择' : javaMajor != null ? `Java ${javaMajor}` : '未提供';
  const warnings = result?.warnings?.filter(Boolean) ?? [];
  const dependencyCount = Array.isArray(result?.dependencies) ? result!.dependencies!.length : null;
  const resource = result?.resource ?? null;
  const resourceRole = resource?.role === 'server' ? 'server' : 'default';

  // The release version the user selected is authoritative; the archive's own
  // declared version is only surfaced when it genuinely differs.
  const archiveVersion = result?.archive_version && result.archive_version !== packVersion ? result.archive_version : null;
  const handleSubmit = (event: React.FormEvent) => {
    event.preventDefault();
    let valid = true;
    const trimmedName = name.trim();
    if (!trimmedName || trimmedName.length > 200 || /[\u0000-\u001f\u007f]/.test(trimmedName)) {
      setNameError('请输入 1–200 个字符的实例显示名称');
      valid = false;
    }
    const trimmedId = instanceId.trim();
    if (!/^[A-Za-z0-9_-]{1,64}$/.test(trimmedId)) {
      setIdError('实例 ID 仅支持 1–64 位字母、数字、连字符或下划线');
      valid = false;
    }
    if (trimmedId === sourceInstanceId) { setIdError('新实例不能使用原实例 ID'); valid = false; }
    if (!agreeEula) {
      setEulaError('需确认同意 Minecraft 最终用户许可协议 (EULA) 后方可安装');
      valid = false;
    }
    if (!valid) return;
    onSubmit?.({ name: trimmedName, instanceId: trimmedId, agreeEula, syncModInfo: !isBase && syncModInfo });
  };

  const isLegacyMc = Boolean(mcVersion && isReleaseMcVersion(mcVersion) && !isSupportedMcVersion(mcVersion));

  const readOnlyFields: [string, React.ReactNode][] = [
    ...(isBase
      ? []
      : ([['整合包版本', <>{packVersion || '未提供'}{archiveVersion && <span className="block text-xs font-normal text-[#8e9988] mt-1">包内声明版本：{archiveVersion}</span>}</>]] as [string, React.ReactNode][])),
    [
      'Minecraft 版本',
      mcVersion ? (
        <span className="inline-flex flex-wrap items-center gap-1.5">
          <span>{mcVersion}</span>
          {isLegacyMc && (
            <span
              className="px-1.5 py-0.5 border border-[#5a4a1e] bg-[#241f10] text-[10px] font-normal font-mono-code text-[#e5c158]"
              title={`MC ${mcVersion} 低于 ${MIN_SUPPORTED_MC_VERSION}，实例可正常安装运行；Bridge 需手动选择`}
            >
              &lt; {MIN_SUPPORTED_MC_VERSION} · 仅手动 Bridge
            </span>
          )}
        </span>
      ) : (
        '未提供'
      ),
    ],
    ['加载器类型', loaderLabel(loader)],
  ];

  return (
    <section className="max-w-5xl mx-auto space-y-6 py-2 sm:py-5" data-testid="install-confirmation">
      <div className="flex items-center gap-3">
        <CheckCircle2 size={26} className="text-[#80bf62]" />
        <div>
          <h3 className="text-xl font-bold">信息确认</h3>
        </div>
      </div>

      <div className="border-2 border-black bg-[#222a1d]">
        <button
          type="button"
          disabled={!pack}
          onClick={onOpenDetail}
          className="w-full text-left p-5 sm:p-7 flex items-start gap-5 hover:bg-[#293322] disabled:hover:bg-transparent disabled:cursor-default"
        >
          {iconUrl ? (
            <img src={iconUrl} alt="" className="w-20 h-20 sm:w-24 sm:h-24 object-cover border-2 border-black shrink-0" />
          ) : (
            <div className="w-20 h-20 sm:w-24 sm:h-24 bg-[#26351f] border-2 border-black grid place-items-center shrink-0">
              <Package size={32} className="text-[#80bf62]" />
            </div>
          )}
          <div className="min-w-0 flex-1">
            <span className="text-xs text-[#a4dd87]">{sourceText}{result?.format ? ` · ${result.format}` : ''}</span>
            <h4 className="text-lg sm:text-2xl font-bold mt-2 break-words">{title}</h4>
            {result?.mod_count != null && (
              <p className="text-xs text-[#a2ae99] mt-3">{result.mod_count} 个模组文件{dependencyCount != null ? ` · 依赖清单 ${dependencyCount} 项` : ''}</p>
            )}
            {pack && <p className="text-xs text-[#90bc76] mt-3">查看介绍与模组清单 →</p>}
          </div>
        </button>

        <dl className={`grid border-t-2 border-black bg-[#181e15] ${isBase ? 'sm:grid-cols-2' : 'sm:grid-cols-3'}`}>
          {readOnlyFields.map(([label, value]) => (
            <div key={label} className="p-5 sm:p-6 border-b sm:border-b-0 sm:border-r border-[#323b2c] last:border-0">
              <dt className="text-xs text-[#8e9988]">{label}</dt>
              <dd className="text-sm font-bold text-[#dce8d2] mt-2 break-words">{value}</dd>
            </div>
          ))}
        </dl>

        <div className="px-5 sm:px-7 py-4 border-t border-[#323b2c] flex flex-wrap items-center gap-x-6 gap-y-2 text-xs">
          <span className="flex items-center gap-2 text-[#8e9988]">
            <Cpu size={14} className="text-[#e5c158]" />
            Java：
            <strong className="text-[#a4dd87]">{javaText}</strong>
          </span>
        </div>

        {isImport && resource?.filename && (
          <div className="px-5 sm:px-7 py-4 border-t border-[#323b2c] flex flex-wrap items-center gap-x-3 gap-y-2 text-xs" data-testid="selected-resource">
            <FileArchive size={14} className="text-[#a4dd87]" />
            <span className="text-[#8e9988]">安装资源：</span>
            <strong className="text-[#dce8d2] break-all" title={resource.selection_reason}>{resource.filename}</strong>
            {typeof resource.size_bytes === 'number' && resource.size_bytes > 0 && <span className="text-[#6f7a68]">{(resource.size_bytes / 1048576).toFixed(1)} MB</span>}
            <span className={`px-2 py-0.5 border ${resourceRole === 'server' ? 'border-[#3f6b32] bg-[#1f3319] text-[#87cf69]' : 'border-[#6b542b] bg-[#241f14] text-[#e5c158]'}`}>
              {resourceRole === 'server' ? '服务端包（优先）' : '默认包（回退资源）'}
            </span>
          </div>
        )}
      </div>

      {warnings.length > 0 && (
        <div role="alert" className="border-2 border-[#6b542b] bg-[#241f14] p-4 text-sm text-[#edcf90] space-y-2">
          <div className="flex items-center gap-2 font-bold">
            <AlertTriangle size={16} className="text-[#e5c158]" />
            后端提示
          </div>
          <ul className="list-disc pl-5 space-y-1">
            {warnings.map((warning, index) => (
              <li key={index} className="break-words">{warning}</li>
            ))}
          </ul>
        </div>
      )}

      {isImport || isBase ? (
        <form onSubmit={handleSubmit} className="border-2 border-black bg-[#1b2118] p-5 sm:p-7 space-y-5" data-testid="import-confirm-form">
          <div className="grid sm:grid-cols-2 gap-5">
            <label className="block">
              <span className="mc-form-label mb-2">实例显示名称</span>
              <input
                type="text"
                data-testid="instance-name-input"
                value={name}
                maxLength={200}
                onChange={(event) => { setName(event.target.value); setNameError(''); }}
                className="mc-input w-full py-2 px-3 !text-sm"
              />
              {nameError && <span role="alert" className="block text-xs text-[#ff9e88] mt-2">{nameError}</span>}
            </label>
            <label className="block">
              <span className="mc-form-label mb-2">实例 ID</span>
              <input
                type="text"
                data-testid="instance-id-input"
                value={instanceId}
                maxLength={64}
                onChange={(event) => { setInstanceId(event.target.value); setIdError(''); }}
                className="mc-input w-full py-2 px-3 !text-sm font-mono-code"
              />
              {idError ? (
                <span role="alert" className="block text-xs text-[#ff9e88] mt-2">{idError}</span>
              ) : (
                <span className="block text-[11px] text-[#6f7a68] mt-2">最终由服务端校验 ID 是否冲突</span>
              )}
            </label>
          </div>

          {!isBase && <label className="flex items-center gap-3 cursor-pointer select-none">
            <input type="checkbox" checked={syncModInfo} onChange={(event) => setSyncModInfo(event.target.checked)} disabled={submitting} className="h-4 w-4 accent-[#80bf62]" />
            <span className="text-xs text-[#b8c2b3]">安装后同步模组信息</span>
          </label>}
          <label className="flex items-start gap-3 cursor-pointer select-none">
            <input
              type="checkbox"
              data-testid="eula-checkbox"
              checked={agreeEula}
              onChange={(event) => { setAgreeEula(event.target.checked); setEulaError(''); }}
              className="mt-0.5 h-4 w-4 accent-[#80bf62]"
            />
            <span className="text-xs leading-5 text-[#b8c2b3]">
              我同意 Minecraft 最终用户许可协议 (EULA)。
            </span>
          </label>
          {eulaError && <span role="alert" className="block text-xs text-[#ff9e88]">{eulaError}</span>}

          {submitError && (
            <div role="alert" className="border border-[#6b2b2b] bg-[#241717] p-3 text-sm text-[#f0b0b0] break-words">
              {submitError}
            </div>
          )}

          <div className="flex items-center justify-end gap-3">
            <button
              type="submit"
              disabled={submitting || !(isImport ? importId : isBase)}
              className="ui-btn mc-btn mc-btn-green"
            >
              <CheckCircle2 size={15} />
              <span>{submitting ? '正在提交…' : sourceInstanceId ? '确认新建实例' : '确认安装'}</span>
            </button>
          </div>
        </form>
      ) : (
        <div role="alert" className="border-2 border-[#4a4433] bg-[#221f17] p-5 text-sm text-[#d9cfae] flex items-start gap-3">
          <AlertTriangle size={18} className="shrink-0 mt-0.5 text-[#e5c158]" />
          <span>暂无可确认的安装信息，请返回上一步重新选择版本。</span>
        </div>
      )}
    </section>
  );
};
