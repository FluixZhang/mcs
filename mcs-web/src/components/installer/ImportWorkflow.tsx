import React, { useEffect, useRef } from 'react';
import { AlertCircle, CheckCircle2, Loader2, PauseCircle, RefreshCw, RotateCcw, Terminal } from 'lucide-react';
import { formatProgressDetail, type ProgressDetail } from '../tasks/TaskResultView';
import { ManualModsPanel, type ManualMod } from '../tasks/ManualModsPanel';

// ---------------------------------------------------------------------------
// Backend import / installation contract (see /import-api-v2).
// The frontend never parses archives: it uploads raw bytes (or asks the backend
// to preview a remote pack), then polls durable job snapshots for progress,
// logs and the identified pack metadata.
// ---------------------------------------------------------------------------

export interface ImportLogEntry {
  seq?: number;
  stage?: string;
  level?: string;
  message?: string;
}

export interface ImportSource {
  provider?: string;
  project_id?: string;
  version_id?: string;
  name?: string;
  icon_url?: string;
  [key: string]: unknown;
}

export interface ImportResult {
  name?: string;
  suggested_id?: string;
  pack_version?: string;
  /** The version the archive declares internally; may differ from the release version. */
  archive_version?: string | null;
  mc_version?: string;
  /** Loader family/type only (e.g. "neoforge"), never a precise build. */
  loader?: string;
  loader_version?: string;
  java_major?: number;
  format?: string;
  mod_count?: number;
  source?: ImportSource | null;
  dependencies?: unknown[];
  warnings?: string[];
}

export interface ImportSnapshot {
  id?: string;
  status?: string;
  stage?: string;
  progress?: number;
  /** Structured current/total/unit streamed alongside `progress` (optional). */
  progress_detail?: ProgressDetail;
  logs?: ImportLogEntry[];
  result?: ImportResult;
  error?: string;
}

export interface InstallationInstance {
  /** Production API returns a durable StoredInstance with nested metadata. */
  metadata?: InstallationInstance;
  id?: string;
  name?: string;
  loader?: string;
  mc_version?: string;
  state?: string;
}

/** The four base-server families the wizard can install directly (no pack). */
export type BaseInstallKind = 'vanilla' | 'neoforge' | 'forge' | 'fabric';

/**
 * Body for POST /api/installations/base. `loader_version` is a precise loader
 * build for the non-vanilla families and must be null for vanilla. Java is
 * resolved server-side from `mc_version`/`kind`, so the client never sends it.
 */
export interface BaseInstallInput {
  kind: BaseInstallKind;
  mc_version: string;
  loader_version: string | null;
  name: string;
  instance_id: string;
  agree_eula: boolean;
}

export interface InstallationSnapshot {
  id?: string;
  status?: string;
  stage?: string;
  progress?: number;
  /** Structured current/total/unit streamed alongside `progress` (optional). */
  progress_detail?: ProgressDetail;
  logs?: ImportLogEntry[];
  result?: { instance?: InstallationInstance } & Record<string, unknown>;
  error?: string;
  manual_mods?: ManualMod[];
  modrinth_sync?: { running?: boolean; completed?: number; total?: number };
}

export type JobPhase = 'analyzing' | 'ready' | 'failed' | 'cancelled' | 'blocked';

/**
 * Backend job statuses are normalized so the UI tolerates the vocabulary the
 * API agent may settle on (analyzing/ready vs. running/succeeded).
 */
export const normalizeJobPhase = (status?: string): JobPhase => {
  switch ((status || '').toLowerCase()) {
    case 'ready':
    case 'succeeded':
    case 'success':
    case 'complete':
    case 'completed':
      return 'ready';
    case 'failed':
    case 'error':
      return 'failed';
    case 'blocked':
      return 'blocked';
    case 'cancelled':
    case 'canceled':
      return 'cancelled';
    default:
      return 'analyzing';
  }
};

const CSRF_HEADERS: Record<string, string> = { 'X-MCS-Request': '1' };

async function readJson(response: Response): Promise<any> {
  const text = await response.text();
  if (!text) return {};
  try {
    return JSON.parse(text);
  } catch {
    return { message: text };
  }
}

const errorMessage = (data: any, fallback: string): string =>
  (data && (data.error || data.message)) || fallback;

/**
 * Raw binary upload. Uses XHR so the wizard can display real upload progress
 * and abort the request cleanly when the user cancels or closes.
 */
export function uploadImport(
  file: File,
  options: { onProgress?: (loaded: number, total: number) => void; signal?: AbortSignal } = {}
): Promise<string> {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open('POST', '/api/imports', true);
    xhr.withCredentials = true;
    xhr.setRequestHeader('X-MCS-Request', '1');
    xhr.setRequestHeader('Content-Type', 'application/zip');
    xhr.setRequestHeader('X-MCS-Filename', encodeURIComponent(file.name));

    const abort = () => xhr.abort();
    if (options.signal) {
      if (options.signal.aborted) {
        reject(new DOMException('Aborted', 'AbortError'));
        return;
      }
      options.signal.addEventListener('abort', abort, { once: true });
    }
    const detach = () => options.signal?.removeEventListener('abort', abort);

    xhr.upload.onprogress = (event) => {
      if (event.lengthComputable) options.onProgress?.(event.loaded, event.total);
    };
    xhr.onload = () => {
      detach();
      let data: any = {};
      try {
        data = xhr.responseText ? JSON.parse(xhr.responseText) : {};
      } catch {
        data = { message: xhr.responseText };
      }
      if (xhr.status >= 200 && xhr.status < 300 && data && data.id) {
        resolve(String(data.id));
      } else {
        reject(new Error(errorMessage(data, `整合包上传失败 (HTTP ${xhr.status})`)));
      }
    };
    xhr.onerror = () => {
      detach();
      reject(new Error('网络错误，整合包上传失败'));
    };
    xhr.onabort = () => {
      detach();
      reject(new DOMException('Aborted', 'AbortError'));
    };
    xhr.send(file);
  });
}

/** Ask the backend to preview a remote CurseForge/Modrinth pack and analyze it. */
export async function startRemoteImport(
  input: { provider: string; project_id: string; version_id: string; name?: string },
  signal?: AbortSignal
): Promise<string> {
  const response = await fetch('/api/imports/remote', {
    method: 'POST',
    credentials: 'same-origin',
    headers: { ...CSRF_HEADERS, 'Content-Type': 'application/json' },
    body: JSON.stringify(input),
    signal,
  });
  const data = await readJson(response);
  if (!response.ok || !data?.id) throw new Error(errorMessage(data, '无法启动远程整合包分析'));
  return String(data.id);
}

export async function fetchImport(id: string, signal?: AbortSignal): Promise<ImportSnapshot> {
  const response = await fetch(`/api/imports/${encodeURIComponent(id)}`, {
    credentials: 'same-origin',
    headers: CSRF_HEADERS,
    signal,
  });
  const data = await readJson(response);
  if (!response.ok) throw new Error(errorMessage(data, '无法获取整合包分析进度'));
  return data as ImportSnapshot;
}

/** Best-effort cancellation + cleanup of an abandoned analysis job. */
export async function cancelImport(id: string, signal?: AbortSignal): Promise<void> {
  try {
    await fetch(`/api/imports/${encodeURIComponent(id)}`, {
      method: 'DELETE',
      credentials: 'same-origin',
      headers: CSRF_HEADERS,
      signal,
    });
  } catch {
    /* Cleanup is best effort; the backend also expires abandoned jobs. */
  }
}

export async function startInstallation(
  input: { import_id: string; name: string; instance_id: string; agree_eula?: boolean; sync_mod_info?: boolean },
  signal?: AbortSignal
): Promise<string> {
  const response = await fetch('/api/installations', {
    method: 'POST',
    credentials: 'same-origin',
    headers: { ...CSRF_HEADERS, 'Content-Type': 'application/json' },
    body: JSON.stringify(input),
    signal,
  });
  const data = await readJson(response);
  if (!response.ok || !data?.id) throw new Error(errorMessage(data, '无法启动实例安装'));
  return String(data.id);
}

/**
 * Start a base-server installation (vanilla / NeoForge / Forge / Fabric) from
 * an explicit MC + loader version choice. Returns the durable job id that is
 * then polled through fetchInstallation, exactly like a pack installation.
 */
export async function startBaseInstallation(body: BaseInstallInput, signal?: AbortSignal): Promise<string> {
  const response = await fetch('/api/installations/base', {
    method: 'POST',
    credentials: 'same-origin',
    headers: { ...CSRF_HEADERS, 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
    signal,
  });
  const data = await readJson(response);
  if (!response.ok || !data?.id) throw new Error(errorMessage(data, '无法启动基础服务端安装'));
  return String(data.id);
}

export async function fetchInstallation(id: string, signal?: AbortSignal): Promise<InstallationSnapshot> {
  const response = await fetch(`/api/installations/${encodeURIComponent(id)}`, {
    credentials: 'same-origin',
    headers: CSRF_HEADERS,
    signal,
  });
  const data = await readJson(response);
  if (!response.ok) throw new Error(errorMessage(data, '无法获取安装进度'));
  return data as InstallationSnapshot;
}

// ---------------------------------------------------------------------------
// Progress + log console shared by the analysis and installation stages.
// ---------------------------------------------------------------------------

export interface UploadProgress {
  fileName: string;
  loaded: number;
  total: number;
}

interface JobLogListProps {
  logs?: ImportLogEntry[];
}

const levelClass = (level?: string): string => {
  switch ((level || 'info').toLowerCase()) {
    case 'error':
    case 'fatal':
      return 'text-[#ff6b6b]';
    case 'warn':
    case 'warning':
      return 'text-[#e5c158]';
    default:
      return 'text-[#8fdf76]';
  }
};

const JobLogList: React.FC<JobLogListProps> = ({ logs }) => {
  const endRef = useRef<HTMLDivElement>(null);
  const count = logs?.length ?? 0;
  useEffect(() => {
    const container = endRef.current?.parentElement;
    if (container && !window.getSelection()?.toString()) container.scrollTop = container.scrollHeight;
  }, [count]);
  return (
    <div
      data-testid="import-job-logs"
      className="mc-log-output h-[220px] overflow-y-auto mc-scrollbar bg-[#0c0e0b] border-2 border-black p-3 font-mono-code text-[11px] leading-relaxed space-y-1"
    >
      {count === 0 ? (
        <div className="text-[#5f6958] italic">等待后端返回日志…</div>
      ) : (
        logs!.map((entry, index) => (
          <div key={entry.seq ?? index} className="flex items-start gap-2">
            <span className="shrink-0 text-[#5a6355]">[{entry.stage || 'stage'}]</span>
            <span className={`shrink-0 font-bold ${levelClass(entry.level)}`}>
              {(entry.level || 'info').toUpperCase()}
            </span>
            <span className="break-all whitespace-pre-wrap text-[#d8ded3]">{entry.message}</span>
          </div>
        ))
      )}
      <div ref={endRef} />
    </div>
  );
};

export interface ImportJobPanelProps {
  title: string;
  snapshot?: ImportSnapshot | InstallationSnapshot | null;
  uploadProgress?: UploadProgress | null;
  error?: string | null;
  busyLabel?: string;
  onCancel?: () => void;
  cancelLabel?: string;
  onRetry?: () => void;
  retryLabel?: string;
  onSnapshotUpdate?: (snapshot: InstallationSnapshot) => void;
}

/**
 * Fullscreen-wizard stage that visualizes a backend job: upload bytes,
 * extract/identify progress, semantic logs and a clean cancel action.
 */
export const ImportJobPanel: React.FC<ImportJobPanelProps> = ({
  title,
  snapshot,
  uploadProgress,
  error,
  busyLabel,
  onCancel,
  cancelLabel = '取消',
  onRetry,
  retryLabel = '重试',
  onSnapshotUpdate,
}) => {
  const phase = normalizeJobPhase(snapshot?.status);
  const logs = snapshot?.logs;
  const progress = snapshot?.progress;
  // A bare error (no snapshot yet, e.g. upload/start rejected) is terminal;
  // a transient polling error on an existing job must not flip it to failed.
  const failed = phase === 'failed' || (!snapshot && !!error);
  const ready = phase === 'ready';
  const percent =
    typeof progress === 'number'
      ? Math.max(0, Math.min(100, Math.round(progress)))
      : uploadProgress && uploadProgress.total > 0
      ? Math.max(1, Math.min(99, Math.round((uploadProgress.loaded / uploadProgress.total) * 100)))
      : null;
  const indeterminate = percent === null && !failed && !ready;
  // Short right-aligned `current/total unit` when the backend provides it;
  // absent detail simply leaves the `progress` bar untouched.
  const detailText = formatProgressDetail(snapshot?.progress_detail);

  const stageText = (() => {
    if (failed) return '任务失败';
    if (ready) return '任务完成';
    if (phase === 'blocked') return '需要人工介入：请补齐受限模组，上传进度会自动保存';
    if (phase === 'cancelled') return '任务已取消';
    if (uploadProgress) {
      return `正在上传整合包 (${(uploadProgress.loaded / 1048576).toFixed(1)} / ${(uploadProgress.total / 1048576).toFixed(1)} MB)`;
    }
    return busyLabel || snapshot?.stage || '正在处理…';
  })();

  return (
    <section className="max-w-4xl mx-auto space-y-5 py-2 sm:py-6" data-testid="import-job-panel">
      <div className="flex items-center gap-3">
        {failed ? (
          <AlertCircle size={26} className="text-[#ff6b6b]" />
        ) : ready ? (
          <CheckCircle2 size={26} className="text-[#80bf62]" />
        ) : phase === 'blocked' ? (
          <PauseCircle size={26} className="text-[#e5c158]" />
        ) : phase === 'cancelled' ? (
          <AlertCircle size={26} className="text-[#8e9988]" />
        ) : (
          <Loader2 size={26} className="animate-spin text-[#a4dd87]" />
        )}
        <div>
          <h3 className="text-xl font-bold">{title}</h3>
          <p className="text-sm text-[#8e9988] mt-1">{stageText}</p>
        </div>
      </div>

      {snapshot && <ManualModsPanel key={snapshot.id} task={snapshot as InstallationSnapshot} onUpdate={onSnapshotUpdate} />}
      <div className="bg-[#171a15] border-2 border-black p-4 space-y-3">
        <div className="flex items-center justify-between gap-2 text-xs font-mono-code">
          <span className="min-w-0 truncate text-[#a4ad9f]">{snapshot?.stage ? `阶段：${snapshot.stage}` : '阶段：排队中'}</span>
          <span className="flex shrink-0 items-center gap-2">
            {detailText ? <span className="text-[#7d8777]">{detailText}</span> : null}
            <span className="font-bold text-white">{percent === null ? (failed ? '失败' : ready ? '100%' : '处理中') : `${percent}%`}</span>
          </span>
        </div>
        <div className="h-4 w-full bg-[#0d0f0c] border-2 border-black p-0.5 overflow-hidden">
          {indeterminate ? (
            <div className="h-full w-1/3 bg-[#55ff55] animate-pulse" />
          ) : (
            <div
              className={`h-full transition-all duration-300 ${failed ? 'bg-[#b83737]' : phase === 'blocked' ? 'bg-[#e5c158]' : 'bg-[#55ff55]'}`}
              style={{ width: `${failed ? 100 : percent ?? 100}%` }}
            />
          )}
        </div>
        <div className="flex items-center gap-1.5 text-[11px] font-pixel text-[#97a391]">
          <Terminal size={12} />
          <span>后端分析日志</span>
        </div>
        <JobLogList logs={logs} />
      </div>

      {(error || snapshot?.error) && (
        <div role="alert" className="border-2 border-[#6b2b2b] bg-[#241717] p-4 text-sm text-[#f0b0b0] flex items-start gap-2">
          <AlertCircle size={18} className="shrink-0 mt-0.5 text-[#ff6b6b]" />
          <span className="break-words">{error || snapshot?.error}</span>
        </div>
      )}

      {(onCancel || onRetry) && (
        <div className="flex flex-wrap items-center justify-end gap-3">
          {onRetry && failed && (
            <button type="button" onClick={onRetry} className="mc-btn mc-btn-gray py-2 px-5 text-xs flex items-center gap-2">
              <RotateCcw size={14} />
              <span>{retryLabel}</span>
            </button>
          )}
          {onCancel && (
            <button type="button" onClick={onCancel} className="mc-btn mc-btn-gray py-2 px-5 text-xs flex items-center gap-2">
              <RefreshCw size={14} />
              <span>{cancelLabel}</span>
            </button>
          )}
        </div>
      )}
    </section>
  );
};
