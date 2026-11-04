# Release verification — no-auth private-UDS prototype 0.1.1

## Exact tested compatibility

| Component | Version |
|---|---|
| Minecraft dedicated server | 1.20.4 |
| NeoForge | 20.4.237 |
| Java runtime / compiler | OpenJDK 17.0.20.1 |
| Gradle / launcher JVM | 8.8 / OpenJDK 21.0.12.1 |
| NeoGradle | 7.0.165 |
| Bridge / protocol | 0.1.1 / 1 |

This is a **private Unix-domain socket protocol without authentication**. There is no
IPC credential or token. The hello/ACK exchange checks protocol and run-ID consistency;
the backend must also require exact bridge 0.1.1, Minecraft/loader versions, and supported
capabilities. Directory/socket permissions are the only access-control boundary.

Earlier **0.1.0 used an authenticated prototype and is not wire-compatible with 0.1.1**,
despite the prototype protocol number remaining 1. Do not mix the releases. Exact bridge
version rejection is a compatibility guard, not peer authentication. The artifact ID is
new so immutable artifact stores can import 0.1.1 without replacing the 0.1.0 binding.

## Build and integrity

The full Gradle build completed successfully after the no-auth/version changes:

```sh
.tools/gradle-8.8/bin/gradle -p mc-bridge --max-workers=2 build
```

* JAR: `build/libs/mc-bridge-neoforge-1.20.4-0.1.1.jar`
* Size: **20,230 bytes**
* SHA-256: **`0b5a40f5872d72d345a6de76366a0b26e7b8ba995400f3803b5cab99b84de3ca`**
* Manifest: `manifest.json` and `build/libs/manifest.json`, backend schema 1.
* Artifact ID: `mc-bridge-neoforge-1.20.4-20.4.237-0.1.1`.

Every packaged class targets Java 17. Both `META-INF/mods.toml` (NeoForge 20.4's
actual metadata path) and `META-INF/neoforge.mods.toml` contain identical 0.1.1 metadata.
The handshake reads bridge_version from ModList rather than hardcoding it in Java.
Gradle manifest generation tracks the archive and bridge version as inputs.

Gradle's `test` task currently has no Java unit-test source set. Actual verification
uses the explicit integration/probe commands below, not `test NO-SOURCE` as evidence.

## Real dedicated-server integration

The published exact NeoForge 20.4.237 runtime was installed outside the build tree at
`/data/srv/mcs/data/bridge-integration`. At the start of this revision it contained
**only seed libraries**, not a running server or persistent service world. Its previously
accepted EULA was explicitly restored for this disposable test. The harness creates a
new offline test world, binds the game port to loopback, installs the JAR selected by
the manifest, and launches Java 17 with only socket path and run ID as bridge settings.

```sh
python3 mc-bridge/tests/integration.py /data/srv/mcs/data/bridge-integration
```

The harness verifies:

* No-auth hello has exactly type, protocol, run_id, Minecraft/loader versions,
  bridge_version, and capabilities; bridge_version is exactly 0.1.1.
* Requests sent instead of the expected ACK do not run; this is negotiation sequencing,
  **not authentication**. Missing protocol, missing run ID, or mismatched run ID reject ACK.
* Proper ACK, without any credential, enables console commands and completions.
* Numeric IDs, captured feedback from successful zero-result `list`, state-changing
  `time set day`, and structured unknown-command/slash/NUL rejection.
* `time set d` completes to `day` with UTF-16 range `[9,10)` and explicit null tooltip;
  a cursor splitting the emoji surrogate pair in `say 😀` is rejected.
* Valid measured TPS/MSPT after over 3 seconds of negotiated runtime and a >3-second
  sample window; negotiated 1-second transport **and snapshot** cadence.
* Up to 256 players / dimensions and explicit truncation fields in real telemetry.
* Oversized input rejection, a fixed 10-second unfinished-frame deadline, consistent
  run ID after reconnect, subsequent command success, and clean server shutdown.

**Result: PASS** on the final 0.1.1 JAR; the dedicated server exited with status 0.
The final wire transcript is retained in `tests/integration-evidence.json`. One live
sample contained 598 ticks over 29.791627481 seconds, TPS 20.0, and
measured MSPT 8.655263280936456. The hello's exact field set was checked; there is
no IPC credential field or credential environment setting.

Both isolated probes below also **PASSED** against this final 0.1.1 JAR. All packaged
classes were checked for Java 17 target level, no removed credential setting, and no
old authenticated-state identifier. Integrity and identical metadata were verified.

## Isolated bounded-work / blocked-write probes

```sh
python3 mc-bridge/tests/write-timeout.py
mkdir -p /tmp/mcs-snapshot-budget-probe
javac --release 17 -cp mc-bridge/build/libs/mc-bridge-neoforge-1.20.4-0.1.1.jar \
  -d /tmp/mcs-snapshot-budget-probe mc-bridge/tests/SnapshotBudgetProbe.java
java -cp mc-bridge/build/libs/mc-bridge-neoforge-1.20.4-0.1.1.jar:/tmp/mcs-snapshot-budget-probe SnapshotBudgetProbe
```

The transport probe negotiates an ordinary hello/ACK with the final JAR's real common
IPC client, then refuses to drain a nearly-1-MiB frame. The client must interrupt the
partially written frame within its fixed 5-second budget. No Minecraft process is used.

The snapshot probe uses finite and unending iterators: exactly 10,000 entity visits
globally, null rather than estimated counts on truncation, no remaining visits in later
nonempty dimensions, accurate empty counts, and accurate exact-boundary counts.

## Limits and untested cases

* TPS is null until two completed tick samples form a positive measurable interval.
  First-tick MSPT remains an actual measurement, not a fabricated TPS estimate.
* Snapshot limits: 256 player details, 256 dimensions, 10,000 entity visits globally.
  Unknown entity counts are null with flags; actual online count is independent of
  clipped details. No test claim is made for spawning 257 real players/dimensions.
* Work queues: 64 queued/executing bridge server tasks, 64 unfinished completion
  providers (10 s timeout), and 32 outbound frames. Other mods' executor work is not
  bounded by this bridge.
* Online-player latency/coordinates, other mods' async suggestion providers, overload
  behavior, and maximum-size outbound player snapshots were not exercised here.
* Feedback limitations and stale snapshot handling are documented in README.md.

Disposable decompile/recompile intermediates may be removed after preserving build/libs;
normal Gradle dependency caches are reusable. No service world is a build cache.
