import { useCallback, useEffect, useMemo, useState } from 'react';
import { ArtifactTargetsDialog } from '../admin/ArtifactTargetsDialog';
import type { ReactNode } from 'react';
import {
  AlertTriangle,
  ChevronDown,
  ChevronRight,
  Loader2,
  RefreshCw,
  Trash2,
  Wrench,
} from 'lucide-react';

/**
 * Bridge artifact file manager.
 *
 * Lists the bridge builds that have been imported into the server's bridge
 * artifact store (a private CAS holding each `.jar` plus its manifest) via
 * `GET /api/bridge/artifacts`, and removes them via
 * `DELETE /api/bridge/artifacts/:artifact_id`.
 *
 * Removing an artifact only stops *future* installs: already-installed
 * instances keep their copied jar, so the UI states that explicitly instead of
 * implying the running servers are affected.
 */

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

type LoadState = 'loading' | 'ready' | 'error';

const ENDPOINT = '/api/bridge/artifacts';

/** Coerce an unknown JSON entry into a bridge artifact, or null if unusable. */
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

/** Formats a byte count as KB/MB/GB; returns `—` for unusable values. */
function formatSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '—';
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(1)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

/** Distinct accent badge per loader family; unknown loaders fall back to grey. */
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

export function BridgeFilesSection({ onRemoved }: { onRemoved?: () => void } = {}) {
  const [artifacts, setArtifacts] = useState<BridgeArtifact[] | null>(null);
  const [loadState, setLoadState] = useState<LoadState>('loading');
  const [loadError, setLoadError] = useState('');
  const [filter, setFilter] = useState('');
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [viewTargets, setViewTargets] = useState<BridgeArtifact | null>(null);
  const [confirmId, setConfirmId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [actionError, setActionError] = useState('');
  const [notice, setNotice] = useState('');

  // Always re-read the authoritative list from the server; never trust local
  // state after a mutation.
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

  // Reset transient UI and load the authoritative list once when the section mounts.
  useEffect(() => {
    setFilter('');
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
              ? '服务端未找到该 bridge 文件（可能已被移除）。已从服务端重新加载列表。'
              : '删除请求已完成，正在从服务端重新加载列表…',
          );
          // Re-read the server's list instead of optimistically editing local state.
          onRemoved?.();
          await loadArtifacts();
        } else if (response.status === 400) {
          setActionError('无效的 artifact id（服务端返回 400）。');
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
    if (!query) return artifacts;
    return artifacts.filter((artifact) =>
      [artifact.artifact_id, artifact.loader, artifact.bridge_version, artifact.file]
        .join(' ')
        .toLowerCase()
        .includes(query),
    );
  }, [artifacts, filter]);

  const isDeleting = deletingId !== null;

  return (
    <div
      data-testid="bridge-files-panel"
      className="flex flex-col bg-[#242823] text-[#e8ece1]"
    >
        {viewTargets && <ArtifactTargetsDialog id={viewTargets.artifact_id} onClose={() => setViewTargets(null)}/>}
        {/* Header */}
        <div className="mc-section-header px-4 py-3">
          <h2 id="bridge-files-title" className="ui-panel-title"><Wrench />Bridge 文件管理</h2>
        </div>

        {/* Toolbar: filter + refresh */}
        <div className="mc-toolbar border-t-0 border-x-0 border-b-2 border-black">
          <input
            type="text"
            value={filter}
            onChange={(event) => setFilter(event.target.value)}
            placeholder="按 artifact_id / 加载器 / 版本过滤…"
            aria-label="过滤 bridge 文件"
            className="mc-input flex-1 min-w-[180px] py-1.5"
          />
          <button
            type="button"
            onClick={() => void loadArtifacts()}
            disabled={loadState === 'loading'}
            className="mc-btn mc-btn-gray ui-btn"
          >
            {loadState === 'loading' ? (
              <Loader2 size={12} className="animate-spin" />
            ) : (
              <RefreshCw size={12} />
            )}
            刷新
          </button>
        </div>

        {/* Body */}
        <div className="p-3 space-y-3">
          {actionError && (
            <div className="border-2 border-black bg-[#2a1a1a] px-3 py-2 flex items-start gap-2 text-[13px] font-mono-code text-[#f0b0b0]">
              <AlertTriangle size={14} className="text-[#ff6b6b] shrink-0 mt-0.5" />
              <span className="break-words">{actionError}</span>
            </div>
          )}
          {notice && !actionError && (
            <div className="border-2 border-black bg-[#1b2417] px-3 py-2 text-[13px] font-mono-code text-[#9fdf86]">
              {notice}
            </div>
          )}

          {loadState === 'error' ? (
            <div className="border-2 border-black bg-[#1b1e19] px-3 py-3 flex items-center justify-between gap-2 flex-wrap text-[13px] font-mono-code text-[#f0b0b0]">
              <span className="flex items-center gap-2">
                <AlertTriangle size={14} className="text-[#ff6b6b]" /> 获取 bridge 文件列表失败：
                {loadError}
              </span>
              <button
                type="button"
                onClick={() => void loadArtifacts()}
                className="mc-btn mc-btn-gray ui-btn ui-btn-sm"
              >
                重试
              </button>
            </div>
          ) : loadState === 'loading' && !artifacts ? (
            <div className="flex items-center gap-2 text-[13px] font-mono-code text-[#8e9988] py-10 justify-center">
              <Loader2 size={14} className="animate-spin" /> 正在获取 bridge 文件列表…
            </div>
          ) : filtered.length === 0 ? (
            <div
              className="mc-empty-state py-12"
              data-testid="bridge-files-empty"
            >
              {artifacts && artifacts.length > 0
                ? '没有匹配的 bridge 文件'
                : '暂无已导入的 bridge 文件。导入 bridge 构建后会显示在这里。'}
            </div>
          ) : (
            <ul aria-label="Bridge 文件列表" className="flex max-h-[50vh] overflow-y-auto flex-col gap-2">
              {filtered.map((artifact) => {
                const isExpanded = expandedId === artifact.artifact_id;
                const isConfirming = confirmId === artifact.artifact_id;
                const isRowDeleting = deletingId === artifact.artifact_id;
                return (
                  <li
                    key={artifact.artifact_id}
                    className="mc-panel-sub border-2 border-black"
                    data-testid="bridge-file-row"
                  >
                    <div className="flex items-start gap-2 px-3 py-2">
                      <button
                        type="button"
                        onClick={() => setExpandedId(isExpanded ? null : artifact.artifact_id)}
                        aria-expanded={isExpanded}
                        className="flex-1 min-w-0 text-left flex items-start gap-2"
                      >
                        {isExpanded ? (
                          <ChevronDown size={14} className="shrink-0 mt-0.5 text-[#8fdf76]" />
                        ) : (
                          <ChevronRight size={14} className="shrink-0 mt-0.5 text-[#7d8679]" />
                        )}
                        <span className="min-w-0">
                          <span className="block text-[13px] font-mono-code text-[#e2e8dd] break-all">
                            {artifact.artifact_id}
                          </span>
                          <span className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs font-mono-code text-[#8e9988]">
                            <span
                              className={`px-1.5 py-0.5 border text-xs font-pixel uppercase ${loaderBadgeClass(
                                artifact.loader,
                              )}`}
                            >
                              {artifact.loader || 'unknown'}
                            </span>
                            <span>bridge {artifact.bridge_version || '—'}</span>
                            {artifact.verification_required && <span title="只允许在此文件已完整验证的精确目标上安装">候选包 · 按精确版本验证后安装</span>}
                            <span>MC {artifact.mc_versions.join(', ') || '—'}</span>
                            <span>Loader {artifact.loader_versions.join(', ') || '—'}</span>
                            <span>Java {artifact.java_major || '—'}</span>
                            <span className="text-[#a4ad9f]">{formatSize(artifact.size)}</span>
                          </span>
                        </span>
                      </button>
                      <button className="ui-btn ui-btn-sm" aria-label={`查看 ${artifact.artifact_id} 的已验证版本`} onClick={() => setViewTargets(artifact)}>已验证版本</button>
                      <button
                        type="button"
                        onClick={() => {
                          setActionError('');
                          setNotice('');
                          setConfirmId(artifact.artifact_id);
                        }}
                        disabled={isDeleting}
                        aria-label={`删除 ${artifact.artifact_id}`}
                        className="mc-btn mc-btn-red ui-btn ui-btn-sm flex items-center gap-1 shrink-0 disabled:opacity-50"
                      >
                        <Trash2 size={11} /> 删除
                      </button>
                    </div>

                    {isExpanded && (
                      <div className="border-t-2 border-black bg-[#1b1e19] px-3 py-2.5 grid grid-cols-1 gap-2 text-xs font-mono-code">
                        <DetailField label="文件名">
                          <span className="break-all select-text">{artifact.file || '—'}</span>
                        </DetailField>
                        <DetailField label="SHA-256">
                          <code className="break-all select-text font-mono-code text-[#8fdf76]">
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
                        <div className="flex items-start gap-2 text-[13px] font-mono-code text-[#f0b0b0]">
                          <AlertTriangle size={14} className="text-[#ff6b6b] shrink-0 mt-0.5" />
                          <span className="break-words">
                            确认删除{' '}
                            <span className="text-[#e5c158] break-all">{artifact.artifact_id}</span>？
                            此操作不可撤销，但不会影响已安装实例中的副本。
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
                            {isRowDeleting ? (
                              <Loader2 size={11} className="animate-spin" />
                            ) : (
                              <Trash2 size={11} />
                            )}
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
