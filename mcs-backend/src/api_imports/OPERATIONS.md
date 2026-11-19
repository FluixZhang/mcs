# Installation operations: compatible registered-instance adapter

## Delivered boundary

Only a successful return from **this attempt's** durable registration creates an
`installation` Operation. `instance_id` remains a required, real registered
instance ID. `source_id` is the original installation task ID, with that ID and
`base|modpack` in safe context. The task owner is bound using the unified store's
internal owner field; no owner token is serialized in the Operation or its log.
No same-ID lookup, placeholder instance, imported archive inspection, isolated
provider browse, or instance deletion is projected as an installation operation.

The adapter first persists a running, instance-bound operation, then retains a
new exclusive scan log and an explicitly linked `installation` event, and only
then writes the succeeded outcome. Its result says `instance_created=true` and
`started_game=false`. The log contains a sanitized semantic completion summary,
not raw provider responses, signed URLs, local JVM paths or private actor tokens.
Detailed live installer logs remain on the existing actor-owned task interface.
The dedicated scan log follows the existing scan-log size/retention policy.

Post-registration log/event/history persistence failures are warning codes, not
installation failures or permission to remove installed files. Task responses
include `instance_created` and `installation_history` with the operation ID when
initial persistence succeeded, plus any warning issues. A failed initial history
write honestly reports history unavailable; it does not claim persistence.
Bridge setup remains the core registrar's existing best-effort post-commit step.
Optional mod-info synchronization is a separate follow-up operation/task, not an
installation rollback.

The existing registrar's fallible post-commit log branch is deliberately not
used. This adapter supplies `None` and owns its explicit log instead. If durable
registration itself returns an error, the result is **unconfirmed registration**:
we preserve the installed directory for recovery, publish no successful binding,
and never infer success from an arbitrary instance with the requested ID.

## Deletion safety

Unified DELETE remains terminal-only and uses the existing cleanup/tombstone
implementation. Only the explicitly owned scan log and linked operation event
are eligible; no installed instance, server.jar, world, shared CAS/cache,
source import archive, broad clear API or forget-instance API is touched.
Operation IDs are stable by instance/installation/source-task identity, so a
retry cannot legitimately create a second installation row or resurrect a
record deleted through the unified API. Task TTL/capacity eviction is independent
of SQLite operation retention.

## Explicit remaining work

- **Before successful registration**, creation/installation progress, blocked
  requirements, manual file uploads, resume and cancellation remain on the
  existing **actor-owned TaskDrawer** entry point. These are **not unified
  persistent history** and must not be presented as such.
- Failed/cancelled unbound tasks retain their real task outcome under the current
  task retention policy; this round does not invent an instance FK for them.
- Cancellation supports only the executor's existing admission rules: installation
  cancellation is for an idle blocked task, not an advertised running cancellation
  that the installer cannot safely honor.
- The successful registration-to-first-operation-write window is not one SQLite
  transaction. A crash there can leave a created instance without unified history.
  A later global unbound/actor-owned model or explicit transactional registrar
  handoff is required to close that window; no guessed replay/backfill is used.
- A crash/failure during final history persistence can leave a running row which
  existing supervisor recovery marks interrupted; the task warning must remain
  honest. Registration was not rolled back. Crash-atomic success provenance and
  recovery-aware finalization are a future registrar/store extension.
- A registrar error after durable insertion (for example supervisor restore
  failure) cannot currently return a typed committed receipt. We conservatively
  preserve the tree and report registration unconfirmed rather than fabricate
  success or an absent instance. Typed committed-with-warning registrar results
  remain a possible future core extension.

## Verification

- Host compilation only: `cargo check --lib --quiet` and
  `cargo test --lib --no-run --quiet` succeeded (existing warnings remain).
- Historical runtime verification used independent Docker Compose, invoked from
  `/data/srv/mcs`, but its configuration was incorrectly placed at
  `/tmp/mcs-installation-tests/compose.yml` rather than in a `/data/srv` service
  directory. This did not comply with the project's orchestration-location rule;
  future test Compose files must live in an approved service directory. The run
  had no network, a read-only container root and binary mount, executable `/tmp`
  tmpfs, and no production mounts. `api_imports::`: **57 passed, 0 failed**.
- Evidence is archived at
  `/data/srv/mcs-operation-tests/test-data/imports.log`. Cleanup confirmed no
  containers remained under project `mcs-installation-operation-tests`, removed
  the unused test binary and temporary Compose file, and removed their empty
  `/tmp/mcs-installation-tests` directory. No tests were rerun during cleanup.
- New coverage checks retained source identity and owner-scoped visibility,
  sanitized dedicated log ownership, history after task eviction, deletion
  preserving the installed server and source archive, post-registration log
  failure retaining succeeded/created with warning, unbound failure/cancellation
  without fabricated operations, and duplicate registration never borrowing an
  existing instance or deleting its tree.
- No host test/Java/MC execution, deployment or production-data mutation.
