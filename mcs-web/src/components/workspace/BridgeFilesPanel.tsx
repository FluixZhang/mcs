import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { ArtifactTargetsDialog } from '../admin/ArtifactTargetsDialog';
import {
  exportBridgeBundle,
  importBridgeBundle,
  type BundleImportMode,
} from '../admin/bridgeValidation';
import { WorkspaceDialog } from './WorkspaceDialog';
import type { ReactNode } from 'react';
import {
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Download,
  Loader2,
  RefreshCw,
  Search,
  Sparkles,
  Trash2,
  Upload,
  Wrench,
} from 'lucide-react';

/** One imported bridge build as returned by `GET /api/bridge/artifacts`. */
export interface BridgeArtifact {
  artifact_id: string;
  bridge_version: string;
  verification_required?: boolean;
  protocol: number;
  loader: string;
  mc_versions: string[];
  loader_versions: string[];
  java_major: number;
  sha256: string;
  size: number;
  file: string;
}

export type ArtifactCompatSummary = { direct: number; optimistic: number };

type LoadState = 'loading' | 'ready' | 'error';

const ENDPOINT = '/api/bridge/artifacts';

function parseArtifact(raw: unknown): BridgeArtifact | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const artifactId = typeof record.artifact_id === 'string' ? record.artifact_id : '';
  if (!artifactId) return null;
  const toNumber = (value: unknown): number => {
    if (typeof value === 'number' && Number.isFinite(value)) return value;
    const parsed = Number(value);
    return Number.isFinite(parsed) ? parsed : 0;
  };
  const toStringArray = (value: unknown): string[] =>
    Array.isArray(value) ? value.filter((item): item is string => typeof item === 'string') : [];
  return {
    artifact_id: artifactId,
    bridge_version: typeof record.bridge_version === 'string' ? record.bridge_version : '',
    verification_required: record.verification_required === true,
    protocol: toNumber(record.protocol),
    loader: typeof record.loader === 'string' ? record.loader : '',
    mc_versions: toStringArray(record.mc_versions),
    loader_versions: toStringArray(record.loader_versions),
    java_major: toNumber(record.java_major),
    sha256: typeof record.sha256 === 'string' ? record.sha256 : '',
    size: toNumber(record.size),
    file: typeof record.file === 'string' ? record.file : '',
  };
}

function formatSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '—';
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(1)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

const LOADER_BADGE: Record<string, string> = {
  fabric: 'bg-[#2c2a16] text-[#e5c158] border-[#7a6a1e]',
  forge: 'bg-[#241d2e] text-[#c9a0e0] border-[#6d4f8f]',
  neoforge: 'bg-[#152b31] text-[#7fd8ee] border-[#2f7f96]',
  quilt: 'bg-[#2c1a24] text-[#f0a0cc] border-[#9c4a74]',
  vanilla: 'bg-[#1c2a19] text-[#9fdf86] border-[#3f6b34]',
};
const LOADER_BADGE_DEFAULT = 'bg-[#20241e] text-[#b8c2b3] border-[#3b4238]';

function loaderBadgeClass(loader: string): string {
  return LOADER_BADGE[loader.trim().toLowerCase()] ?? LOADER_BADGE_DEFAULT;
}

function DetailField({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-0.5 sm:flex-row sm:gap-2">
      <span className="shrink-0 text-xs uppercase tracking-wider text-[#717d6b] sm:w-28">{label}</span>
      <span className="min-w-0 text-[#e2e8dd]">{children}</span>
    </div>
  );
}

export function BridgeFilesSection({
  onRemoved,
  embedded = false,
  targetStats,
}: {
  onRemoved?: () => void;
  embedded?: boolean;
  targetStats?: ReadonlyMap<string, ArtifactCompatSummary>;
} = {}) {
  const [artifacts, setArtifacts] = useState<BridgeArtifact[] | null>(null);
  const [loadState, setLoadState] = useState<LoadState>('loading');
  const [loadError, setLoadError] = useState('');
  const [filter, setFilter] = useState('');
  const [loaderFilter, setLoaderFilter] = useState<string>('all');
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [viewTargets, setViewTargets] = useState<BridgeArtifact | null>(null);
  const [exporting, setExporting] = useState(false);
  const [importing, setImporting] = useState(false);
  const [pendingImportFile, setPendingImportFile] = useState<File | null>(null);
  const [importMode, setImportMode] = useState<BundleImportMode>('merge');
  const importInputRef = useRef<HTMLInputElement | null>(null);
  const [confirmId, setConfirmId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [actionError, setActionError] = useState('');
  const [notice, setNotice] = useState('');

  const loadArtifacts = useCallback(async () => {
    setLoadState('loading');
    setLoadError('');
    try {
      const response = await fetch(`${ENDPOINT}?inventory=true`, { credentials: 'include' });
      if (!response.ok) {
        setLoadState('error');
        setLoadError(`HTTP ${response.status}`);
        return;
      }
      const body = (await response.json().catch(() => null)) as { artifacts?: unknown } | null;
      const list = Array.isArray(body?.artifacts) ? body!.artifacts : [];
      const parsed = list.map(parseArtifact).filter((item): item is BridgeArtifact => item !== null);
      setArtifacts(parsed);
      setLoadState('ready');
    } catch (err) {
      setLoadState('error');
      setLoadError(err instanceof Error ? err.message : '网络异常');
    }
  }, []);

  useEffect(() => {
    setFilter('');
    setLoaderFilter('all');
    setExpandedId(null);
    setConfirmId(null);
    setDeletingId(null);
    setActionError('');
    setNotice('');
    void loadArtifacts();
  }, [loadArtifacts]);

  const deleteArtifact = useCallback(
    async (artifactId: string) => {
      setDeletingId(artifactId);
      setActionError('');
      setNotice('');
      try {
        const response = await fetch(`${ENDPOINT}/${encodeURIComponent(artifactId)}`, {
          method: 'DELETE',
          headers: {
            Origin: window.location.origin,
            'X-MCS-Request': '1',
          },
          credentials: 'include',
        });
        if (response.ok) {
          const body = (await response.json().catch(() => null)) as { removed?: unknown } | null;
          const removed = body && typeof body.removed === 'boolean' ? body.removed : null;
          setConfirmId(null);
          setNotice(
            removed === false
              ? '服务端未找到该 Bridge 文件，已重新加载列表。'
              : '已删除 Bridge 文件。',
          );
          onRemoved?.();
          await loadArtifacts();
        } else if (response.status === 400) {
          setActionError('无效的 artifact id（HTTP 400）。');
        } else {
          const body = (await response.json().catch(() => null)) as { message?: unknown } | null;
          const message =
            body && typeof body.message === 'string' && body.message.trim() ? body.message : null;
          setActionError(message || `删除失败：HTTP ${response.status}`);
        }
      } catch (err) {
        setActionError(err instanceof Error ? err.message : '网络异常，删除未执行');
      } finally {
        setDeletingId(null);
      }
    },
    [loadArtifacts, onRemoved],
  );

  const filtered = useMemo(() => {
    if (!artifacts) return [];
    const query = filter.trim().toLowerCase();
    return artifacts.filter(artifact => {
      if (loaderFilter !== 'all' && artifact.loader.toLowerCase() !== loaderFilter) return false;
      if (!query) return true;
      return [artifact.artifact_id, artifact.loader, artifact.bridge_version, artifact.file, ...artifact.mc_versions]
        .join(' ')
        .toLowerCase()
        .includes(query);
    });
  }, [artifacts, filter, loaderFilter]);

  const handleExportBundle = useCallback(async () => {
    setExporting(true);
    setActionError('');
    setNotice('');
    try {
      const filename = await exportBridgeBundle();
      setNotice(`已导出工件与兼容性包：${filename}`);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : '导出失败');
    } finally {
      setExporting(false);
    }
  }, []);

  const handleImportFile = useCallback(
    async (file: File, mode: BundleImportMode) => {
      setImporting(true);
      setActionError('');
      setNotice('');
      try {
        const report = await importBridgeBundle(file, mode);
        const parts: string[] = [];
        if (mode === 'overwrite') {
          parts.push(
            `已清除旧工件 ${report.artifacts_removed ?? 0}、旧关联 ${report.evidence_removed ?? 0}`,
          );
        }
        parts.push(
          `新增工件 ${report.artifacts_imported}（跳过 ${report.artifacts_skipped}）`,
          `新增兼容记录 ${report.evidence_imported}（跳过 ${report.evidence_skipped}）`,
        );
        if (report.targets_registered > 0) {
          parts.push(`补充目录版本 ${report.targets_registered}`);
        }
        if (report.conflicts && report.conflicts.length > 0) {
          parts.push(`冲突跳过 ${report.conflicts.length} 项：${report.conflicts[0]}`);
        }
        setPendingImportFile(null);
        setNotice(`${mode === 'overwrite' ? '覆盖导入完成' : '导入完成'}：${parts.join('，')}。`);
        onRemoved?.();
        await loadArtifacts();
      } catch (err) {
        setActionError(err instanceof Error ? err.message : '导入失败');
      } finally {
        setImporting(false);
      }
    },
    [loadArtifacts, onRemoved],
  );

  const isDeleting = deletingId !== null;

  return (
    <div data-testid="bridge-files-panel" className="flex flex-col bg-[#242823] text-[#e8ece1]">
      {viewTargets && (
        <ArtifactTargetsDialog id={viewTargets.artifact_id} onClose={() => setViewTargets(null)} />
      )}
      {pendingImportFile && (
        <WorkspaceDialog
          title="导入 Bridge 工件包"
          onClose={() => { if (!importing) setPendingImportFile(null); }}
          footer={
            <>
              <button
                type="button"
                className="mc-btn mc-btn-gray ui-btn"
                disabled={importing}
                onClick={() => setPendingImportFile(null)}
              >
                取消
              </button>
              <button
                type="button"
                className={`mc-btn ui-btn ${importMode === 'overwrite' ? 'mc-btn-red' : 'mc-btn-green'}`}
                disabled={importing}
                onClick={() => void handleImportFile(pendingImportFile, importMode)}
              >
                {importing ? <Loader2 size={13} className="animate-spin" /> : <Upload size={13} />}
                <span>{importing ? '正在导入…' : importMode === 'overwrite' ? '确认覆盖导入' : '开始合并导入'}</span>
              </button>
            </>
          }
        >
          <div className="space-y-3 font-mono-code text-xs">
            <div className="border border-black bg-[#151813] px-3 py-2 text-[#e8ece1]">
              待导入文件：<strong>{pendingImportFile.name}</strong> ({formatSize(pendingImportFile.size)})
            </div>
            <div className="space-y-2">
              <label
                className={`flex gap-2.5 border p-2.5 cursor-pointer transition-colors ${
                  importMode === 'merge'
                    ? 'border-[#5fd4f0] bg-[#0f232b]'
                    : 'border-[#2a3124] bg-[#151813] hover:border-[#46543b]'
                }`}
              >
                <input
                  type="radio"
                  name="bridge-import-mode"
                  className="mt-0.5 accent-[#38a8c9] shrink-0"
                  checked={importMode === 'merge'}
                  disabled={importing}
                  onChange={() => setImportMode('merge')}
                />
                <div className="space-y-0.5">
                  <div className="font-semibold text-[#e8ece1]">增量合并模式（默认）</div>
                  <div className="text-[11px] text-[#8e9988]">
                    保留现有全部工件与兼容验证关联，仅补充新工件与新记录（可用于导入新版 JAR 后执行「更乐观」验证替换旧关联）。
                  </div>
                </div>
              </label>
              <label
                className={`flex gap-2.5 border p-2.5 cursor-pointer transition-colors ${
                  importMode === 'overwrite'
                    ? 'border-[#d9534f] bg-[#2a1515]'
                    : 'border-[#2a3124] bg-[#151813] hover:border-[#46543b]'
                }`}
              >
                <input
                  type="radio"
                  name="bridge-import-mode"
                  className="mt-0.5 accent-[#d9534f] shrink-0"
                  checked={importMode === 'overwrite'}
                  disabled={importing}
                  onChange={() => setImportMode('overwrite')}
                />
                <div className="space-y-0.5">
                  <div className="font-semibold text-[#ff8585]">覆盖模式（清空并替换）</div>
                  <div className="text-[11px] text-[#d8a2a2]">
                    先校验导入包完整性，校验通过后清除当前全部旧工件与所有兼容验证关联，再导入新包内容。
                  </div>
                </div>
              </label>
            </div>
          </div>
        </WorkspaceDialog>
      )}

      {!embedded && (
        <div className="mc-section-header px-4 py-3">
          <h2 id="bridge-files-title" className="ui-panel-title">
            <Wrench />
            Bridge 文件管理
          </h2>
        </div>
      )}

      {/* Toolbar */}
      <div className="mc-toolbar border-t-0 border-x-0 border-b-2 border-black px-4 py-2.5 flex-wrap gap-2">
        <div className="relative flex-1 min-w-[200px]">
          <Search size={12} className="absolute left-2.5 top-1/2 -translate-y-1/2 text-[#717d6b]" />
          <input
            type="text"
            value={filter}
            onChange={event => setFilter(event.target.value)}
            placeholder="过滤 artifact_id / 加载器 / 版本…"
            aria-label="过滤 bridge 文件"
            className="mc-input w-full !pl-7 !py-1 text-xs"
          />
        </div>
        <div className="flex items-center gap-1 font-mono-code text-xs" role="group" aria-label="按加载器筛选工件">
          {(['all', 'forge', 'fabric', 'neoforge'] as const).map(l => (
            <button
              key={l}
              type="button"
              aria-pressed={loaderFilter === l}
              onClick={() => setLoaderFilter(l)}
              className={`border px-2 py-1 text-[11px] transition-colors ${
                loaderFilter === l
                  ? 'border-[#5fd4f0] bg-[#0f232b] text-[#5fd4f0]'
                  : 'border-black bg-[#121510] text-[#9aa694] hover:text-white'
              }`}
            >
              {l === 'all' ? '全部' : l === 'neoforge' ? 'NeoForge' : l === 'forge' ? 'Forge' : 'Fabric'}
            </button>
          ))}
        </div>
        <input
          ref={importInputRef}
          type="file"
          accept=".zip,application/zip"
          className="hidden"
          onChange={event => {
            const file = event.target.files?.[0];
            event.target.value = '';
            if (file) {
              setImportMode('merge');
              setPendingImportFile(file);
            }
          }}
        />
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => void handleExportBundle()}
            disabled={exporting || importing || isDeleting || loadState === 'loading' || !artifacts || artifacts.length === 0}
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
            title={
              exporting || importing || isDeleting
                ? '正在执行文件操作，请稍候'
                : !artifacts || artifacts.length === 0
                  ? '当前没有可导出的 Bridge 文件'
                  : '导出全部 Bridge 工件、元信息与兼容验证关联（.zip）'
            }
          >
            {exporting ? <Loader2 size={12} className="animate-spin text-[#5fd4f0]" /> : <Download size={12} />}
            <span>导出工件包</span>
          </button>
          <button
            type="button"
            onClick={() => importInputRef.current?.click()}
            disabled={importing || exporting || isDeleting || loadState === 'loading'}
            className="mc-btn mc-btn-cyan ui-btn ui-btn-sm"
            title={
              importing || exporting || isDeleting || loadState === 'loading'
                ? '正在执行文件操作，请稍候'
                : '从导出的 ZIP 包导入工件与兼容验证信息（需先同步版本元信息目录）'
            }
          >
            {importing ? <Loader2 size={12} className="animate-spin" /> : <Upload size={12} />}
            <span>{importing ? '导入中…' : '导入工件包'}</span>
          </button>
          <button
            type="button"
            onClick={() => void loadArtifacts()}
            disabled={loadState === 'loading' || importing || exporting || isDeleting}
            title={loadState === 'loading' || importing || exporting || isDeleting ? '正在执行操作，请稍候' : '刷新 Bridge 文件列表'}
            className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
          >
            {loadState === 'loading' ? <Loader2 size={12} className="animate-spin" /> : <RefreshCw size={12} />}
            <span>刷新</span>
          </button>
        </div>
      </div>

      {/* Body */}
      <div className="p-4 space-y-3">
        {actionError && (
          <div className="border-2 border-[#6b2b2b] bg-[#2a1a1a] px-3 py-2 flex items-start gap-2 text-xs font-mono-code text-[#f0b0b0]">
            <AlertTriangle size={14} className="text-[#ff6b6b] shrink-0 mt-0.5" />
            <span className="break-words">{actionError}</span>
          </div>
        )}
        {notice && !actionError && (
          <div className="border-2 border-black bg-[#1b2417] px-3 py-2 text-xs font-mono-code text-[#9fdf86]">
            {notice}
          </div>
        )}

        {loadState === 'error' ? (
          <div className="border-2 border-black bg-[#1b1e19] px-3 py-3 flex items-center justify-between gap-2 flex-wrap text-xs font-mono-code text-[#f0b0b0]">
            <span className="flex items-center gap-2">
              <AlertTriangle size={14} className="text-[#ff6b6b]" /> 获取 Bridge 文件失败：{loadError}
            </span>
            <button type="button" onClick={() => void loadArtifacts()} className="mc-btn mc-btn-gray ui-btn ui-btn-sm">
              重试
            </button>
          </div>
        ) : loadState === 'loading' && !artifacts ? (
          <div className="flex items-center gap-2 text-xs font-mono-code text-[#8e9988] py-10 justify-center">
            <Loader2 size={14} className="animate-spin" /> 正在获取 Bridge 文件列表…
          </div>
        ) : filtered.length === 0 ? (
          <div className="mc-empty-state py-12" data-testid="bridge-files-empty">
            {artifacts && artifacts.length > 0
              ? '没有匹配的 Bridge 文件'
              : '暂无已导入的 Bridge 文件。'}
          </div>
        ) : (
          <ul aria-label="Bridge 文件列表" className="flex flex-col gap-2">
            {filtered.map(artifact => {
              const isExpanded = expandedId === artifact.artifact_id;
              const isConfirming = confirmId === artifact.artifact_id;
              const isRowDeleting = deletingId === artifact.artifact_id;
              const stats = targetStats?.get(artifact.artifact_id);
              return (
                <li
                  key={artifact.artifact_id}
                  className="mc-panel-sub border-2 border-black"
                  data-testid="bridge-file-row"
                >
                  <div className="flex items-start gap-2 px-3 py-2.5">
                    <button
                      type="button"
                      onClick={() => setExpandedId(isExpanded ? null : artifact.artifact_id)}
                      aria-expanded={isExpanded}
                      className="flex-1 min-w-0 text-left flex items-start gap-2"
                    >
                      {isExpanded ? (
                        <ChevronDown size={14} className="shrink-0 mt-0.5 text-[#5fd4f0]" />
                      ) : (
                        <ChevronRight size={14} className="shrink-0 mt-0.5 text-[#7d8679]" />
                      )}
                      <span className="min-w-0">
                        <span className="flex flex-wrap items-center gap-2">
                          <span className="text-[13px] font-mono-code font-semibold text-[#e2e8dd] break-all">
                            {artifact.artifact_id}
                          </span>
                          <span
                            className={`px-1.5 py-0.2 border text-[10px] font-pixel uppercase ${loaderBadgeClass(
                              artifact.loader,
                            )}`}
                          >
                            {artifact.loader || 'unknown'}
                          </span>
                          {artifact.verification_required && (
                            <span
                              title="仅允许在已通过精确验证的目标上安装"
                              className="border border-[#6b5620] bg-[#2a2312] px-1.5 py-0.2 text-[10px] font-mono-code text-[#e5c158]"
                            >
                              候选包
                            </span>
                          )}
                        </span>
                        <span className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs font-mono-code text-[#8e9988]">
                          <span>v{artifact.bridge_version || '—'}</span>
                          <span>MC {artifact.mc_versions.join(', ') || '—'}</span>
                          <span>Loader {artifact.loader_versions.join(', ') || '—'}</span>
                          <span>Java {artifact.java_major || '—'}</span>
                          <span className="text-[#a4ad9f]">{formatSize(artifact.size)}</span>
                        </span>
                      </span>
                    </button>

                    <div className="flex items-center gap-1.5 shrink-0">
                      <button
                        type="button"
                        className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
                        aria-label={`查看 ${artifact.artifact_id} 的已验证版本`}
                        onClick={() => setViewTargets(artifact)}
                      >
                        {stats ? (
                          <span className="inline-flex items-center gap-1.5 font-mono-code text-[11px]">
                            <span className="inline-flex items-center gap-0.5 text-[#7be068]">
                              <CheckCircle2 size={11} /> {stats.direct}
                            </span>
                            {stats.optimistic > 0 && (
                              <span className="inline-flex items-center gap-0.5 text-[#5fd4f0]">
                                <Sparkles size={11} /> {stats.optimistic}
                              </span>
                            )}
                          </span>
                        ) : (
                          '已验证版本'
                        )}
                      </button>
                      <button
                        type="button"
                        onClick={() => {
                          setActionError('');
                          setNotice('');
                          setConfirmId(artifact.artifact_id);
                        }}
                        disabled={isDeleting || importing || exporting}
                        title={isDeleting || importing || exporting ? '正在执行文件操作，请稍候' : `删除 ${artifact.artifact_id}`}
                        aria-label={`删除 ${artifact.artifact_id}`}
                        className="mc-btn mc-btn-red ui-btn ui-btn-sm flex items-center gap-1 shrink-0 disabled:opacity-50"
                      >
                        <Trash2 size={11} /> 删除
                      </button>
                    </div>
                  </div>

                  {isExpanded && (
                    <div className="border-t-2 border-black bg-[#1b1e19] px-3 py-2.5 grid grid-cols-1 gap-1.5 text-xs font-mono-code">
                      <DetailField label="文件名">
                        <span className="break-all select-text">{artifact.file || '—'}</span>
                      </DetailField>
                      <DetailField label="SHA-256">
                        <code className="break-all select-text font-mono-code text-[#cad8c2]">
                          {artifact.sha256 || '—'}
                        </code>
                      </DetailField>
                      <DetailField label="MC 版本">
                        <span className="break-all select-text">
                          {artifact.mc_versions.length ? artifact.mc_versions.join(', ') : '—'}
                        </span>
                      </DetailField>
                      <DetailField label="加载器版本">
                        <span className="break-all select-text">
                          {artifact.loader_versions.length ? artifact.loader_versions.join(', ') : '—'}
                        </span>
                      </DetailField>
                      <DetailField label="协议版本">
                        <span>protocol {artifact.protocol}</span>
                      </DetailField>
                    </div>
                  )}

                  {isConfirming && (
                    <div className="border-t-2 border-black bg-[#2a1a1a] px-3 py-2.5">
                      <div className="flex items-start gap-2 text-xs font-mono-code text-[#f0b0b0]">
                        <AlertTriangle size={14} className="text-[#ff6b6b] shrink-0 mt-0.5" />
                        <span className="break-words">
                          确认删除 <span className="text-[#e5c158] break-all">{artifact.artifact_id}</span>？
                          不会影响已安装实例中的副本。
                        </span>
                      </div>
                      <div className="mt-2 flex justify-end gap-2">
                        <button
                          type="button"
                          onClick={() => setConfirmId(null)}
                          disabled={isRowDeleting}
                          className="mc-btn mc-btn-gray ui-btn ui-btn-sm disabled:opacity-50"
                        >
                          取消
                        </button>
                        <button
                          type="button"
                          onClick={() => void deleteArtifact(artifact.artifact_id)}
                          disabled={isRowDeleting}
                          className="mc-btn mc-btn-red ui-btn ui-btn-sm flex items-center gap-1 disabled:opacity-50"
                        >
                          {isRowDeleting ? <Loader2 size={11} className="animate-spin" /> : <Trash2 size={11} />}
                          {isRowDeleting ? '删除中…' : '确认删除'}
                        </button>
                      </div>
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </div>
  );
}
