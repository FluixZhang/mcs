import type { CatalogProvider } from '../catalog/catalog-api';

export type AdditionTaskKind = 'community_prepare' | 'upload_inspect' | 'install' | 'recovery_accept';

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
  log_id?: string | null;
  started_ms?: number;
  finished_ms?: number | null;
  cancel_requested?: boolean;
  plan?: AdditionPlan | null;
  plan_id?: string | null;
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
