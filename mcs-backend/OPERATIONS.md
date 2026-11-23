# Unified instance operations: current backend contract and coverage

Canonical wire types: `src/application/operation.rs`. All routes are merged into
the existing authenticated/CSRF-protected lifecycle router; no new auth boundary.

## API

| Route | Response |
|---|---|
| `GET /api/operations` | `OperationPage` |
| `GET /api/operations/activity[?instance_id=...&exclude_run=true]` | `{running, blocked, cleanup_pending}` exact actor-visible counts; run excluded by default |
| `GET /api/instances/:id/operations` | `OperationPage`; unknown instance 404 |
| `GET /api/instances/:id/operations/:operation_id` | `{operation, events, events_truncated}` |
| `DELETE /api/instances/:id/operations/:operation_id` | 204 only after cleanup and durable deletion |
| `DELETE /api/instances/:id/operations` | 200 `{cleared_operations, cleared_events, skipped_operations}`; no query parameters |

List query: optional `status=running|blocked|finished`, `before=<positive sequence>`,
`limit` (default 100, clamped 1..500); global list additionally accepts `instance_id`.
Instance path always overrides the query instance. Page shape is
`{items: Operation[], next_before: number|null}`. Sequence is a stable insertion
cursor, descending, NOT an update timestamp. A null cursor means no more rows.
Activity counts are not page-limited. Details include newest-first internal events
up to 500, with `events_truncated=true` when more exist.

`Operation` fields: `id`, `sequence`, `instance_id`, `kind`, `source_id`, `context`,
`status`, `phase`, `started_at`, `updated_at`, `finished_at|null`, `progress|null`,
`result|null`, `blockers`, `capabilities`, `logs`, `cleanup`. `owner_sub` is an internal
Rust-only binding persisted separately in SQLite; it is never serialized to clients.

- `id` is opaque `op-<sha256>`, derived from the exact instance/namespace/source-ID
  tuple. A namespace/source-ID must identify a single logical user operation.
- Status has ONLY running, blocked, finished. Finished does not imply success.
- `progress={completed,total|null,unit}`. Phase is executor-owned.
- `result={code,payload,item_results,issues}`; `issues`/`blockers` entries are
  `{code,payload}`. A successful install with failed post-refresh stays succeeded
  and carries a warning issue, not a fabricated rollback/failure.
- `capabilities` contains `delete`, compatibility aliases `cancel_url/resolve_url`,
  and nullable `cancel_action/resolve_action` with `{method,url,body_schema,identity}`.
  Native/batch adapters expose only actions supported by the real executor and
  revalidate them on reads. Short operations generally have no cancel/resolve.
  There is no generic mutation dispatcher: use the explicit executor protocols below.
- `logs=[{kind,id,owned}]`; kinds run/scan map to existing log endpoints. No path
  supplied by clients is interpreted. Unknown ownership is never cleaned by guess.
- `cleanup=retained|pending|failed`, separate from operation outcome.
- Current timestamps are zero-padded decimal epoch-ms strings. Reliable legacy
  run timestamps are retained verbatim, including historical date strings.

## Persistence and safety

SQLite schema v4 contains operation documents, indexes, explicit event/log references,
persistent deletion tombstones and private actor ownership bindings. Run begin/state/save and the corresponding
Operation write share the SAME transaction, preserving fail-closed process launch.
One run is one operation through start to stop/crash/spawn failure. After supervisor
restart an unknown execution is interrupted, never falsely crashed or PID-adopted.
Existing process recovery checks remain authoritative.

Historical backfill imports reliable run IDs only. Historical events join only by
an explicit run ID, never PID/time/name or an assumed equality of log/run IDs. New
events may additionally join an existing Operation through a previously registered
exact log-ownership reference. This NEVER creates an Operation: there is no event-
to-operation replay projection, so ambiguous legacy events stay legacy events. New
run events carry `unified_operation_id`; their log ownership requires the manager's
direct observation of that current log.

Managed run logs now live at `<instance>/.mcs/runs/<log_id>.log`; scan logs stay
under `.mcs/scan-logs`. Before upgrading, follow the offline
[run-log migration procedure](../doc/run-log-migration.md). It preserves log IDs
and operation references without rewriting the database. Cleanup never falls
back to Minecraft's `logs/` or the legacy `logs/runs` namespace.

Deletion: 409 for nonterminal operations, unknown process ownership, live executor
writers, or incomplete cleanup; 404 for missing/scoped-away rows. The lifecycle gate
excludes start/instance deletion; SQLite cleanup intent excludes late operation and
linked-event writes. Cleanup removes owned, non-shared run/scan logs, the reserved
`<database-parent>/operation-workspaces/<operation-id>` workspace, and explicitly
manifested community-batch staging via the narrow executor cleanup described below.
Directory components are opened without following symlinks; recursive cleanup never
follows child links. No installed file, shared metadata/cache, commit/recovery
journal, broad clear API, or forget-instance API is touched.

Cleanup failure retains the finished row as cleanup=failed (and delete capability)
for retry. A crash after partial cleanup retains pending intent; DELETE is idempotent
for missing owned resources. Successful deletion commits a tombstone so retries,
late writes and old lifecycle saves cannot resurrect the record. Internal events
linked solely to the deleted operation are removed; shared/unlinked legacy events
are retained. Underlying lifecycle run records remain the supervisor's history.

Bulk clear applies the same deletion protocol to all actor-visible finished records
in scope, **except it never unlinks runtime logs**. Running/blocked records are
not candidates. `skipped_operations` counts terminal candidates guarded by live
writers or unresolved run ownership. A cleanup failure stops the sweep, leaves
the failed record retryable, and does not undo records already cleared. Clients
should reload after failure or disconnect before retrying. Bulk clear also removes
legacy events in this instance up to the timeline cursor captured at admission.
Events linked to a remaining operation, carrying its exact source/log identity,
or referring to the current run log are retained. Ambiguous legacy cleanup is
deferred while a mod executor is busy or runtime ownership cannot be confirmed.

## Executor handoff and coverage boundaries

`Application::persist_operation(Operation)` is the explicit adapter entry point.
It intentionally does NOT acquire the lifecycle gate (callers may already hold it).
Persist Running before side effects, update the SAME ID through all steps, and
persist Finished only AFTER publication, all owned writes and log footers drain.
After terminal state, identity/result/ownership cannot be rewritten. Error payloads
must be structured and sanitized; never copy secrets, command environments, raw
provider responses, or private import-owner tokens into public results.

Delivered by the foundation/native/community-batch integration: model, SQLite,
query/activity/detail/delete APIs, run transaction mapping, native sync/diagnose,
and one-row v2 community batches including blocked continuation and exact staging
cleanup. Generic restart handling interrupts known ephemeral run/native executors;
other kinds remain blocked for their owning executor to establish resumability.

Native mod diagnosis distinguishes duplicate archives from ambiguous dependency providers.
`duplicate_groups` compares full SHA-512 hashes and actual root mod declarations (including
multiple root IDs in one Forge descriptor), never a shared alias or bundled library.
Counts distinguish enabled copies from disabled alternatives. A current saved report from an
older backend is projected on read without writing it or scanning jars. Without `local_facts`,
only primary IDs and recorded file hashes can establish a duplicate.

An `ambiguous_provider` verdict is not an archive-duplicate warning: more than one enabled
file can supply a dependency via an alias or embedded mod. Descriptor depth alone does not
establish which version the loader selected. The diagnostic therefore keeps the alternatives
instead of assuming the standalone jar wins or claiming the constraint is satisfied.

Other adapter work is documented in its own sections below. Instance installation
history after successful registration is covered by `src/api_imports/OPERATIONS.md`;
pre-registration work remains on the actor-owned TaskDrawer.

Explicit remaining boundaries at this handoff:
- Local `upload_inspect -> plan -> install` without `batch_id` is now adapted as
  one actor-bound `mod_local_install`; see the final contract and takeover evidence
  below. Historical unbound uploads are not retrospectively guessed.
- Mod enable/disable/delete/impact/metadata-clear adapters are assigned separately
  to coverage-review; this native/batch adapter does not auto-create them from events.
- Unmanifested legacy staging is not guessed or broadly swept by Operation DELETE.
- No generic cancel/resolve mutation engine is implemented. Existing executor
  confirmations and safety checks remain mandatory.
- Instance deletion and its delete_failed events MUST NOT become user operations.
The user-owned mc-bridge submodule and untracked libraries directory are untouched.

## Short-operation adapters (separately implemented follow-up)

The handler adapters now call `short_operation::ShortOperation` for properties
form/raw writes, JVM edit/argument-file import, Java preparation through application,
Bridge preferred/explicit-artifact install and uninstall, and file
edit/create/upload-commit/move/delete. Direct registration writes a finished
`instance_register` only after its durable instance FK exists; a rejected new-ID
registration never invents an instance or attaches its failure to another one.
Instance DELETE and delete_failed events are NOT adapted into operations.

Existing executors remain authoritative for gate/confirmation/revision/path/quota
checks. Admitted mutations persist Running before execution; a failed Running write
prevents the mutation. Owned HTTP tasks retain work through the terminal write.
File operations finish within the existing lifecycle lease, after filesystem work
and intent/result audit drain; their events carry the precise unified_operation_id.
Network upload staging remains outside the gate and is not a separate operation:
its admitted commit is tracked, not failed/cancelled pre-admission transfers.
No short operation claims ownership of backups, installed files, journals, shared
Java runtimes, Bridge artifacts or native caches; cancel/resolve URLs stay null.

Successful payloads contain business summaries, not request copies: files contain
validated relative target/destination, action, one requested item and applicable
byte count; properties form writes contain validated schema field names/count,
while raw replacement names only server.properties plus byte count; JVM summaries
contain structural field names and argument count, never argument values. Java
reports the applied major/MC version, or a safe preparation phase and reason code.
Bridge install uses the executor receipt's artifact/version. Uninstall returns only
a bool from the existing service: `observed_before` is explicitly a prior read-only
artifact/version observation, NOT an atomic receipt of the removed artifact.
Properties values, file bodies, Java paths, JVM flags and raw error text are absent
from operation payloads. Stable status-derived issues distinguish invalid input,
missing resource, state/revision conflict, required revision, limits and capacity;
Java recommendation/preparation failures have their own reason codes.

HTTP 202 file finalization warnings finish as `committed_unknown`, with committed,
requires_reload and durability_warning true, never as an ordinary uncommitted
failure. Audit failure adds an issue. A properties write followed by response-read
failure records the committed write with a warning. Terminal-persistence failure
preserves the executor response rather than inviting duplicate mutation: a safe
server diagnostic is emitted, the durable Running row remains for reconciliation,
and file successes also expose X-MCS-Operation-Audit-Pending: 1. There is no new
terminal-write retry queue; callers must not interpret a lingering Running row as
proof that a committed write did not happen. The pre-existing properties snapshot
race and Java same-ID recreation window are not repaired by this handler adapter.

Thirteen focused tests were added (three helper tests, eight scratch SQLite/router
tests, two offline Java preparation tests). They cover safe summaries, failures,
Running-write fail-closed behavior, committed responses despite terminal-write
failure, all five file mutation actions, 202 semantics, record/resource separation,
Bridge branches, JVM edit/import/revision checks, registration and instance-delete
exclusion. Compilation/runtime evidence for this follow-up is separate from the
foundation results below; unexecuted tests are not claimed as passing.

Initial short-adapter handoff encountered a concurrent Native test-fixture compile
blocker; it was fixed. The subsequent successful compilation and runtime evidence
below supersede that initial attempt. Run fault-injection filters with one test
thread to preserve their fixture isolation.

Follow-up revalidation (supersedes the initial handoff blocker above): host
`cargo test --lib --no-run --message-format=json` completed successfully. The
resulting binary was copied to the separate read-only test mount as
`test-data/bin/lib-tests-short-review` (SHA-256
`d9017613cdd051dab089706af6a16f93cb52c2a8b44e5413b788ec83b9e067c4`). From
`/data/srv/mcs-operation-tests`, the isolated Compose service ran
`/tests/lib-tests-short-review short_operation --test-threads=1`: **13 passed,
0 failed, 972 filtered out**. Evidence: `test-data/short-review.log`; build evidence:
`/tmp/mcs-short-review-build.jsonl` and `/tmp/mcs-short-review-build.stderr`.

The two initially failing test fixtures were corrected without weakening outcome
assertions or changing production handlers. File move now uses the directory
entry's metadata revision, not edit's content-hashed text revision; the test also
asserts these differ. The Bridge missing-artifact test now supplies an agreed
NeoForge loader/version and readable loader args, so it reaches the intended 422
artifact-selection branch. A vanilla fixture has no Bridge target and the existing
service maps that manager error to 503; this pre-existing mapping was not changed.
The Bridge fixture additionally asserts the exact no-matching-artifact reason.
All file-action success, operation-count, resource-retention and Bridge outcome
assertions remain intact. No production data, services or deployment were touched.

## Small mod mutation adapters (verified follow-up)

The existing single-enable executor, disable-clients batch, confirmed impact
single disable/delete and cascading commit, and metadata-clear handler now persist
one Running operation per admitted user action, not one operation per changed
file. Lifecycle leases, pinned instance descriptors, force/risk acknowledgement,
confirmation-token binding, generation/hash validation and target collision checks
remain the mutation authority. Admission/extractor failures before reaching the
executor are not fabricated as instance mutations.

`mutations::audit::Audit` links the exact event via unified_operation_id and the
newly allocated, exclusively owned scan log. Existing scan ID prefixes remain
modchange/modbulk/moddis/moddel/modclear, and legacy plan fields (including
cascade_count), response fields and successful-log wording remain compatible.
Confirmation tokens are removed from persisted event plans and are not copied into
operation payloads or scan logs. Deleting a finished operation can remove its
owned scan log/events; it never removes, restores or toggles mod files, and never
invokes broad metadata/cache clear as record cleanup.

Results retain confirmed changed, failed and skipped items with exact counts and
partial status. Arrays/item_results are bounded to 64 entries each with explicit
items_truncated/per_list_limit markers; counts are not truncated. A successful
rename/unlink is recorded as changed even if subsequent directory fsync or state
publication fails: the issue requires reload, and batches stop rather than silently
continuing past that warning. Metadata/cache invalidation, scan-footer/event-write
failures are issues, not fabricated rollback. Metadata-clear uncertainty is marked
for verification instead of claiming all namespaces were definitely untouched.

Follow-up diagnosis admission is disconnect-owned and runs after releasing the
publication lease. Failure to admit adds diagnosis_admission_failed; an admitted
follow-up is linked by its real diagnosis_task_id. Its later independent failure
does not rewrite a successful mod mutation as failed. Operation terminal-write
failure still follows the shared helper's honest-response policy; no new retry
queue is introduced.

Verification: host `cargo test --lib --no-run --message-format=json` succeeded.
One stripped-debug test copy (about 99 MiB) was retained at
`/data/srv/mcs-operation-tests/test-data/bin/small-mod-review`, SHA-256
`46a698003128c27dfca0c7f3535be61b998fcedb2228f204e4f0a816257cb846`.
From the isolated test service directory, Compose ran this binary with one test
thread: `api_mods::` produced **253 passed, 0 failed, 1 ignored** (including all six
new small_mod tests); `short_operation` produced **13 passed, 0 failed**. Evidence:
`test-data/small-mod-regression.log`, `test-data/small-mod-short-regression.log`,
`/tmp/mcs-small-mod-build.jsonl` and `/tmp/mcs-small-mod-build.stderr`.
The six new tests prove exact partial changed/failed/skipped accounting, safe token
handling, single and cascading operation identity, stale-confirmation failure,
metadata-clear/file separation, exclusive log cleanup, committed rename despite
state-write failure, and an actually failed follow-up diagnosis retaining a
successful enable outcome. No host Java/MC execution or production mutation ran.

### Ownership and Bridge association review fixes

A planned scan ID is not ownership: short operations now persist Running with no
log reference. `Audit::start_log` first completes exclusive `begin_scan_log`, then
sets started and claims that exact created log. Creation failure leaves both false;
closing/deleting the failed action cannot append to or remove an existing log.
The new same-ID collision test checks the durable Running/Finished rows, byte-for-
byte preservation through close_log, and record deletion with the foreign log intact.
A crash after exclusive creation but before association can leave an unclaimed log;
we do not infer ownership and delete potentially unrelated resources to hide it.

Bridge handlers explicitly pass their mutable ShortOperation to the existing
Bridge service executor. Preferred/explicit installation, actual uninstall and
no-op uninstall now link exact scan IDs and unified_operation_id events, without
searching timestamps or the latest event. The original public Bridge service
methods remain compatible wrappers for callers without a short-operation context.
Only exclusively created logs are claimed. Post-commit log creation, ownership
persistence, footer or event failures become stable warnings, not fake installation
failure; failure to create a log never triggers an unrelated fallback log.

Added HTTP success/detail/delete coverage for preferred and explicit Bridge
installation and uninstall. Deleting one history row removes only its linked log
and event, leaving another action's log, an unrelated legacy Bridge log, installed
JAR/receipt, private CAS object and artifact manifest intact. After business
uninstall, deleting its history never restores the JAR. Another test forces scan
log creation failure and checks committed success, exactly linked event with no log
ownership, and retention of both artifacts and the obstructing unrelated file.

Fresh host test compilation succeeded; the same single stripped test copy was
replaced, not duplicated. Current SHA-256:
`2f610a4f14d7ff554099d1241407a1aa9239607f3db0092634bd3fed8612b572`.
Isolated `short_operation`: **15 passed, 0 failed** (`test-data/short-audit-review.log`).
Isolated `small_mod`: **7 passed, 0 failed** (`test-data/short-audit-small-mod.log`).
Broader `api_mods::`: **247 passed, 7 failed, 1 ignored**; all seven small_mod tests
passed, including collision protection. The seven failures are in the separately
owned additions/batches/unified tests, each at `unified.rs:160:61` (`Option::unwrap`
on None), handed back without modifying that subsystem. Evidence:
`test-data/short-audit-mod-regression.log`.
Broader `bridge`: **76 passed, 1 failed** (`test-data/short-audit-bridge-regression.log`).
The failing runtime-root configuration test expects the environment variable to be
absent, unlike the Compose service's MCS_BRIDGE_RUNTIME_ROOT=/tmp/op-bridge. Its exact
isolated rerun using `env -u MCS_BRIDGE_RUNTIME_ROOT` passed **1/1**, without source
or assertion changes (`test-data/short-audit-bridge-env-test.log`).
These results supersede the earlier all-green snapshot for this newly built binary;
they do not claim the concurrent batch subsystem is green.

## Foundation verification evidence (historical snapshot, not final integration)

- Host compilation only: `cargo check --lib --quiet` and
  `cargo test --lib --no-run --quiet` succeeded (existing warnings remain).
- The foundation run originally used an incorrectly placed scratch Compose file.
  It has now been moved to `/data/srv/mcs-operation-tests/compose.yml`; all further
  Compose invocations run from that service directory. Test binaries/evidence are
  in `/data/srv/mcs-operation-tests/test-data/`. The old scratch directory was removed.
  Runtime tests use a read-only test binary mount, an exec
  tmpfs under `/tmp`, no production volumes, and `network_mode: none`. No host
  Java/MC execution, deployment, or production-data mutation was performed.
- Foundation isolated library run: **958 passed, 0 failed, 6 ignored, 4 filtered out**.
  Three excluded tests need external provider access (the three api_modpack
  version/search tests); they returned 502 under network isolation, not tested
  to completion here. The fourth expects the default bridge root while this run
  overrides that root into scratch; it was then run separately with the override
  cleared: **1 passed**. Preserved evidence now lives at
  `/data/srv/mcs-operation-tests/test-data/lib-final.log` and `default-root.log`.
- The ten new focused tests passed in the final run: transactional run rollback,
  one-row lifecycle/tombstone replay prevention, state/cursor/summary/identity,
  failed cleanup retry/reopen/write exclusion, shared-log ownership, interrupted
  recovery, v2 migration without guessed grouping, HTTP auth/CSRF/scope/terminal
  deletion/unknown ownership, exclusive-resource cleanup, and symlink-safe retry.
- `git diff --check -- mcs-backend` passed.

## Round 2 contract: native tasks and complete community batches

The following native/community-batch adapter is implemented. Verification evidence
separates tested behavior from remaining integration work. Short mutation/clear
handlers are owned by other agents and are not rewritten by this adapter.

- Activity: `GET /api/operations/activity?instance_id=<optional>&exclude_run=true`
  defaults to excluding `kind=run`; `exclude_run=false` explicitly includes it.
  All three counts are exact SQL aggregates, actor-scoped, never a 500-row estimate.
- Additive Operation field `context` contains navigation IDs and resource bindings, e.g.
  `{batch_id,task_id,execution_task_id,plan_id}` for `kind=mod_install_batch`, or
  `{task_id,depends_on}` for `mod_sync` / `mod_diagnose`. No authorization tokens,
  import owner tokens, staged paths or provider credentials are copied here. Batch
  cleanup additionally stores `staging_task_ids` and `instance_identity`
  (`created_at`, device/inode) from its validated source record/root descriptor.
- Batch: `kind=mod_install_batch`, `source_id=batch_id`. Native standalone scans:
  `kind=mod_sync|mod_diagnose`, `source_id=task_id`. Optional context IDs are null
  when not yet allocated. `resolve_url` for an owned active/waiting batch is GET
  `/api/instances/:id/mods/additions/batches/:batch_id`, used to reopen the existing
  ModAdditionsDialog with `context.batch_id`, never to POST a cached authorization.
- Batch identity is `(instance, mod_batch, batch_id)`: metadata resolution, optional
  selection, downloads, missing-file upload, inspection, final review, commit and
  refresh all update that one row. Child task IDs are navigation/event links, not
  repeated top-level operations. Outside installation, diagnose's automatic sync
  remains an independent native Operation linked by exact `depends_on`; an already
  active manual/shared sync also retains its own identity and cancellation owner.
- SelectionReady/AwaitingFiles/FinalReview map to blocked, NOT finished. Recovery
  journal/unknown publication maps to blocked until the existing executor can
  establish the actual outcome. Losing a process/staging lease after restart does
  NOT recreate authorization: show unavailable/expired when that is the executor's
  real outcome. Generic restart logic must not blindly finish future executor kinds.
- Additive capabilities `cancel_action` and `resolve_action` describe
  `{method,url,body_schema,identity}`; existing `cancel_url/resolve_url` remain
  compatibility aliases. A null action means unavailable; capability is revalidated
  against the real executor before exposure. Identity is `admin` for native scans,
  `operation_owner` for actor-bound community batches. Unified list/detail/delete
  and summary must hide other actors' private batch rows, even from another admin.

### Actual existing action protocols (no new mutation engine)

1. Native sync/diagnose cancel: `POST /api/instances/:id/mods/operations/:task_id/cancel`,
   no request body, admin auth plus Origin/X-MCS-Request. Cooperative cancellation;
   saving/publishing can return 409, and cancel acknowledgement is NOT completion.
2. Batch resume: `GET /api/instances/:id/mods/additions/batches/:batch_id`, no body,
   same actor as batch creation. Reopen the existing installation dialog using
   `context.batch_id` (and task ID when present). GET does not hash, download,
   create work or restore expired authorization. Read its current capabilities and
   revision/token before the existing select/acquire/upload/commit interaction.
3. Batch cancel before submission: `POST .../batches/:batch_id/cancel`, JSON
   `{client_request_id: <fresh 16..64 ASCII alphanumeric/hyphen/underscore nonce>}`,
   same actor plus CSRF. Idempotent request receipts remain authoritative. Already
   submitted publication cannot be withdrawn by this batch-cancel endpoint. For
   a still-cancellable submitted task, the action instead points to
   `POST .../mods/additions/tasks/:execution_task_id/cancel`, with no body. That
   route validates the batch actor; publishing/saving/finalizing is not advertised
   as cancellable. Acknowledgement is cooperative, never a promise to roll back
   published files. The final source task/journal remains authoritative.
4. Missing files: the resumed BatchView supplies file IDs and allowed methods.
   `POST .../batches/:batch_id/acquire` retry body is
   `{action:"retry",expected_revision,file_ids,client_request_id}`. Exact-upload
   endpoint `POST .../batches/:batch_id/files` is multipart with text fields
   `client_request_id`, `expected_revision`, then one `file`; exact hashes remain
   mandatory. These are dialog actions, NOT an automatic generic resolve POST.
5. Final review: existing `POST /api/instances/:id/mods/additions/commit` with
   `{plan_id,confirmation_token,acknowledge_risks:[]}` from a newly read authorized
   BatchView. Tokens are never copied into Operation.
6. Publication recovery resume: `GET .../mods/additions/recovery`, same actor, then
   the existing explicit recovery confirmation UI may call
   `POST .../mods/additions/recovery/confirm` with
   `{action:"accept",confirm_token,expires_at_ms}`. The real security policy
   disables automatic rollback (`can_rollback=false`); do not advertise it. No
   Operation action silently accepts, deletes the journal, or restores a commit token.

An install with published files and failed post-refresh stays succeeded with a
`refresh_failed` issue. An unknown/partial publication is not a normal failed/no-
changes result. Capabilities never bypass inode/incarnation, actor, journal, plan,
cancellation or publication checks in the existing executors.

### Exact community-batch resource deletion

Each admitted stage durably adds its exact task ID to the batch resource manifest
before that stage can allocate a spool. Operation snapshots retain that manifest
and the source instance's creation/device/inode binding. On terminal DELETE, the
lifecycle gate plus a non-waiting plan-lock acquisition exclude admissions; the
narrow executor cleanup revalidates owner/root/batch identity, refuses live writers
and staging leases, and refuses a pending publication journal. It then cleans only
`<instance>/.mcs/mod-additions/staging/<admitted-task-id>` and the exact bounded
file-index spools allocated by those admitted stages. No prefix/mtime/filename
guess is used to select an unrelated task. Existing RAII cleanup normally removes
these resources before Finished; DELETE can retry leftover cleanup after failure.

Other batches' spools, all source batch/task/receipt history, installed JARs, shared
cache and commit/recovery journals remain untouched. Ambiguous/unmanifested old
spools are deliberately not claimed. Failed RAII quota charges retain the original
executor's policy (until restart reconciliation); deleting a history row does not
invent a quota refund. A symlink/live-lease/identity failure retains cleanup=failed
and the finished record so an explicit retry can complete safely.

### Native/community-batch verification at current handoff

All runtime runs below use `/data/srv/mcs-operation-tests/compose.yml` from that
service directory, `network_mode: none`, no production volumes, read-only test binary
`/tests/mod-round2-tests`, and executable scratch `/tmp` tmpfs. Only that existing
binary alias is updated; no extra large binary copies are retained by this adapter.

- Current `cargo test --lib --no-run --quiet` succeeded before the runtime runs.
- `unified_`: **9 passed, 0 failed** (`test-data/round2-unified-final.log`). This
  includes real HTTP cancellation, one-row metadata/acquire/upload/review/commit,
  exact owner-scoped IDs, no duplicate installation-owned native steps, no token
  copying, RAII staging drain, actual terminal HTTP DELETE of exact leftover staging/
  spools/logs while preserving installed files/other spools/source history/journal,
  symlink failure with cleanup=failed and successful retry, real lease loss on
  restart, pending publication surviving restart until explicit accept, sanitized
  success-with-refresh-warning, and retry after injected snapshot persistence failure.
- `api_mods::additions::`: **151 passed, 0 failed, 1 ignored**
  (`test-data/round2-additions-regression.log`), including existing publication,
  recovery, actor/lease, custom-language/runtime and local-upload TaskDrawer tests.
  This preserves those local-upload executors; it does not claim their unified
  Operation adapter is implemented.
- `mod_operations::`: **18 passed, 0 failed**
  (`test-data/round2-executor-regression.log`): existing lock/publication/cancellation/
  shared-owner/drain invariants remain intact.
- Broad `api_mods::` run: **244 passed, 3 failed, 1 ignored**, documented rather than
  hidden (`test-data/round2-mods-regression.log`). The current small-mod adapter work
  must restore existing bulk count/log-footer and deletion log-ID contract checks;
  those mutation/clear implementation files are owned by coverage-review.
- `application::sqlite::`: **21 passed, 0 failed**
  (`test-data/round2-storage-final.log`), including exact counts beyond 500 rows,
  instance/owner/run filtering, future executor recovery, and tombstone/log ownership.
  The stale unrelated-log fixture was corrected to use a different exact ID with
  the same timestamp-looking prefix; its original no-guessed-grouping assertion
  remains and now passes.

These are historical native/community-batch subset results, not final-tree evidence.
The later local-upload implementation and final combined regression are documented
below; pre-registration installation remains in its actor-owned TaskDrawer.

## Local-upload integration contract (implemented; verified)

- `kind=mod_local_install`, namespace `mod_local`, `source_id` is the ORIGINAL
  upload-inspection task ID, not the later execution task or plan ID. Upload/body
  receive, inspection, preparation scans, final confirmation, commit and refresh
  update ONE Operation. Local steps do not create extra top-level native operations.
- `context={flow:"local_upload",batch_id:null,source_task_id,task_id,plan_id,
  execution_task_id}`. Nullable IDs are null until allocated. Resource bindings
  also retain the exact upload-stage task and instance incarnation for safe cleanup.
- Blocked final review: `resolve_action={method:"GET",
  url:"/api/instances/:id/mods/additions/tasks/:source_task_id",body_schema:null,
  identity:"operation_owner"}`. The compatibility `resolve_url` is that same GET.
  Hydrogen should reopen the existing local-upload confirmation dialog with this
  task's current real `Task.plan`; do not treat preparation success as installation
  completion or copy/replay a token from Operation.
- During submitted execution, the GET target is the exact execution task ID so
  existing progress interaction can resume. `context.source_task_id` remains fixed.
  Publication recovery uses the existing same-owner recovery GET and explicit
  accept confirmation, never automatic rollback.
- Cancel: existing `POST /api/instances/:id/mods/additions/tasks/:task_id/cancel`,
  no body, same owner plus CSRF; target the original task during receive/review,
  and the exact execution task after submission when the executor can cancel.
- The private plan stores an explicit `source_task_id` binding for new uploads.
  No historical upload/plan is grouped by timestamps, filenames or nearest task.
- Cancellation/expiry/unavailable lease are real terminal workflow outcomes only
  after owned writes drain. A pending/unknown publication remains blocked.
- Terminal DELETE cleans the exact original upload staging directory and explicitly
  owned logs, not installed files, other stages, plans/receipts or recovery journals.

The implementation in `service/local_operations{,/projection}.rs` now supplies this
contract. `task_id` points to the original upload task until execution is allocated;
`plan_id` and `execution_task_id` are nullable. GET resolve has no request body;
POST cancel has no request body. Neither action is a generic mutation dispatcher.
At takeover the local test module was empty. Six local tests now exercise the
real preparation/commit pipeline, actor visibility, exact operation deletion,
cancellation, expiry/aborted receive, durable SQLite reopen, live unavailable
leases, and pending/unknown publication. Unknown submitted publication remains
Blocked with inspect-only recovery GET; it is not advertised as safe to retry.
An unavailable unsubmitted plan with a live staging lease remains Blocked and
cancellable until that lease drains. Source markers/receipts are retained after
Operation deletion; they cannot resurrect a tombstoned operation.

## Takeover revalidation and P1 corrections

The previous executor's fixes were present and verified by runtime regression:
- `operation_recovery_finishes_short_namespace_and_installation_with_verification_and_allows_delete`:
  exact short-namespace and installation attempts become terminal `outcome_unknown`
  after restart, with verify-state/no automatic retry semantics; future executor
  kinds still require their own lease reconciliation.
- Both `unified_native_*_log_collision_never_claims_writes_or_deletes_existing_log`
  tests preserve colliding standalone/child logs. Ownership is recorded only after
  successful exclusive creation; failed create does not append a footer or delete.
- `unified_cancelled_publication_keeps_cancellation_and_partial_effects` preserves
  `cancelled` plus partial-publication details. Batch terminal projection calls
  `finish()` before accessing result, so the previous missing-result panic is fixed.

The local follow-up changes only the local projection/tests and two existing
TaskDrawer privacy assertions (other actor/replaced incarnation is now hidden,
not an exposed token-less task). Existing GET read-only and confirmation checks
remain asserted. No frontend, user mc-bridge, untracked libraries, production
instance, deployment or commit was changed by this takeover.

### Final-tree verification evidence

- `cargo test --lib --no-run --message-format=json`: exit 0, 33.87s.
  Build output: `/tmp/mcs-takeover-final-build.{jsonl,stderr}`.
- The existing `/tests/mod-round2-tests` alias alone was refreshed with `strip -o`;
  it is 58 MiB, SHA-256
  `97eb94ea9709b07fa33b8df647c8a16e80eb7fbbf9ff75c41a716b9eaad5585b`.
- Isolated Compose, no network, read-only test mount, scratch-only writable paths:
  full lib **1005 passed, 0 failed, 6 existing ignored, 4 filtered**, 151.66s.
  Evidence: `/data/srv/mcs-operation-tests/test-data/takeover-accepted-full.log`.
  This includes all six local tests, the stricter TaskDrawer tests, the P1 tests
  named above, and existing short/small-mod/native/batch/Bridge regression.
- The fourth filtered test is not omitted from acceptance:
  `bridge::ipc::tests::from_store_resolves_runtime_root_from_env_and_rejects_relative`
  was run separately with `env -u MCS_BRIDGE_RUNTIME_ROOT`: **1 passed, 0 failed**.
  Evidence: `test-data/takeover-accepted-bridge-default.log` in the same test service.
  The regular suite retains Compose's `/tmp/op-bridge` for actual process startup;
  unsetting it globally makes startup fixtures touch a read-only default path.
- Exactly three external-network tests were intentionally skipped, all under
  `api_modpack::api_modpack_tests`: `test_mc_versions_endpoint`,
  `test_modrinth_search_all_conditions_and_sorting`, and
  `test_modpack_versions_and_changelog_endpoints`. No production/provider access
  was enabled to make these pass. The six pre-existing ignored diagnostics/audits
  were not enabled. Thus combined executed evidence is **1006 passed, 0 failed**,
  not a claim that external-network or ignored diagnostics passed.

Earlier failed runs remain in `test-data/takeover-initial-full.log` and
`test-data/takeover-final-full.log`: the old privacy expectations were corrected,
and Bridge environment-sensitive assertions were separated rather than weakened.
No remaining failing test was observed in the accepted isolated execution. Missing
or unverifiable submitted publication intentionally stays blocked for executor
reconciliation; a GET must never invent a recovery token or retry authority.
