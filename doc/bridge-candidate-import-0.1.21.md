# 0.1.21 validation-only batch (operator handoff)

**This is a recommendation/validation import, not an instance installation, an install-source update or a compatibility certification.** Existing schema-1 releases keep their ordinary behavior. The new schema-2 manifests have the same bounded fields but a different immutable installation policy. Never strip or downgrade their schema number. Older binaries cannot consume schema 2; deploy the matching backend before enabling normal operation.

## Reviewed local input

Build root: `/data/srv/build/mcs`. Bundle: `.test-data/compat/import-0.1.21/`. `batch.json` is the authoritative ordered array of full schema-2 manifests; `jars/<file>` supplies the bytes. `manifests/<artifact_id>.json` provides the individual manifests for inspection. `manifest-v2.shape.schema.json` describes their staging shape; backend validation enforces the actual bounds, identity and CAS rules. Expected `batch.json` SHA-256:

`407dd2d85737651e974c1c15292e35a30abd997797547bb5e6ac3d03dd0327a0`

| Family | Unique bytes | Declared validation hints |
|---|---:|---|
| Forge | 12 | Each exact MC with inclusive packager endpoint bounds, **not** the wider mod predicate. Includes MC 26.3 / Forge `>=66.0.0 <=66.1.9`, Java 25, JAR SHA-256 `4e26a4281273736aa4aba78615306454f7f1ba2489d68041560b3985b12c0556`. |
| Fabric | 3 | Separate Java 17/21/25 profiles with published MC lists, floors and upper loader bound `0.20.1`. |
| NeoForge | 7 | Four matching release-manifest hint sets; three previously manifestless MC-26 binaries pinned to their exact compile builds (`26.1.2.127`, `26.1.2.129`, `26.3.0.113`). Two filenames for the 26.2.0.95 bytes are one entry. |

All 22 are validation-only, including the seven with prior **declarations**. No verification rows in the bundle. MC 1.20 and 1.20.1 are below the current validation catalog floor (1.20.2); their declarations do not unlock automatic installs. Forge 1.20.1 remains staged but cannot acquire a new pass through that catalog.

To reproduce a new bundle in the build repo: `python3 tools/stage-bridge-0.1.21-candidates.py .test-data/compat/candidates-0.1.21 .test-data/compat/import-0.1.21-rebuilt` (new output only). To exercise both success and failure paths without production: `python3 test-scripts/bridge-candidate-batch.py mcs-backend/target/debug/bridge-artifact .test-data/compat/import-0.1.21`.

## Build-only rehearsal

The release CLI imported all 22 real JARs twice in a disposable offline fixture; every candidate remained unselectable with no evidence or install-source export. A separate rehearsal used the build repo's 87-manifest legacy preview: after import the portable export was byte-identical and the original choices for Forge 26.3/66.1.9, Fabric 1.20.4/0.14.21 and NeoForge 26.2/26.2.0.95 were unchanged. Restoring the pre-import full-store snapshot reproduced its file hashes and choices. This is not a snapshot of production or a live compatibility test.

## Operator-only production procedure

1. Review and build the matching service and CLI from this worktree (normal release build: web build, then `cargo build --locked --release --manifest-path mcs-backend/Cargo.toml --bin mcs-backend --bin bridge-artifact`). Do not pair an old supervisor with the new store. Stop the supervisor cleanly; quiesce instances, scheduled jobs and **all other artifact writers**, including standalone `--store` CLIs. If rollback may extend beyond import, also back up service state, journals, instance receipts and managed JARs consistently.
2. **Operator takes and verifies a restorable offline snapshot of the entire `bridge-artifacts/` directory before apply**: manifests, objects, evidence SQLite and any sidecars, lock files, permissions/owner. Keep the prior service build and baseline recommendations. Do not replace a live SQLite database or mix generations of manifests and CAS.
3. On the offline host run the following with the service data owner, using **absolute canonical** paths. `DATA` is the actual authorized service volume root containing `state/`, `instances/` and `bridge-artifacts/`, not the artifact directory. With the volume mounted inside the normal container it is `/data`; substitute the canonical host mount when using a host CLI. If moving the bundle, copy `batch.json` and `jars/` together. Supply the reviewed pin, **not** a new pin computed from received bytes.

```sh
set -eu
BUILD=/data/srv/build/mcs
CLI="$BUILD/mcs-backend/target/release/bridge-artifact"
INDEX="$BUILD/.test-data/compat/import-0.1.21/batch.json"
PIN=407dd2d85737651e974c1c15292e35a30abd997797547bb5e6ac3d03dd0327a0
: "${DATA:?set DATA to the canonical offline service data root}"
"$CLI" candidate-batch-offline check "$DATA" "$INDEX" "$PIN"
# Continue ONLY after snapshot verification and successful '22 ...: check'.
"$CLI" candidate-batch-offline apply "$DATA" "$INDEX" "$PIN"
```

Both commands acquire the supervisor/instance offline locks and reject active runs, recovery or unfinished operations. They verify the pinned index, schema, distinct IDs/digests, config limits, immutable conflicts, lab ID collisions, each JAR and existing CAS bytes before publication. `apply` imports only the preflighted private copies; no evidence, instance write, validation job or service start is requested. The batch is immutable and idempotent per item, not a multi-file atomic transaction. An I/O interruption can leave a safe prefix: keep the service stopped, inspect the error and rerun the same pinned batch or restore the snapshot. Do not bypass conflicts with `--store import`, delete evidence, or manually copy a CAS object into production.

4. With the matching supervisor, check admin **inventory** for 22 candidate IDs and compare recommendations for each family. Before any validation, no new verified-target links should exist on first import, earlier eligible releases should still be selected, and `--store "$DATA/bridge-artifacts" install-source` must never include schema 2 (even after a pass; the portable export has no evidence). Do not explicitly install, upgrade or restart game instances to test import. Validate exact targets with the existing isolated validation workflow; only full current capability passes for these production-store bytes can enable automatic install on that exact MC/loader/build + Java profile. A failed exact observation blocks it; partial work, lab-store runs and manifest bounds never grant eligibility.
5. **Rollback:** before starting an old binary, keep all writers offline and restore the **entire matching store snapshot**, not just old manifests or a SQLite file. If validation/installation or other changes occurred after the snapshot, reconcile the additional service/instance state or restore its consistent backup too. Preserve post-import logs separately. Do not roll the store back under running instances or discard receipts for files already installed.
