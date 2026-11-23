# Mod installation selection v2 — backend/frontend contract

Status: **implemented; source review and offline checks completed; deployment verification recorded separately**. This file is the integration contract. Changes to field names or semantics must be recorded here and communicated before frontend adaptation. The dependency-name release is `1ad1f45`; this is a separate change.

## 1. Four stages and authority

1. **选择**: official metadata only. Root and effective required closure are checked/locked by the backend. Optional choices start unchecked. Selecting an optional choice resolves and locks its required closure, without fetching JARs.
2. **下载**: only an explicit acquire POST authorizes acquisition of the frozen selected exact-file set. It does not authorize publication.
3. **补齐文件**: independently show missing files, official manual links, exact uploads, and explicitly requested Modrinth exact-hash acquisition where permitted.
4. **最终确认**: actual selected JAR batch validation produces an authoritative Plan. Only the existing explicit commit POST can publish.

Never derive installed identity, dependency satisfaction, or permission from a display name. Minecraft/Java/Loader checks are separate typed environment checks, not selectable mod rows. Do not hide arbitrary projects based on their names. A metadata preview does not assert actual-JAR compatibility.

The previous generic prepare warning is removed. Genuine blockers and required risk acknowledgements remain visible. Do not claim a missing URL proves author restrictions.

## 2. Routes

Base: `/api/instances/:instance_id/mods/additions`.

All POSTs require the normal authenticated write headers and the owning actor. IDs in paths are URL-encoded. All working POSTs use a caller-generated `client_request_id` (16–64 ASCII letters/digits/hyphen/underscore; UUID is suitable).

| Method/path | Request | Response |
|---|---|---|
| `POST /batches` | CreateBatchRequest | 202 OperationResponse |
| `GET /batches/:batch_id` | none | 200 BatchView |
| `GET /requests/:client_request_id` | none | 200 OperationResponse; 404 if no matching owner/incarnation receipt |
| `POST /batches/:batch_id/select` | SelectBatchRequest | 202 OperationResponse |
| `POST /batches/:batch_id/acquire` | AcquireBatchRequest | 202 OperationResponse |
| `POST /batches/:batch_id/files` | multipart described below | 202 OperationResponse |
| `POST /batches/:batch_id/sync-modrinth` | FileActionRequest | 202 OperationResponse |
| `POST /batches/:batch_id/cancel` | CancelBatchRequest | 202 OperationResponse |
| existing `POST /commit` | existing CommitRequest | existing Task response |

Idempotent replay of an accepted POST returns its existing receipt/task and does not start another operation. A request ID reused with a different operation/payload is 409. Request results are owner- and incarnation-scoped, not global identifiers granting access.

Multipart exception: an upload nonce is admitted once before file bytes are consumed. Its receipt records actual byte length and SHA-512 after receipt completes; it never asserts payload equality from nonce/revision alone. Any duplicate multipart POST returns 409 `upload_request_already_received` and must be reconciled via the receipt GET, even when the caller believes the file is identical. It is not acknowledged as a successful upload of the new body. No second artifact reception is launched. JSON operations retain identical-payload replay as described above.

**Unknown POST outcome:** query `GET /requests/:client_request_id`, then the returned batch/task. Never automatically repeat POST after timeout/disconnection. A 404 during an in-flight/unknown request does not authorize an automatic retry. Only safe read polling is automatic.

### JSON requests

```ts
type CreateBatchRequest = {
  provider: "modrinth" | "curseforge";
  project_id: string;
  version_id: string;
  client_request_id: string;
};
type SelectBatchRequest = {
  expected_revision: number;
  optional_ids: string[]; // complete explicit intent set, backend-issued optional item IDs
  client_request_id: string;
};
type AcquireBatchRequest =
  | { action: "start"; expected_revision: number; selection_token: string;
      client_request_id: string }
  | { action: "retry"; expected_revision: number; file_ids: string[];
      client_request_id: string };
type FileActionRequest = {
  expected_revision: number;
  file_ids: string[]; // nonempty subset of this batch's eligible outstanding files
  client_request_id: string;
};
type CancelBatchRequest = { client_request_id: string };
```

Do not send a client-computed closure, locked flags, candidate URLs, file identities, or risk acknowledgements in selection/acquisition requests. Versions already resolved in a batch are pinned; conflicts require review, not silent version changes.

### Multipart upload

`POST /batches/:batch_id/files` uses `multipart/form-data`, exactly these parts, in this order:

1. `client_request_id`: text, validated as above.
2. `expected_revision`: decimal integer text.
3. `file`: one binary file. Browser filename is a display hint only.

No `project_id`, `file_id`, provider/hash override, destination path, or publication consent is accepted. More than one file part is rejected. Frontend submits a multi-file choice sequentially, waits for each receipt's terminal result, and gets the updated batch/revision before the next upload. Unknown upload outcome is resolved by receipt GET, not resubmission.

The backend reserves execution/storage admission before consuming file bytes. Single file limit is 256 MiB; selected batch 32 files/512 MiB; existing global staging/inspection quota remains 2 GiB. Streaming checks do not trust Content-Length.

Body reception itself participates in batch cancellation and shutdown drain. A cancel must wake a pending multipart read, await any already-started file/hash work, then release admission; cancelling only the later inspection stage is insufficient.

Uploads only fill slots whose trusted expected size and supported hashes match. All known expected hashes must match. A single identical file may satisfy multiple exact-equivalent selected slots, but never based on filename. Unknown or mismatching data is not given the requested community identity. No trustworthy expected identity means the existing independent-upload workflow, **not** completion of the community slot.

## 3. Response types

Unless marked optional, fields below are always present; nullable fields use JSON null. Backend internal paths, download URLs and credentials are never public.

```ts
type TaskStatus = "queued" | "running" | "succeeded" | "failed" | "cancelled";
type BatchPhase =
  | "resolving_metadata" | "selection_ready" | "acquiring"
  | "awaiting_files" | "inspecting" | "final_review" | "submitted"
  | "completed" | "failed" | "cancelled" | "expired" | "stale"
  | "unavailable" | "recovery_required";
type RequestStatus = "accepted" | "succeeded" | "failed" | "cancelled" | "unavailable";
type Hashes = { sha1: string | null; sha512: string | null };
type PlatformIdentity = {
  provider: "modrinth" | "curseforge";
  project_id: string;
  version_id: string; // CF exact file ID is represented here
};
type RequestView = {
  client_request_id: string;
  batch_id: string;
  task_id: string;
  status: RequestStatus;
  error_code: string | null;
  message: string | null;
  matched_file_ids: string[]; // upload outcome; empty for other operations
};
type OperationResponse = { request: RequestView; batch: BatchView | null };
type SelectionItem = {
  item_id: string;
  identity: PlatformIdentity | null; // unresolved version-only references may have no canonical parent yet
  project_id: string | null;
  declared_version_id: string | null;
  name: string | null;
  role: "root" | "required" | "optional";
  selected: boolean;
  user_selected: boolean;
  locked: boolean;
  locked_by: string[]; // parent item IDs establishing required selection
  metadata_state: "resolved" | "unresolved" | "failed";
  installed_state: "verified_cached_match" | "not_matched" | "unknown";
  satisfied_by: string | null;
  needs_acquisition: boolean | null;
  file_id: string | null;
};
type AcquisitionMethod = "official_download" | "upload_exact" | "modrinth_exact";
type FileState = "pending" | "acquiring" | "awaiting_file" | "verified" | "invalid";
type AcquisitionFile = {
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
  acquired_via: "official_download" | "manual_upload" | "modrinth_exact" | null;
  acquired_identity: PlatformIdentity | null; // independently verified alternate provenance
};
type IssueView = {
  code: string;
  message: string;
  severity: "info" | "warning" | "blocker";
  scope: "selection" | "acquisition" | "commit";
  item_ids: string[];
  requires_acknowledgement: boolean;
};
type CheckView = {
  kind: "minecraft" | "java" | "loader" | "language_loader";
  state: "metadata_only" | "unknown" | "compatible" | "incompatible";
  message: string;
};
type BatchView = {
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
  progress: { completed: number; total: number; current_file: string | null;
    current_file_received_bytes?: number | null; current_file_total_bytes?: number | null };
  capabilities: {
    can_select: boolean;
    can_acquire: boolean;
    can_retry: boolean;
    can_upload: boolean;
    can_sync_modrinth: boolean;
    can_commit: boolean;
    can_cancel: boolean;
  };
  plan: Plan | null; // existing final Plan DTO, never a metadata preview masquerading as Plan
  execution_task_id: string | null;
  changed_files: string[];
  refresh_error: string | null;
};
```

Existing additions Task and TaskSummary gain optional `batch_id?: string | null`. Recent task entries retain this reference so selection_ready/awaiting_files/final_review can be reopened. Open the batch and use its current authoritative phase/capabilities; historical task success/phase does not establish current readiness.
New stage tasks use TaskKind `community_batch` (TaskStatus is unchanged). A batch with no new files may finish `completed` with `execution_task_id=null`, `changed_files=[]` and an `already_satisfied` issue; display “无需新增文件；未执行安装”, not a publication-success claim.
Task-list GET additionally retains references for up to four live waiting batches per instance even when their latest stage has aged out of the ordinary 50-entry recent ring (at most four extra summaries, bounded metadata reads only). Frontend should keep these waiting-batch entries reopenable, not discard them solely because a newer stage task exists.

A stage task may finish successfully with the batch awaiting_files. Do not fabricate a new TaskStatus `blocked`. Do not label the installation complete until its publication result says so.

`item_id` is stable for the lifetime of a batch, including version-only reference resolution and selection revisions. `user_selected` means explicit optional intent only; root is always false. An explicitly selected optional item retains user_selected=true when another selected item requires it and its current role/locked state becomes required/locked. Frontend must submit the complete user_selected item_id set, **not** filter by current role == optional. Backend keeps the optional-origin eligibility independently of the current role and computes the closure itself. Unselecting a requiring parent must not lose the child's independent intent.
Revision increments on accepted control/state transitions, not each progress chunk. Selection updates invalidate the previous selection token. While resolving a new choice, acquisition is disabled. After acquisition starts, selection is frozen; changing selection requires cancellation and a new batch.

`completed` counts files, not bytes. The optional byte counters describe only the current file transfer and may reset on retry or disappear between files. An unknown total is not zero: display downloaded MB without a percentage in that case. Finishing the transfer does not mean the file has passed verification or been installed.

Expected reason/error codes include `revision_conflict`, `request_id_conflict`, `context_stale`, `selection_incomplete`, `metadata_unavailable`, `budget_exceeded`, `download_unavailable`, `distribution_restricted`, `identity_unverifiable`, `unsafe_origin`, `hash_mismatch`, `artifact_invalid`, `artifact_unmatched`, `method_not_allowed`, `busy`, `expired`, `batch_unavailable`, and `recovery_required`. These codes do not replace visible messages/real blockers.

Errors use `{ error: string, message: string }` with 400 invalid input, 404 missing/non-owner, 409 conflict/state/budget eligibility, 413 upload limit, or 503 unavailable. A rejected admission has not started work. Once accepted, failures are exposed through receipt/task/batch; never infer a fresh operation from an HTTP timeout.

## 4. Matching, policy and commit

- Source candidates remain bound to canonical provider/project/version and expected hash/size. Identity and observed hashes remain distinct.
- Explicit canonical CF `allowModDistribution == false`: only official manual acquisition plus exact upload. No automatic official download or MR synchronization for that slot, even if a URL is present.
- Missing URL or retryable transfer failure alone is not restriction evidence. Exact MR synchronization may be offered if trusted identity and policy permit.
- MR sync is explicit only. It uses the original expected hash/size, validates returned canonical MR project/version/file and official acquisition origin, and verifies actual bytes again. It never searches by title or selects another version.
- No trustworthy supported hash/size: no exact upload/MR completion. Independent upload remains separate and does not resolve the original community requirement.
- Acquisition authorization binds the canonical frozen candidate/download set, actor, incarnation, metadata environment specification and preview revision. Preview local evidence may explicitly be unknown; unknown is not an empty or verified physical inventory. On the **first** acquire, consume the selection token, then allow one audited `preparation_snapshot` readiness coordination inside this newly authorized task, preserving existing owned/shared Sync/Diagnose cancellation and actual-drain semantics. This may repair cold inventory or legacy diagnostic facts without requiring a manual scan/reselection when the confirmed set and all already-established bindings remain unchanged.
- After readiness, establish the actual physical/runtime/installed-facts snapshot. Every binding that was already established by the preview must still match; establishing an explicitly absent/unknown proof is not permission to replace an existing binding. If readiness would add/remove a file from the confirmed download set (including a previously claimed installed requirement now needing download), change a chosen version/hash/size, alter an established physical/environment binding, or leave the selected closure incomplete: **download no JAR**, report `context_stale`/`selection_incomplete`, and require a new preview and explicit confirmation. Never silently rebase the choice onto the repaired snapshot.
- This readiness exception is only for first acquire after explicit authorization. Preview/GET never schedule Sync/Diagnose; legacy select/commit remain strict and never repair or revive authority. Acquisition retry/manual completion/final commit must validate the established acquisition snapshot rather than silently repairing it. A failed or cancelled first acquire does not restore its consumed selection token.
- Actual inspection may discover blockers or previously unknown requirements. It must not download additional JARs. Present them for a new explicit review or independent acquisition with proper evidence.
- New final plans carry a private v2/batch origin marker. Legacy `plans/:id/select` cannot toggle away mandatory members of such a plan. Their artifacts contain only the frozen effective selected set.
- Existing commit checks, selected-runtime fingerprint, final gate, no-replace publication, CommitJournal and recovery remain authoritative. A consumed plan is never made ready again after failure, expiry or partial publication.

## 5. Resource and lifecycle semantics

Recommended initial ceilings: metadata operation 30 seconds including queued/retry waits; concurrency 4; selected required depth 8; preview nodes 128; examined declarations 512; actual metadata HTTP attempts 64 and cumulative metadata bytes 32 MiB per operation, with existing 8 MiB per-response cap. A batch also has a cumulative budget to prevent repeated selection requests resetting it indefinitely. Selected unresolved required closure blocks acquisition. Unselected optional metadata may remain visibly unresolved.

Implemented metadata budget counters persist across select operations in the runtime batch: **256 actual HTTP attempts / 128 MiB decoded-response bytes cumulatively per batch**. Cache hits consume byte budget too; retries consume actual-attempt budget. Only normalized necessary fields are kept in the batch (URLs at most 4096 bytes, names at most 512 UTF-8 bytes); complete upstream project/version bodies are not retained by the batch.

Quantity/history limits: **32 live batches globally / 4 per instance**; **128 receipts per batch** (normal operations stop at 127, reserving one cancellation slot); **128 retained batches globally / 32 per instance**; **8192 retained/reserved receipts globally / 1024 per instance**. Admission reserves a live batch's remaining receipt capacity, so unrelated history cannot consume its manual-completion slots. Terminal or dead-runtime history charges only its actual retained receipts. History retention is 24 hours after the last accepted operation; count exhaustion refuses new admission rather than evicting an unexpired receipt and claiming a replay is new. Cleanup is bounded to eight expired batches/at most 1024 receipt leaves per write sweep, never GET. The private global index is `<instances_root>/.mcs/mod-additions/retention-index.json` (2 MiB cap); batch records are capped at 512 KiB and receipts at 16 KiB. Thus retained metadata has its own finite ceiling (64 MiB batch records + 128 MiB receipts + 2 MiB index), independent of the existing 2 GiB artifact/inspection quota. Waiting phases release worker permits, not count reservations or artifact leases.
Associated acquisition-stage Task files are capped at 16 KiB each (at most one distinct stage task per receipt), and one unconsumed Plan per batch is capped at 512 KiB. The same write-side sweep removes expired linked stage-task leaves and unconsumed Plan leaves, under the instance admission lock and original-root identity checks. An old interrupted latest-stage snapshot is terminalized before its batch owner link is retired. This adds ceilings of 128 MiB for retained stage tasks and 64 MiB for unconsumed Plans (386 MiB combined with the above batch/receipt/index ceilings), plus the existing one latest-task snapshot per instance. Published execution/consumed Plan history and audit logs retain their existing policies; pending journals are never removed by this sweep.

Preview expires after 15 minutes. Acquisition/manual waiting has a fixed one-hour deadline. Final Plan validity is at most ten minutes and never extends the batch deadline. GET and uploads do not slide expiry. Waiting sessions retain bounded storage, not execution permits. No automatic artifact retry is scheduled by GET, reconnect, refresh, or a failed POST response.
The bounded background expiry loop caps each scheduled deadline-check sleep at one second (subject to scheduling and owned-work drain) (maximum 32 live batches). Shortening the final-review deadline therefore does not leave the worker asleep until the former preview/acquisition deadline; expiry releases its private Plan/staging leases and live/reserved capacity. This is background work, never GET cleanup.

Cancel invalidates future actions immediately, but the batch remains busy until owned network/stream/hash/validation work actually drains. Then private artifacts may be cleaned. Already published files are never deleted by this cancellation mechanism. Expiry follows the same drain rule. Partial acquisition has zero changed_files; partial publication follows the existing journal/recovery path.

**Approved first-release restart policy:** runtime leases are not resurrected. Old unconsumed batches become `unavailable`, with explicit message that selection/download/upload authorization must be recreated. Historical verified files are not presented as available for continuation. No promise of cross-restart manual-upload retention. Existing commit history and pending recovery remain authoritative.

## 6. Persistence and read-only deployment gate

Private metadata lives under the existing pinned instance directory:

- `.mcs/mod-additions/batch-<batch_id>.json`: versioned batch record;
- `.mcs/mod-additions/request-<client_request_id>.json`: accepted operation receipt;
- existing `.mcs/mod-additions/staging/<task_id>/`: private artifact staging;
- existing plan/task/journal files remain in their current locations.

The private batch record must provide these gate fields without exposing secrets:

```ts
{
  schema_version: 2,
  batch_id: string,
  instance_id: string,
  instance_created_at: string,
  instance_dev: number,
  instance_ino: number,
  runtime_id: string,
  lease_owner: { pid: number, process_start_ticks: string, boot_id: string },
  phase: BatchPhase,
  expires_at_ms: number,
  worker_active: boolean,
  cancel_requested: boolean,
  plan_id: string | null,
  execution_task_id: string | null,
  // additional private actor, selection and artifact data; never expose raw record as API JSON
}
```

A read-only check_idle must treat live resolving/acquiring/inspecting work, and live unexpired selection_ready/awaiting_files/final_review leases as outstanding work/confirmation. Verify owner PID + `/proc/<pid>/stat` start ticks + boot ID **in the service namespace**, and the instance incarnation. PID alone is not sufficient. Expired or dead-runtime historical records are not permanently busy. If owner/incarnation cannot be safely established, report uncertainty instead of declaring deployment idle. Existing commit journal/drain checks still apply independently.

**Raw history after restart:** a `community_batch` Task with `batch_id` and raw status `queued`/`running`, or a receipt with raw status `accepted`, is not independent evidence of a live worker. Join it to the matching batch owner/incarnation. If that owner is definitively dead and no publisher/journal/recovery work is active, treat the stage/receipt as interrupted historical work, not permanent busy. Backend task GET/list projects such ownerless stage tasks to `failed`/`batch_unavailable`; receipt GET projects lost-lease acceptance to `unavailable`. These projections do not rewrite disk, restore authorization, or authorize POST replay. Missing/mismatching owner data remains gate uncertainty. Do **not** apply this exemption to TaskKind `install`, consumed Plans, partial publication or pending journals: the existing publication/recovery checks retain precedence.

**Publication UI versus deployment gate:** ownerless batch-associated `install` tasks with raw queued/running status project read-only to TaskStatus `failed`, phase `execution_unavailable`, and their Batch to `unavailable`; this means outcome unresolved, **not** successful installation, rollback, or proof that no file was published. A still-draining owned publisher remains submitted/active work. A pending journal matching **both task ID and plan ID** takes precedence as `recovery_required`, retaining recorded partial changes; an unrelated journal never relabels this task's historical outcome, but independently blocks instance admission/deployment. A matching durable terminal Install Task can establish its recorded outcome; journal absence or a dead owner alone cannot. Unreadable journal/identity/termination evidence remains uncertainty. Gate operators must retain the conservative raw-active Install block until task/plan/root-incarnation-bound termination or existing recovery evidence is verified; UI failed/unavailable projection is not an idle certificate. No production history rewrite or new commit authority is implied.
Public GET determines current availability from the current process's owned runtime registry, not just durable `worker_active` or file-state flags. No GET creates an owner, starts reconciliation, clones/extends a cleanup-owning lease, downloads, hashes, parses, writes, or deletes. Only bounded metadata reads and the existing read-only identity/stat checks are permitted. Startup/authorized mutation may reconcile orphan staging; it must never restore publication authority from persisted JSON alone.

## 7. Deployment and legacy behavior

- New community `/prepare` requests are rejected **before task creation, resolution, staging or download**, with 409 `{error:"community_flow_upgrade_required",message:"社区安装流程已更新，请刷新页面后先选择需要获取的文件"}`.
- No frontend fallback from a missing v2 route to old prepare. Backend/frontend version mismatch requires refresh/upgrade, not a second POST to another workflow.
- Existing independent `/upload` is unchanged. Legacy records remain readable. Existing prepared plans require their actual live authority; restart does not restore them.
- New v2 plans reject old boolean select. Publication and recovery routes stay in place.
- Deploy only after refusing new admissions and draining existing work, including pending publication/recovery checks. Do not cancel away published files.

## 8. Verification obligations

Tests must prove zero JAR/CAS acquisition during preview and selection, locked closure enforcement, unused optional branches not downloaded, exact version conflict handling, environment/inventory/incarnation/revision/actor binding, request receipts and lost-response replay safety, upload admission/stream limits and exact matching, restricted-source method exclusion, MR wrong-ID/hash rejection, cancellation drain, expiry/restart projection, old-route rejection, legacy-select rejection for v2 plans, recent batch reopening, actual JAR checks and unchanged publication/recovery guards.

Old strong prepare fixtures must be migrated to appropriate internal/new acquisition test entry points, not deleted. Keep an explicit old HTTP prepare rejection regression. No claim of live upstream or gameplay compatibility may be inferred from offline mocks.

## Implementation differences

Backend routes and Gemini-3.8 frontend integration are implemented. Parent offline regression passed (952 library + 29 other tests; 6 ignored), and Vite passed; no frontend tests, typecheck, browser or game acceptance was performed. Operational deployment evidence lives under `/data/srv/mcs/data/verification/mod-install-selection/` and remains separate from these checks. Actual integration details:

- New stage Task kind is `community_batch`. Stage task phase normally follows the corresponding BatchPhase (`resolving_metadata`, `selection_ready`, `acquiring`, `awaiting_files`, `inspecting`, `final_review`, or a terminal phase); upload reception additionally uses `receiving_upload`, cancellation admission uses `cancelling`, and owned-drain projection can use `finalizing`; existing readiness coordination may temporarily use existing scan/wait phase strings. Orphaned queued/running **stage** tasks are passively projected to TaskStatus `failed`, phase `batch_unavailable`, not left permanently running. No new TaskStatus was added. Task phase is diagnostic text, not a capability enum.
- `/batches` and all other documented batch POSTs, passive batch/receipt GET, and old `/prepare` rejection are wired. Actual JAR inspection creates the existing Plan; only existing `/commit` publishes.
- Public selection items omit inactive historical required-only nodes. Internal nodes/IDs and optional-origin eligibility survive revisions; `user_selected` remains independent of current role. An unversioned selected dependency first reuses a unique enabled canonical installed version, then checks canonical MC/Loader metadata and exact hash/size. Disabled, duplicate, incompatible, or exact-pin conflicts block rather than upgrade. A version-only declaration colliding with a separately created project node currently conservatively requires review rather than silently merging identities.
- Optional display names prefer verified direct cached labels, then at most eight direct project lookups within the remaining metadata deadline (at most one additional second and existing attempt/byte headroom). This does not resolve optional versions/closures; name failure never invalidates an otherwise complete selection.
- Read-only GET compares the stored environment-spec digest with current metadata (no JAR/runtime hashing). Unconsumed mismatches project `stale` without new tokens/writes. Consumed/submitted publication still takes precedence.
- Known metadata state/PID/recovery/delete-pending conditions close acquisition/retry/upload/MR-sync and commit capabilities, with a visible issue, without changing stored selection authority, revision or TTL. Acquisition POSTs recheck these conditions under the existing instance lifecycle gate before receipt acceptance; replay still precedes fresh admission guards. Stopped **or Crashed** with no PID/recovery satisfies the known-state check; actual commit retains its stricter existing final checks. Metadata-only selection and safe private-stage cancellation are not unnecessarily forbidden merely because the instance is running. `pin_mod_write_instance` alone does not establish stopped state.
- Concrete live/history/receipt ceilings and bounded cleanup are specified in §5. Completed zero-file acquisition means already satisfied, **not** a successful publication.
- Completed multipart receipts durably bind actual byte count and SHA-512 privately; any duplicate upload nonce returns 409 rather than asserting byte equality. JSON optional/file sets are order-normalized for replay, while duplicate entries remain invalid.
- POST acceptance is independent of response-time projections: create/select/acquire/sync return the accepted receipt snapshot without a second receipt/app lookup after spawning; upload/cancel also retain that snapshot. Batch-view failure yields **202 with `batch:null`**, not a definitive 4xx. Receipt/ledger/second-record persistence or receipt decoding with uncertain outcome yields **503 `outcome_unknown`**. Keep the original nonce and use receipt GET; neither 5xx nor receipt GET 404 authorizes automatic retry. JSON replay reads acceptance before current write-admission guards, and never re-reads a receipt just to build its response. Transient batch-view failure alone does not relabel known acceptance as unavailable.
- Cancellation revokes tokens/Plan leases and signals the existing worker before a fallible second-record save. A successful original stage is not automatically a successful cancellation: private receipts record cancellation intent, and GET verifies the actual cancellation/drain outcome. The late Work→Admission drain window releases the private lease without creating a second untracked worker.
- Offline focused verification: 34 batch tests pass (`review-capabilities-rerun.log`); final backend checkpoint `all-targets-review-final.log`: 951 library + 29 other tests passed, 0 failed, 6 ignored. Initial fixture/assertion failures and the capability-guard compile failure remain preserved alongside successful reruns. Further verification after follow-up edits is recorded in the backend handoff; this is not a deployment or gameplay-compatibility certificate.
