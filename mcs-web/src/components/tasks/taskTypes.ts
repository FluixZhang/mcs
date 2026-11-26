// Background task contract for `GET /api/tasks` and the live
// `ws://<origin>/api/tasks/stream` socket.
//
// REST response shape:
//   { tasks: [ { id, kind: "import" | "installation", status, stage,
//                progress, created, logs: [{ seq, stage, level, message }],
//                result?, error? } ] }
//
// `created` is an epoch number in the backend (the previous string typing was
// wrong); tolerate both a number and an already-formatted string.
//
// `result` is intentionally different per `kind`; the renderers in
// `TaskResultView.tsx` narrow it and fall back to a readable key/value list for
// unknown shapes.

export type TaskKind =
  | 'import'
  | 'installation'
  | 'server_metadata_sync'
  | 'bridge_validation_sync'
  | 'bridge_auto_match'
  | 'bridge_verify_run'
  | 'bridge_lab_cleanup'
  | 'foundation_cache_clear'
  | 'data_area_clean';

export type TaskScope = 'system' | 'user';

export interface TaskLogEntry {
  seq: number;
  stage: string;
  level: string;
  message: string;
}

export interface TaskRecord {
  id: string;
  kind: TaskKind | string;
  scope?: TaskScope | string;
  status: string;
  stage?: string;
  progress?: number;
  progress_detail?: { current?: number; total?: number; unit?: string; label?: string };
  created: number | string;
  updated_at?: number | string;
  logs?: TaskLogEntry[];
  result?: unknown;
  error?: string | null;
  cancel_url?: string | null;
  cancel_method?: string | null;
  depends_on?: string[];
  parent_task_id?: string | null;
  waiting_reason?: string | null;
  // Optional snapshot extras the backend attaches at job creation. `filename`
  // is set for imports; `name`/`import_id` are set for installations, and a
  // base install also carries `mc_version`/`loader`/`loader_version`. They only
  // feed the human-readable task label and must never be assumed present.
  filename?: string;
  name?: string;
  import_id?: string;
  mc_version?: string;
  loader?: string | null;
  loader_version?: string | null;
  pack_version?: string;
  manual_mods?: import('./ManualModsPanel').ManualMod[];
  blocker?: { reason?: string; message?: string };
  modrinth_sync?: { running?: boolean; completed?: number; total?: number };
}

export type TaskSnapshot = TaskRecord;

export interface TasksResponse {
  tasks?: TaskRecord[];
}

// --- Live socket frames (`/api/tasks/stream`) -----------------------------
//   {"type":"snapshot","tasks":[...]}   initial full list
//   {"type":"task","task":{...}}        one changed task
//   {"type":"removed","id":"..."}       task removed

export type TaskStreamFrame =
  | { type: 'snapshot'; tasks?: TaskRecord[] }
  | { type: 'task'; task?: TaskRecord }
  | { type: 'removed'; id?: string };

// --- `kind: "import"` result (mirrors the analysis result) -----------------

export interface ImportResourceFile {
  file_id?: string | number;
  filename?: string;
  sha1?: string;
  server_pack?: boolean;
  role?: string;
}

export interface ImportResource {
  server_pack?: boolean;
  role?: string;
  selection_reason?: string;
  uploaded_file_id?: string | null;
  selected_release_id?: string;
  selected?: ImportResourceFile;
  installed?: ImportResourceFile;
  installed_download_url?: string | null;
  metadata_source?: string;
}

export interface ImportResult {
  name?: string;
  suggested_id?: string;
  pack_version?: string;
  archive_version?: string | null;
  mc_version?: string;
  loader?: string | null;
  loader_version?: string | null;
  java_major?: number;
  java_source?: string;
  format?: string;
  mod_count?: number;
  source?: Record<string, unknown> | null;
  resource?: ImportResource | null;
  warnings?: string[];
}

// --- `kind: "installation"` result -----------------------------------------

/** A durable instance as returned by the production API (may be nested under `metadata`). */
export interface InstallationInstance {
  metadata?: InstallationInstance;
  id?: string;
  name?: string;
  mc_version?: string;
  loader?: string | null;
  state?: string;
}

/** Installation results reuse the import analysis fields and add `instance`. */
export interface InstallationResult {
  instance?: InstallationInstance;
  [key: string]: unknown;
}
