# Stage wildcard 0.3.1 for verification

`stage-bridge-wildcard.py` consumes the complete wildcard build, not the earlier bounded 0.3.0 JARs. It creates **verification candidates only**. A wildcard loader version is permission to *try* the adapter on an exact target, not permission to install it without verification. A previous schema-3 pass, an older digest or a successful seed preparation is not a pass for these bytes.

The build recipe (`mc-bridge/release/build-0.3.1.py` and its Forge/NeoForge input tables) defines the expected adapter filenames. The packaging plan uses those compile targets, the two legacy Forge lines and the three Java/MC profiles in `bridge-fabric/build.gradle`: Java 17 covers 1.20–1.20.4, Java 21 covers 1.20.5, 1.20.6 and 1.21–1.21.11, and Java 25 covers 26.1, 26.1.1, 26.1.2, 26.2 and 26.3. The output uses **literal MC lists**. Games, family and Java major are **not inferred from the mod's version predicates**, the newest published game, a previous manifest, or an instance. The 1.20.1 NeoForge fork and stock Forge stay separate despite their internal `forge` dependency ID. Informational profile markers are checked against the plan, not used to broaden it.

## Withdrawn first 0.3.1 batch — do not ship

Batch `f910a4c65c1bb52aa9a0824e36c594e3a2931a383dfc358edb6441ae4eb49669` (input sums `ff8ae0493f496fb91578e2ccea932f592e63b2f8b3f3e4af69eb276108daa178`) is **rejected**. Maven artifact 3.8.5 on NeoForge 20.6.144 rejects `(,)` before the bridge handshake. An archive of that stage is not a release candidate, even if one loader accepted the syntax. Staging now requires the gap-free union `(,1),[1,)` in every `loaderVersion` and every `versionRange` in both Forge-family TOML variants. For the replacement, the 45 rebuilt TOML adapters get new `-wildcard-r2` IDs; the 3 Fabric and 2 legacy artifacts keep their original `-wildcard` IDs only with unchanged bytes. Exact evidence cannot be moved between digests.

## Replacement stage (0.3.1 R2)

Use `.test-data/compat/release-0.3.1-wildcard-r2/` only. Its 50 schema-4 manifests span 71 exact family/MC/Java profiles, with an empty installation catalog. All 50 stored manifests, CAS objects and review copies were checked. Compared with the withdrawn batch, only TOML descriptor entries changed in 45 JARs; every change was the portable range substitution. The other five JARs and their manifests are byte-identical. The corrected NeoForge MC 1.20.6 artifact is `mc-bridge-neoforge-1.20.6-0.3.1-wildcard-r2`, SHA-256 `2bb25a0d97f4acb30a6bb3bc2d9b95297469d74a905366956621956b4f193e2a`. None of these checks grants install eligibility.

| R2 file | SHA-256 |
|---|---|
| Build `SHA256SUMS` | `37f4a0468923396a23fe3e4e947a6b2790a5e00a5b22d25245ba36d2eca5cb98` |
| Staged `batch.json` | `a5e4f53dca1f28c7081a74cde6ec5ef5ff706c3839dd609a7825b861ac094d87` |

## Offline reproduction

Use Python 3.11+ and the `bridge-artifact` binary compiled with schema-4 support. Obtain `PIN` (SHA-256 of the input `SHA256SUMS` file) from the reviewed wildcard build independently of the directory being staged. Never stage under a live data root or existing store.

```sh
cargo build --offline --locked --manifest-path mcs-backend/Cargo.toml --bin bridge-artifact
CLI="$PWD/mcs-backend/target/debug/bridge-artifact"
BRIDGE_ARTIFACT_CLI="$CLI" python3 tools/test_stage_bridge_wildcard.py -v
python3 tools/stage-bridge-wildcard.py --cli "$CLI" --sums-sha256 "$PIN" \
  mc-bridge/build/release-0.3.1/artifacts-wildcard-r2 \
  .test-data/compat/release-0.3.1-wildcard-r2
```

The output must not exist. The input directory must contain exactly the 50 expected JARs (3 Fabric, 24 Forge, 23 NeoForge) with 50 distinct reviewed hashes. Staging rejects wrong hashes, bounded/contradictory descriptors, wrong profile markers, missing bridge identity or classes, unsupported bytecode and incomplete or ambiguous profiles. It imports inspected bytes into a private CLI store, checks that `install-source` is `[]`, rechecks the final manifest/object hashes, and publishes only after the batch passes. `SHA256SUMS` pins the build inputs and `batch.json` records all 50 full schema-4 manifests; the printed hash pins that batch. `packages/<artifact_id>/` carries a separate manifest/JAR pair with the original basename for independent import. `verification-store/{objects,manifests}` is a **staged** private inventory, not a portable install source. No evidence, servers, installation, receipts, migration or deployment are part of staging.
