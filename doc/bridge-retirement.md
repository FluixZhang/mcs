# Offline retirement of one bridge release

## Install source versus full inventory

`GET /api/bridge/artifacts` is the install picker. `?inventory=true` returns the full administrative inventory for inspection and explicit rollback. Filtering the picker does not delete a release or modify an installed JAR/receipt. Only a **strictly newer** bridge of the same loader and protocol with no higher Java requirement and demonstrably covering the old MC **and** loader ranges suppresses it. Partial overlaps and equal-version alternatives remain. Reimporting an older package therefore does not add it back to the picker while its replacement is present. Selection of a pinned inventory ID remains available for deliberate rollback.

For publishing an install-only store, build a **new directory** from reviewed manifest/JAR pairs instead of copying all Gradle outputs or merging with a previous release. Exact JARs used as range-build inputs and historical test evidence need not be deleted. Example from the repository root (each manifest has its named JAR beside it):

```bash
cargo build --locked --manifest-path mcs-backend/Cargo.toml --bin bridge-artifact
python3 tools/build-bridge-install-source.py --cli mcs-backend/target/debug/bridge-artifact \
  /absolute/build/output/bridge-store-new "${reviewed_manifests[@]}"
```

The packager verifies imports in a private temporary store, derives the same install catalog as the API, and reimports only that catalog into the new store. Never point its output at a live data volume. Retiring historical CAS bindings in production is a separate operation with the safeguards below.

## Offline maintenance procedure

Prefer the authenticated admin panel. This is a fallback for the single standard production data-volume layout. **Not** a general garbage collector. Confirm `state/mcs.sqlite3`, `instances/` and `bridge-artifacts/` belong to the same supervisor. Do not use it against replicas, partial mounts or a store shared with another installation. Do not delete files manually, prune backup/verification trees, or run importers, restores, external writers or deployment jobs during the window.

1. Agree the exact ID **and SHA-256** from a reviewed release inventory, not just a version threshold. Verify the kept build works for the affected MC, loader, JVM and required event families. Migrate any live receipt through the authenticated instance workflow. No admin session for a required migration? **Keep the release.** Resolve unregistered directories with their owner; do not move them aside to pass the guard.
2. Arrange normal graceful shutdowns of all game instances, verify there are no active JVMs (including external/unregistered ones), allow running operations to finish and confirm recovery is not pending. Stop the supervisor for the entire window; never remove locks, force-stop games or clear DB flags to make a check pass. If the window or stopping games isn't authorized, defer.
3. As the deployment owner, use the newly built **host** utility (the standard image need not contain it). Example for **one** of the six conservative candidates; commands are for a separately authorized window, not deployment instructions to run now:

```sh
cd /data/srv/build/mcs/mcs-backend
cargo build --locked --release --bin bridge-artifact
BIN=$PWD/target/release/bridge-artifact
D=/data/srv/mcs/data
ID=mc-bridge-fabric-1.20plus-0.1.9
SHA=e3b421525525cf45b7bd53eaad1bf27ed4e23ef192db33737e5528023d8273a0
# The bytecode inventory can also be reproduced read-only while the server is up:
python3 ../tools/audit-bridge-event-bytecode.py "$D/bridge-artifacts"
# After normal game shutdown and explicit maintenance approval only:
docker compose -f /data/srv/mcs/docker-compose.yml stop mcs
"$BIN" retire-offline check "$D" "$ID" "$SHA"
# Only on successful check AND approval for this ID/digest:
"$BIN" retire-offline apply "$D" "$ID" "$SHA"
```

Each invocation acquires both existing supervisor locks non-blockingly. `apply` repeats all checks; `check` never initializes a store or makes a backup. The utility refuses an open run, recovery flag, ambiguous paths, malformed manifests, or an unaccounted-for managed installation. Checks include receipts in *all direct instance directories*, not just DB rows, and compare both ID and digest. An offline backup tree/test fixture outside the active instances root is not an installed-instance reference: **preserve it**, and on restoration check its receipts against the store before boot. The utility does not modify those archives or fixtures. Do not run against arbitrary untrusted volumes or under concurrent out-of-band filesystem edits.

`apply` first writes and reads back a fresh `backups/bridge-retire-<ID>-<SHA>/{manifest.json,<original-jar-name>}` pair, fsyncs it, and never overwrites it. The release must pass import-equivalent JAR identity/size/digest checks. It delegates deletion to `BridgeArtifactManager::remove` (manager handles the shared CAS object), then compares the resulting manifest catalog and target object's expected presence. A prior/partial backup or any unexpected result stops the workflow; inspect instead of retrying a sweep. Keep this backup for the rollback period and include it in normal off-volume backup. The manifestless CAS object has no deletion path here.

Rollback before restarting, if needed (same approved exclusive offline window):

```sh
B="$D/backups/bridge-retire-$ID-$SHA"
JAR=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["file"])' "$B/manifest.json")
"$BIN" --store "$D/bridge-artifacts" import "$B/manifest.json" "$B/$JAR"
```

When catalog and backup checks are satisfactory, `docker compose -f /data/srv/mcs/docker-compose.yml start mcs`. Check service health and artifact catalog. Return only previously running instances to service per the maintenance plan; confirm run handshake, telemetry and negotiated event families. Never assume game readiness solely from a successful spawn.

## Audited baseline (not authorization)

These six ID/digest pairs are the conservative maintenance shortlist. Substitute **one row at a time** in the commands above; recheck compatibility, receipts, backup and approval at execution time. Do not derive an apply-loop from age, the bytecode audit, or a directory listing.

| Artifact ID | Expected SHA-256 |
|---|---|
| `mc-bridge-fabric-1.20plus-0.1.9` | `e3b421525525cf45b7bd53eaad1bf27ed4e23ef192db33737e5528023d8273a0` |
| `mc-bridge-forge-1.12.2-14.23.5.x-0.1.12` | `0cc505ad0822f78d5e7a9f157aee59f17bb653e86e1dc397b311fe0f9e083143` |
| `mc-bridge-forge-1.7.10-10.13.x-0.1.12` | `3a6efd47f84c44e0bc5143aa6979a329a81b3188b4d3ae3d167d600564e704bb` |
| `mc-bridge-neoforge-1.20.2-20.2.x-0.1.13` | `ae9f12914eb31fdb0da4657acd80a0982091410bd0d5ff2869dd70b1cbbc7d88` |
| `mc-bridge-neoforge-1.20.4-20.4.x-0.1.12` | `12ce84e8a6fdeb0348a78b13125e2866e04010fd48bc507c70aa72eec02ff1b6` |
| `mc-bridge-neoforge-1.20.6-20.6.x-0.1.13` | `249c61dcd0ae64ba32b2ee34981cf303d878aa793dcd1afe57b2b61062bfbc1a` |

## Registered instance upgrade in the same offline window

With the same locks, idle-operation checks, and trusted standard-volume assumptions, use `import-offline DATA ABS_MANIFEST ABS_JAR ID SHA256` to import a digest-pinned release. `upgrade-offline DATA INSTANCE OLD_ID OLD_SHA NEW_ID NEW_SHA` requires a stopped registered instance, no disabled marker, matching old receipt, valid CAS releases, and compatibility from the manager's target resolver (including `java -version` from the registered managed runtime). It backs up the old manifest, named release JAR and instance receipt, calls `ModpackInstanceManager::install_bridge`, then verifies the installed pair. No game is launched. Use a verified earlier release and reversed pins if a rollback is needed; reimport the earlier rollback pair first if its manifest has been retired. Do not force a rollback past a compatibility or ownership failure.

### Completed production window: 2026-11-19 UTC

Release utility SHA-256: `f5b8c65c0bc27d58f800d6fee490199a404258d7b9948438cc0338efe593c137`. Both `fabric-26-1` (previous digest `30f4e3ab06ad5faa538f3249e9b62e59399dfd76735862dcc381fb356fb17f2b`) and `fabric-26-3` (previous digest `de24f1a64da0d8b41870ec4b3ef9009be667a4928325a1f0c5f82b094e84fc25`) now have verified receipts and installed JARs for `mc-bridge-fabric-1.20plus-0.1.16`, SHA-256 `a42b09f7d9ee2d6230f20b746be1a1c3b8bd8b6636f782f8bef00651449756c9`.

All six exact ID/digest pairs in the baseline table **plus** `mc-bridge-neoforge-1.21.1-21.1.x-0.1.13` (`197d0cbb6f7cdacc030adaec7e777259ece3a6d47e859b539a9c206f8ddfee3d`) were retired after zero-reference checks. Registered New Age Tech Sky was already on 0.1.14. The eighth approved pair, `mc-bridge-fabric-1.18plus-0.1.13`, remains for the unregistered Homestead receipt. The Fabric 0.1.15 release was not approved for retirement and remains. The manifestless CAS object (`4d64ef7ef4b37b631c9c8cf13422495ac8c7e65c09a1dbf5f23d038b2dd41c39`) and disabled NeoForge installation were untouched. All 16 remaining manifests and 17 CAS objects verified. Two upgrade and seven retirement backup bundles were rehashed after the restart. Start of graceful stop to successful health check: 2.23 s. Zero game starts; six registered instances stopped, no open runs or active operations on postcheck. No live game handshake was attempted.
