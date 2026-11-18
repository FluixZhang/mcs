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
  kind: 'minecraft' | 'java' | 'loader' | 'language_loader';
  state: 'metadata_only' | 'unknown' | 'compatible' | 'incompatible';
  message: string;
};

export type BatchView = {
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
  progress: { completed: number; total: number; current_file: string | null };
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
