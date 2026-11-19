# Managed process logs: `logs/runs` → `.mcs/runs`

This is an **offline deployment prerequisite**, not an online migration. The code
and utility do not prove production has been migrated. The production operator
must execute and record the following procedure before enabling the new backend.

## Storage contract

- Supervised stdout/stderr: `<instance>/.mcs/runs/<log_id>.log`, with the bounded
  rotation sibling `<log_id>.log.1`. New runs retain the existing timestamp IDs,
  4 MiB per-file limit and 50-run retention policy.
- Minecraft-owned files such as `logs/latest.log`, dated archives, crash reports,
  and mod-specific logs **stay where they are**. Never move the entire `logs/`
  directory, repoint it using a symlink, or recursively delete it.
- Scan/task logs remain `.mcs/scan-logs`; game-message archives are separate.
- Console snapshots, streaming, historical run-log API, and owned-operation log
  cleanup use `.mcs/runs` only. There is deliberately **no legacy read or delete
  fallback**: until migration, `logs/runs` history is not exposed by the new API.
  The log IDs and database references do not change, so migrated history is read
  through the same URLs without rewriting SQLite.

## Operator procedure (not executed by this change)

1. Inventory the authoritative instance directories from the configured instance
   root/database, accounting for host/container mount mappings. Do not discover
   them by recursively moving every directory named `runs`.
2. Stop all instances gracefully, then stop the old supervisor using the approved
   Compose service definition **outside the build tree**. Verify no Minecraft,
   supervisor, installer, sync job, or external writer can change these instance
   trees. Disable automatic restart during the maintenance window. The utility's
   `--offline` flag acknowledges this prerequisite; it does not stop processes or
   acquire the supervisor's lock.
3. Make a consistent backup/snapshot of the stopped database and affected instance
   trees in the service backup directory. Record the old image and file inventory
   (counts, IDs, sizes, hashes); do not print log contents or credentials.
4. As the dedicated service filesystem identity, run a dry-run for **each** known
   instance, using its absolute symlink-free host path:

   ```sh
   python3 /data/srv/build/mcs/tools/migrate-run-logs.py /ABSOLUTE/INSTANCE/PATH
   ```

5. Only after all dry-runs pass, apply one instance at a time:

   ```sh
   python3 /data/srv/build/mcs/tools/migrate-run-logs.py /ABSOLUTE/INSTANCE/PATH --apply --offline
   ```

   The Linux/Python 3 utility pins every directory component with `O_NOFOLLOW`,
   validates only timestamp-named single-link regular `.log`/`.log.1` entries,
   and atomically renames **only** `logs/runs` to `.mcs/runs` using
   `renameat2(RENAME_NOREPLACE)`. It refuses unknown entries, symlinks, hard links,
   FIFOs, cross-filesystem layouts, and any existing destination (even empty).
   There is no overwrite/copy/merge fallback. Existing `.mcs` contents are left
   intact; if necessary `.mcs` is created with mode 0700. Directory/file inodes,
   IDs, permissions and contents survive the rename. Source/destination parents
   are fsynced. No database is opened or rewritten.
6. Compare the resulting inventory/hashes against the backup, confirm
   `logs/runs` is gone and Minecraft logs/other `.mcs` data are unchanged, and
   check the service UID can traverse/write `.mcs/runs`. Re-run the dry-run: it
   should report no legacy directory and the destination's validated file count.
   Keep the backup until acceptance; subsequent starts may prune to 50 runs.
7. Deploy/start the new backend under the approved deployment procedure. Before
   starting a game instance, check authenticated log listing and the content of a
   known historical log ID through the existing logs API. Then start/stop one
   approved instance and verify its new log appears only under `.mcs/runs`, that
   console tail/stream and history still work, and that Minecraft's own logs stay
   separate. Record actual results; a successful dry-run alone is not acceptance.

## Refusals, interruption and rollback

- If both old and new run directories exist, **stop**. The utility intentionally
  refuses to merge even disjoint names. Preserve both trees in backups, reconcile
  ownership/collisions offline, and obtain approval for a separate merge plan.
  Do not delete the destination to make the utility pass; it may contain real
  new runs. Run this migration before the first start on the new backend.
- Unknown names or unsafe links require offline investigation, not `--force`.
  A symlinked Minecraft `logs` parent also causes the migration utility to refuse;
  it will not traverse or rewrite that external tree.
- A crash before rename leaves the source intact (possibly with a newly created
  empty `.mcs`). A crash after rename leaves the destination. Re-inventory and
  rerun dry-run; never infer success solely from an interrupted command. An fsync
  failure may be reported after rename, so inspect both paths before retrying.
- Rollback must also be offline. Preserve any new logs first. Restore the stopped
  snapshot with the matching previous backend/database, or explicitly reverse
  this directory move **only if** `logs/runs` is absent and no new writes would
  be lost; use a reviewed no-replace/no-follow procedure. Never run the old
  backend against only `.mcs/runs` and assume it will discover historical logs.

## Isolated verification

`python3 -B tools/test_migrate_run_logs.py` tests only temporary directories,
including dry-run, inode/content preservation, idempotent post-migration checks,
existing/late destination refusal, symlinked ancestors/components, hard links,
FIFOs, and unknown filenames. Rust tests additionally cover historical reads
post-move, console behavior, writer/rotation guards, retention, and cleanup in the
new namespace. Execution results belong in the change report, not inferred here.
