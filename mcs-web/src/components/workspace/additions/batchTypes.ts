import type { AdditionPlan } from '../modAdditionsTypes';

export type TaskStatus = 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled';

export type BatchPhase =
  | 'resolving_metadata'
  | 'selection_ready'
  | 'acquiring'
  | 'awaiting_files'
  | 'inspecting'
  | 'final_review'
  | 'submitted'
  | 'completed'
  | 'failed'
  | 'cancelled'
  | 'expired'
  | 'stale'
  | 'unavailable'
  | 'recovery_required';

export type RequestStatus = 'accepted' | 'succeeded' | 'failed' | 'cancelled' | 'unavailable';

export type Hashes = { sha1: string | null; sha512: string | null };

export type PlatformIdentity = {
  provider: 'modrinth' | 'curseforge';
  project_id: string;
  version_id: string;
};

export type RequestView = {
  client_request_id: string;
  batch_id: string;
  task_id: string;
  status: RequestStatus;
  error_code: string | null;
  message: string | null;
  matched_file_ids: string[];
};

export type OperationResponse = {
  request: RequestView;
  batch: BatchView | null;
};

export type SelectionItem = {
  item_id: string;
  identity: PlatformIdentity | null;
  project_id: string | null;
  declared_version_id: string | null;
  name: string | null;
  role: 'root' | 'required' | 'optional';
  selected: boolean;
  user_selected: boolean;
  locked: boolean;
  locked_by: string[];
  metadata_state: 'resolved' | 'unresolved' | 'failed';
  installed_state: 'verified_cached_match' | 'not_matched' | 'unknown';
  satisfied_by: string | null;
  needs_acquisition: boolean | null;
  file_id: string | null;
};

export type AcquisitionMethod = 'official_download' | 'upload_exact' | 'modrinth_exact';

export type FileState = 'pending' | 'acquiring' | 'awaiting_file' | 'verified' | 'invalid';

export type AcquisitionFile = {
  file_id: string;
  item_ids: string[];
  identity: PlatformIdentity;
  filename: string;
  expected_size: number | null;
  expected_hashes: Hashes;
  state: FileState;
  reason_code: string | null;
  message: string | null;
  allowed_methods: AcquisitionMethod[];
  official_project_url: string | null;
  official_file_url: string | null;
  observed_hashes: Hashes | null;
  acquired_via: 'official_download' | 'manual_upload' | 'modrinth_exact' | null;
  acquired_identity: PlatformIdentity | null;
};

export type IssueView = {
  code: string;
  message: string;
  severity: 'info' | 'warning' | 'blocker';
  scope: 'selection' | 'acquisition' | 'commit';
  item_ids: string[];
  requires_acknowledgement: boolean;
};

export type CheckView = {
  kind: 'minecraft' | 'java' | 'loader';
  state: 'metadata_only' | 'unknown' | 'compatible' | 'incompatible';
  message: string;
};

export type BatchView = {
  install_intent?: 'world_squaremap' | null;
  batch_id: string;
  instance_id: string;
  revision: number;
  phase: BatchPhase;
  created_at_ms: number;
  expires_at_ms: number;
  current_task_id: string | null;
  cancel_requested: boolean;
  selection_complete: boolean;
  selection_token: string | null;
  items: SelectionItem[];
  files: AcquisitionFile[];
  environment_checks: CheckView[];
  issues: IssueView[];
  progress: {
    completed: number;
    total: number;
    current_file: string | null;
    current_file_received_bytes?: number | null;
    current_file_total_bytes?: number | null;
  };
  capabilities: {
    can_select: boolean;
    can_acquire: boolean;
    can_retry: boolean;
    can_upload: boolean;
    can_sync_modrinth: boolean;
    can_commit: boolean;
    can_cancel: boolean;
  };
  plan: AdditionPlan | null;
  execution_task_id: string | null;
  changed_files: string[];
  refresh_error: string | null;
};

export type CreateBatchRequest = {
  provider: 'modrinth' | 'curseforge';
  project_id: string;
  version_id: string;
  client_request_id: string;
};

export type SelectBatchRequest = {
  expected_revision: number;
  optional_ids: string[];
  client_request_id: string;
};

export type AcquireBatchRequest =
  | { action: 'start'; expected_revision: number; selection_token: string; client_request_id: string }
  | { action: 'retry'; expected_revision: number; file_ids: string[]; client_request_id: string };

export type FileActionRequest = {
  expected_revision: number;
  file_ids: string[];
  client_request_id: string;
};

export type CancelBatchRequest = {
  client_request_id: string;
};

/**
 * Generate a validated client_request_id (16-64 chars, ASCII alphanumeric, hyphen, underscore).
 */
export function generateClientRequestId(prefix = 'req'): string {
  if (typeof crypto !== 'undefined') {
    if (typeof crypto.randomUUID === 'function') {
      return `${prefix}_${crypto.randomUUID()}`.slice(0, 64);
    }
    if (typeof crypto.getRandomValues === 'function') {
      const bytes = new Uint8Array(16);
      crypto.getRandomValues(bytes);
      const hex = Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('');
      return `${prefix}_${hex}`.slice(0, 64);
    }
  }
  const ts = Date.now().toString(16).padStart(12, '0');
  const rnd = Math.floor(Math.random() * 0xffffffff).toString(16).padStart(8, '0');
  return `${prefix}_${ts}_${rnd}`.slice(0, 64);
}

/**
 * Strict validator for official upstream web pages (CurseForge / Modrinth).
 * Enforces HTTPS only, standard port 443, no userinfo,
 * exact official host match, and rejects CDN addresses.
 */
export function isTrustedOfficialUrl(provider: 'curseforge' | 'modrinth' | string, rawUrl?: string | null): string | null {
  if (!rawUrl || typeof rawUrl !== 'string') return null;
  try {
    const parsed = new URL(rawUrl);
    if (parsed.protocol !== 'https:') return null;
    if (parsed.username || parsed.password) return null;
    if (parsed.port !== '' && parsed.port !== '443') return null;

    const host = parsed.hostname.toLowerCase();
    const p = provider.toLowerCase();
    if (p === 'curseforge' || p === 'cf') {
      if (host !== 'curseforge.com' && host !== 'www.curseforge.com') return null;
    } else if (p === 'modrinth' || p === 'mr') {
      if (host !== 'modrinth.com' && host !== 'www.modrinth.com') return null;
    } else {
      return null;
    }

    if (
      host.includes('forgecdn.net') ||
      host.includes('mediafilez.forgecdn.net') ||
      host.includes('cdn.modrinth.com')
    ) {
      return null;
    }

    return parsed.href;
  } catch {
    return null;
  }
}

/**
 * Filter and deduplicate file IDs that are genuinely eligible for Modrinth exact sync:
 * must exist in batch files, not already verified, and declare 'modrinth_exact' in allowed_methods.
 * Returns up to 32 items to match backend constraints.
 */
export function filterModrinthEligibleFileIds(
  files: AcquisitionFile[],
  candidateIds?: string[]
): string[] {
  const allowedSet = new Set<string>();
  for (const f of files) {
    if (f.state !== 'verified' && f.allowed_methods && f.allowed_methods.includes('modrinth_exact')) {
      allowedSet.add(f.file_id);
    }
  }

  const result: string[] = [];
  const seen = new Set<string>();

  const list = candidateIds ?? Array.from(allowedSet);
  for (const id of list) {
    if (allowedSet.has(id) && !seen.has(id)) {
      seen.add(id);
      result.push(id);
      if (result.length >= 32) break;
    }
  }

  return result;
}

export interface ModrinthSyncDisabledOptions {
  capabilities?: { can_sync_modrinth: boolean } | null;
  inFlightAction?: string | null;
  batchUploading?: boolean;
  unknownPostLocked?: boolean;
}

export function getBatchModrinthSyncDisabledReason(
  options: ModrinthSyncDisabledOptions & { eligibleFileIds: string[] }
): string {
  if (options.unknownPostLocked) return '请求核实中，已暂停提交';
  if (options.inFlightAction === 'sync_modrinth') return '正在从 Modrinth 获取文件…';
  if (options.inFlightAction) return '其他操作进行中，请稍候';
  if (options.batchUploading) return '正在上传文件，请稍候';
  if (!options.capabilities?.can_sync_modrinth) return '暂时无法从 Modrinth 获取文件';
  if (options.eligibleFileIds.length === 0) return '没有可从 Modrinth 获取的文件';
  return '';
}

export function getSingleModrinthSyncDisabledReason(
  options: ModrinthSyncDisabledOptions & { file: AcquisitionFile }
): string {
  if (options.unknownPostLocked) return '请求核实中，已暂停提交';
  if (options.inFlightAction === 'sync_modrinth') return '正在从 Modrinth 获取文件…';
  if (options.inFlightAction) return '其他操作进行中，请稍候';
  if (options.batchUploading) return '正在上传文件，请稍候';
  if (options.file.state === 'verified') return '该文件已就绪';
  if (!options.file.allowed_methods?.includes('modrinth_exact')) {
    return '请从官方页面下载这个文件后上传';
  }
  if (!options.capabilities?.can_sync_modrinth) return '暂时无法从 Modrinth 获取文件';
  return '';
}

export const MODRINTH_SYNC_ACTION = 'sync_modrinth';

export function getModrinthSyncLoadingLabel(inFlightAction: string | null, isSingle = false): string {
  if (inFlightAction === 'sync_modrinth') {
    return isSingle ? '同步中…' : '正在获取文件…';
  }
  return isSingle ? '从 Modrinth 获取此文件' : '从 Modrinth 获取文件';
}

export function buildModrinthSyncRequest(
  expectedRevision: number,
  fileIds: string[],
  clientRequestId: string
): FileActionRequest {
  return {
    expected_revision: expectedRevision,
    file_ids: fileIds,
    client_request_id: clientRequestId,
  };
}
