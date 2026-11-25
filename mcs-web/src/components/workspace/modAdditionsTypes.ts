
export type AdditionTaskKind = 'community_prepare' | 'upload_inspect' | 'install' | 'recovery_accept' | 'community_batch';

export type AdditionTaskStatus =
  | 'queued'
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'cancelled'
  | 'interrupted';

export interface PlanTargetMod {
  provider?: string | null;
  project_id?: string | null;
  version_id?: string | null;
  name?: string | null;
  version?: string | null;
  file_name?: string | null;
  icon_url?: string | null;
  size?: number | null;
  size_bytes?: number | null;
  loader?: string | null;
  game_versions?: string[];
}

export interface PlanDependency {
  id?: string;
  key?: string;
  provider?: string | null;
  project_id?: string | null;
  version_id?: string | null;
  name?: string | null;
  icon_url?: string | null;
  version_range?: string | null;
  relation: 'required' | 'optional' | string;
  required?: boolean;
  state?: 'satisfied' | 'missing' | 'disabled' | 'conflict' | 'unknown' | string;
  status?: 'satisfied' | 'missing' | 'disabled' | 'conflict' | 'unknown' | string;
  satisfied_by?: string | null;
  file?: string | null;
  reason?: string | null;
  will_install: boolean;
}

export interface PlanRisk {
  code: string;
  message: string;
}

export interface AdditionPlan {
  squaremap_config?: {
    path: string;
    action: 'create' | 'update' | 'unchanged' | 'blocked';
    changes: Array<{key: string; before: boolean | null; after: false}>;
    reason?: string;
  } | null;
  plan_id: string;
  confirmation_token: string;
  expires_at_ms?: number | null;
  include_dependencies: boolean;
  target_mod: PlanTargetMod;
  install_items?: Array<{
    file_name: string;
    size_bytes?: number;
    sha1?: string | null;
    sha512?: string | null;
    is_dependency?: boolean;
    name?: string;
    size?: number;
  }>;
  dependencies: PlanDependency[];
  risks: PlanRisk[];
  warnings: string[];
  blockers: string[];
}

export type CommunityFailureCode =
  | 'distribution_restricted'
  | 'download_unavailable'
  | 'metadata_unavailable'
  | 'candidate_rejected';

export interface ManualDownloadGuidance {
  project_url?: string;
  file_url?: string;
}

export interface CommunityFailure {
  code: CommunityFailureCode;
  provider: string;
  project_id: string;
  version_id: string;
  file_name?: string;
  manual_download?: ManualDownloadGuidance;
}

/**
 * Strict validator for official upstream web pages.
 * Enforces HTTPS only, standard port 443, no userinfo,
 * and exact official host match for curseforge/modrinth.
 * Rejects arbitrary HTTP, foreign hosts, and CDN URLs.
 */
export function isTrustedOfficialWebUrl(provider: string, rawUrl?: string | null): string | null {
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

    return parsed.href;
  } catch {
    return null;
  }
}

export function isCommunityManualDownloadEligible(failure?: CommunityFailure | null): boolean {
  return Boolean(
    failure &&
    (failure.code === 'distribution_restricted' || failure.code === 'download_unavailable')
  );
}

export function getCommunityFailureLabel(code?: CommunityFailureCode): string {
  if (code === 'distribution_restricted') return '供方已明确限制分发';
  if (code === 'download_unavailable') return '供方未提供下载地址';
  return '准备未通过';
}
export interface AdditionTask {
  id: string;
  instance_id: string;
  kind: AdditionTaskKind;
  status: AdditionTaskStatus;
  phase: string;
  current_file?: string | null;
  total: number;
  completed: number;
  error?: string | null;
  community_failure?: CommunityFailure | null;
  log_id?: string | null;
  started_ms?: number;
  finished_ms?: number | null;
  cancel_requested?: boolean;
  plan?: AdditionPlan | null;
  plan_id?: string | null;
  batch_id?: string | null;
  plan_expires_at_ms?: number | null;
  changed_files?: string[] | null;
  refresh_error?: string | null;
}

export interface ImpactDependent {
  file: string;
  name?: string | null;
  icon_url?: string | null;
  reason: string;
  direct?: boolean;
  selected?: boolean;
}

export interface ImpactPlan {
  confirmation_token: string;
  action: 'disable' | 'delete';
  file: string;
  cascade_files: string[];
  dependents: ImpactDependent[];
  dormant_required_consumers?: string[];
  warnings: string[];
  unknown?: string[];
  residual_risks?: string[];
  requires_ack?: boolean;
}

export interface ImpactPreparing {
  preparing: boolean;
  task?: { id: string; kind: string; status: string; phase: string };
}

export interface ImpactCommitOutcome {
  changed: string[];
  log_id?: string | null;
  partial?: boolean;
  error?: string | null;
  refresh_task?: { id: string; kind: string; status: string; phase: string } | null;
}
