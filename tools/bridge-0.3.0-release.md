# Build-only 0.3.0 release staging

**Historical schema-3 build only.** For the newer 0.3.1 wildcard JARs, use [verification-only schema-4 staging](bridge-wildcard-release.md). Their permissive loader descriptors are not installation declarations. Neither build process deploys a store.

`stage-bridge-0.3.0.py` generates **installable schema-3 declarations**, not evidence and not schema-2 validation candidates. Use a backend/CLI that supports **literal qualified NeoForge pins in schema 3**; the earlier numeric-only schema-3 build is insufficient. Older binaries reject the manifests. Never feed this bundle to `candidate-batch-offline`, strip its schema, or copy it over a running service store.

## Reproduce

Requirements: Python 3.11+, final reobfuscated/remapped 0.3.0 runtime JARs from the bridge build, a reviewed `bridge-release-catalog.py` snapshot, and the matching `bridge-artifact` CLI. Fetching a new upstream snapshot is optional and separate from staging. Use the same snapshot to reproduce coverage counts.

```bash
cargo build --release --locked --manifest-path mcs-backend/Cargo.toml --bin bridge-artifact
# From the MCS root, after reviewing the build agent's output and SHA256SUMS:
ARTIFACTS="$PWD/mc-bridge/build/release-0.3.0/artifacts-fabric0183"
(cd "$ARTIFACTS" && sha256sum -c SHA256SUMS) || exit 1
JARS=()
while read -r _ name; do JARS+=("$ARTIFACTS/$name"); done < "$ARTIFACTS/SHA256SUMS"
python3 tools/stage-bridge-0.3.0.py \
  --require-each --cli "$PWD/mcs-backend/target/release/bridge-artifact" \
  --check-target fabric 26.3 0.18.3 25 \
  --check-target fabric 26.1 0.20.1 25 \
  --check-target fabric 26.3 0.20.1 25 \
  --check-target fabric 1.20.1 0.19.5 17 \
  --check-target forge 1.20.6 50.2.15 21 \
  --check-target neoforge 26.1.2 26.1.2.129 25 \
  --check-target neoforge 26.1 26.1.0.19-beta 25 \
  --check-target neoforge 26.1.2 26.1.2.127 25 \
  --check-target neoforge 26.3 26.3.0.113 25 \
  --check-target neoforge 1.20.6 20.6.144 21 \
  .test-data/compat/catalog.json .test-data/compat/release-0.3.0-new "${JARS[@]}"
```

Use a **new** output directory on the build filesystem. The command does not discover JARs from old Gradle outputs, access a network/service, modify the input files, or deploy. All CLI calls target private build stores. It publishes the completed tree only after reimporting and comparing the final install catalog. The real CLI checks immutable identity, size and SHA-256. Review the printed SHA-256 of `batch.json` out of band; it pins each installable manifest and its JAR bytes. The bundle contains:

* `packages/<id>/manifest.json` and the exact JAR beside it (for release review and independent re-import);
* `install-source/{manifests,objects,...}` — a clean, install-only store, with **only** the selected 0.3.0 bytes;
* `batch.json` — deterministic index of those complete manifests;
* `loader-catalog.json` — exact upstream input snapshot for offline reproduction;
* `selection-checks.json` — exact artifact ID and digest from both backend selectors for every qualified pin and every requested `--check-target`. Any mismatch stops publication.
* `coverage.json` — input catalog hash, artifacts per exact MC/family and published versions outside the declarations. Empty upstream rows and missing 0.3.0 JARs are distinct. Legacy Forge rows have `published: null`: the modern snapshot is not an inventory of these releases.

`--require-each` is an optional CI gate: fail if any modern MC/family row with a published upstream loader lacks an installable 0.3.0 package. It is not a full loader coverage or gameplay test. Use it on a complete reviewed snapshot. A partial build can be staged without this flag; review **all** missing/unsupported rows before distribution.

## Recorded offline staging

The source build supplied 50 digest-checked 0.3.0 JARs. The `--require-each` run produced `.test-data/compat/release-0.3.0-final-fabric0183/` with **50 installable packages** (3 Fabric, 24 Forge, 23 NeoForge); this supersedes **both** earlier 42- and 50-package bundles. The input `artifacts-fabric0183/SHA256SUMS` digest is `759b508d24ef2f2d2c220042e4e4e5f85da6a6c40b39678f70a1380cb3837a37`. It includes the two legacy Java-8 Forge packages. The modern snapshot has 69 supported MC/family rows and 1,607 published loader combinations inside the declarations. These are **selection counts, not live passes**. Every row with a published upstream loader has a package.

| Index | SHA-256 |
|---|---|
| `batch.json` | `5875c1f775c67f3c093c954b6175db7ac3235f807e27f47bac87cf8e311ff912` |
| `loader-catalog.json` | `319ac3e6f08fa3e4797dd1145f44936e6d75b740f92d68f4777658b5f1dc015b` |
| `coverage.json` | `f48e51ef42597e7a05d549783f020f793ad6657997686d96ed1bd2340c622634` |
| `selection-checks.json` | `c6ae3b5abb279347bca3c2d207e1f0d3f6405459bf05be40114363f74aa49396` |

**Unsupported MC/family rows:** NeoForge has no upstream release on MC 1.20; Forge has none on 1.20.5 and 1.21.2. NeoForge on 1.20.3, 1.20.5, 1.21.2, 1.21.6, 1.21.7, 1.21.9, 26.1 and 26.1.1 has only qualified loader builds. The eight corresponding real 0.3.0 JARs are included **only at the literal qualified coordinate in their own descriptor**. For example, MC 26.1 selects `26.1.0.19-beta`, not `26.1.0.18-beta`, `26.1.0.19-beta.0` or `26.1.0.19`. A stable range never matches a prerelease. Outside-range builds on otherwise supported rows are enumerated in `unsupported_versions`.

The matching backend selected three unpublished in-family loader builds from the staged store (Fabric `0.20.999` / MC 1.20.4, Forge `66.1.999` / MC 26.3 and NeoForge `26.2.0.999` / MC 26.2). It refused Forge 59.0.5, the neighboring Forge 49 MC split, a wrong Java profile and unpinned qualified NeoForge coordinates.

The final release CLI selected Fabric MC 26.3 / loader 0.18.3 / Java 25, digest `629715129658e3f7cdf586acf4c4838728e3aa994c5e7a12ba755470f20bba29` (`>=0.18.3 <0.21.0`), and refused loader 0.18.2. The final selection report checks all nine supplied production target tuples, this Fabric floor, and the eight qualified pins (17 distinct targets).

Before the Fabric Java-25 rebuild, a separate rehearsal called `BridgeArtifactManager::install` on **nine disposable stopped instances** using the supplied production target tuples and a private copy of the then-current store. Every receipt named the selected 0.3.0 artifact and SHA-256, and the resulting managed JAR matched the CAS bytes. The requested NeoForge checks were:

| MC | Loader | Java | Installed 0.3.0 JAR SHA-256 |
|---|---|---:|---|
| 26.1 | 26.1.0.19-beta | 25 | `a0fd5b00673b724be2b315978fda36756f203fdfb37a8a28bf5b287a5cc85dbd` |
| 26.1.2 | 26.1.2.127 | 25 | `8f4601326b8a7d0a2a307fb3c331150e73c2ccc328644583e14bfc623e95a1c8` |
| 26.3 | 26.3.0.113 | 25 | `88bf0e5831d4c57fca177ee7f75c8a8d26465d3e0f86852de2b12bec5491acc5` |
| 1.20.6 | 20.6.144 | 21 | `fe3248cc31f3416b9f17c1b8cfbb18fb438d8ef55d568c5594544d6f854a84e7` |

The other installations were NeoForge 26.1.2 / 26.1.2.129, Fabric 26.1 and 26.3 / 0.20.1, Fabric 1.20.1 / 0.19.5, and Forge 1.20.6 / 50.2.15. These were installation/ownership checks, not gameplay verification. Separately, the build agent reported successful player probes for the final Fabric 0.18.3 bytes and for the MC 26.1 NeoForge beta after allowing a post-join delay before testing player death. No production store, instance, or verification records were changed.

## Scope of declarations

Ranges come from the package's actual mod descriptor, not a similarly named older release or the newest known loader. Fabric's Java profiles have disjoint exact MC lists. Modern Forge/NeoForge JARs advertise one exact MC; there is no sharing based only on a major loader number. A bounded version like `>=66.0.0 <66.2.0` admits unlisted stable `66.1.x` builds on that exact MC/Java profile, not `66.2.0`, beta builds or coordinates with extra segments. Exact-only descriptors stay exact. Loader ranges across family boundaries or overlapping packages for the same target fail staging. Forge 1.21.9 / 59.0.5 has a known shutdown problem and is not offered. The NeoForge 1.20.1 fork's exact 47.1.106 identity is distinguished from stock Forge despite its internal `forge` mod ID. The two old Java-8 Forge packages retain their reviewed numeric bounds (the `mcmod.info` format has no loader range); branch-decorated legacy coordinates are not admitted by schema 3.

Matching an optimistic declaration is **not** an assertion of a pass. There is no insertion of verification records here, and no old evidence is rebound to these hashes. Publishing or replacing a production inventory and migrating installed instances are separate operator actions, not performed by this tool.
