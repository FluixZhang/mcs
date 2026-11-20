# Bridge artifacts and protocol — MVP contract

## Scope and evidence

This document coordinates `mc-bridge` (Java), `mcs-backend/src/bridge/{ipc,artifact}.rs` (Rust), and `instance/manager.rs`. It describes the historical Bridge backend MVP, not an implemented Bridge frontend or Bridge REST API. The newer [stage-one application API](stage1-api.md) provides ordinary instance lifecycle routes and application instance/run SQLite, but does not add durable Bridge registration or Bridge routes; its isolated five-tuple real-server acceptance passed, with [results](../test-scripts/stage1/results.json) and [harness documentation](../test-scripts/stage1/README.md). NeoForge used an inventoried existing runtime, not a successful fresh install; production Mini-Auth SSO was not tested (the upstream was an isolated mock), and production services were not changed.

The test counts and release digest below are a **historical Bridge MVP acceptance snapshot**, not a claim that this documentation review reran Gradle, the current Rust suite or real-server probes.

The **verified no-auth acceptance tuple** is Minecraft **1.20.4**, loader **neoforge 20.4.237**, OpenJDK runtime/compiler **17.0.20.1**, bridge **0.1.1**, protocol **1**. Final full Gradle rebuild reproduced the same JAR digest; **72 Rust all-targets tests**, Java no-auth real-server integration/probes and real Rust-manager test 15 passed. Gradle 8.8 used OpenJDK 21.0.12.1 as its launcher, not the Minecraft runtime. No compatibility with other tuples is claimed. Detailed Java evidence is in [mc-bridge/TESTING.md](../mc-bridge/TESTING.md).

Other Loader adapters, Vanilla completion, Java agents, hot dimension deletion, chat bridging and frontend integration with this Bridge are deferred. The repository does contain a React UI prototype (`mcs-web/src/App.tsx`), but its local mock data and “Bridge Ready” text are not an implemented Bridge connection.

## 1. Source and release boundary
`mc-bridge/` is maintained as a dedicated Git repository (`https://gitea.fluix.site/fluix/mc-bridge.git`) and pinned in MCS via a Git submodule (`.gitmodules` + gitlink commit). Standalone development, builds and version tags live in that repository; MCS pins tested commits. Backend deployments can also consume a prebuilt local release artifact (JAR + manifest) without checking out Java source.
A local release consists of a JAR and its JSON manifest. The operator obtains it through a trusted release process and explicitly imports both local files. There is **no raw HTTP/URL download API**, startup network fetch or trust-on-first-download. A hash detects altered bytes but is not a publisher signature; authority to import is an administrator/service responsibility.

## 2. Manifest schema 1 and immutable import

The finalized no-auth release manifest below matches `BridgeArtifactManifest` and the verified JAR. The full Gradle rebuild reproduced its exact digest and **20,230-byte** size:

```json
{
  "schema": 1,
  "artifact_id": "mc-bridge-neoforge-1.20.4-20.4.237-0.1.1",
  "bridge_version": "0.1.1",
  "protocol": 1,
  "loader": "neoforge",
  "mc_versions": ["1.20.4"],
  "loader_versions": ["20.4.237"],
  "java_major": 17,
  "sha256": "0b5a40f5872d72d345a6de76366a0b26e7b8ba995400f3803b5cab99b84de3ca",
  "size": 20230,
  "file": "mc-bridge-neoforge-1.20.4-0.1.1.jar"
}
```

- Schema 1 rejects unknown fields, unsupported loader/protocol/Java, malformed names/digests and zero or oversized files. `file` is a basename, never a path or URL. `size` is bytes, not KiB.
- `mc_versions` and `loader_versions` are bounded exact sets, not semantic ranges or wildcard compatibility. Their combinations must all be tested before release; use singleton sets for this MVP to avoid accidentally claiming an untested Cartesian product.
- Import verifies byte size, SHA-256 and JAR `META-INF/mods.toml` identity (`mcs_bridge`) and bridge version before publishing. Compatibility facts additionally come from trusted instance/Java metadata, not client assertions. Digest verification is not a full dependency or malware audit.
- The private CAS uses `objects/` and `manifests/`. Existing bytes and artifact-ID bindings are immutable: identical reimport is idempotent; reusing an ID for a different manifest conflicts. A new release uses a new ID. Selection rejects no-match and ambiguity instead of guessing the newest version.
- Paths and symlink checks fail closed. The service must keep the store outside instance VFS, private and not writable by game processes. Filesystem checks do not replace the caller's lifecycle/VFS lock against concurrent mutation.

### Operator CLI: import and verify selection

`mcs-backend/src/bin/bridge_artifact.rs` provides the administrator-only **`bridge-artifact`** binary. After rebuilding the no-auth release and generating its manifest, run from the repository root to import that local release into the default private store:

```bash
cargo run --manifest-path mcs-backend/Cargo.toml --bin bridge-artifact --offline -- \
  import mc-bridge/build/libs/manifest.json \
  mc-bridge/build/libs/mc-bridge-neoforge-1.20.4-0.1.1.jar

cargo run --manifest-path mcs-backend/Cargo.toml --bin bridge-artifact --offline -- \
  select 1.20.4 20.4.237 17
```

Import and compatible selection were verified against the final **0.1.1 no-auth release**. The default store **`/data/srv/mcs/data/bridge-artifacts`** now contains artifact **`mc-bridge-neoforge-1.20.4-20.4.237-0.1.1`** with the manifest above. The operator retired only the unused 0.1.0 prototype cache after confirming it had no installation references; this was test-cache cleanup, not permission to overwrite an immutable release binding or remove an installed artifact. Existing ID bindings remain immutable: changed release bytes require a new artifact ID. Matching reimport is idempotent. Selection prints a matching JSON manifest; it does not install a mod into an instance. NeoForge 20.4.167 is incompatible with this exact manifest (the earlier negative CLI check also rejected that version):

```bash
# Expected failure: this tuple is not in the imported release manifest.
cargo run --manifest-path mcs-backend/Cargo.toml --bin bridge-artifact --offline -- \
  select 1.20.4 20.4.167 17
```

For a separate local store, place `--store ABSOLUTE_DIR` **before** `import` or `select`:

```bash
cargo run --manifest-path mcs-backend/Cargo.toml --bin bridge-artifact --offline -- \
  --store /data/srv/mcs/data/bridge-artifacts-local select 1.20.4 20.4.237 17
```

The override is validated through the CLI's local ConfigStore. Artifacts imported there persist on disk, but the path override is **invocation-local**, not a persisted running-service configuration change; supply the same path on subsequent commands. An empty alternate store has no selectable release until explicitly imported. Relative store paths are rejected. Keep alternate stores private and outside instance VFS, just like the default store.

These commands perform only local artifact import/selection: no HTTP fetch, instance mutation, enablement, daemon restart or service restart occurs. The verified default-store import did not restart any services. Instance installation still requires the guarded manager service methods described below.

## 3. Guarded install, upgrade and uninstall

`BridgeArtifactManager::{import,select,install,uninstall}` is the filesystem layer. `BridgeCompatibility` supplies exact MC, loader, loader version, Java major and protocol. `ModpackInstanceManager::{install_bridge,enable_bridge,uninstall_bridge}` coordinates lifecycle ownership; it must serialize these operations with start/stop and VFS mutations. Import authorization and manifest selection are service-side concerns.

Install/upgrade/uninstall require **Stopped and no live child**. `ModpackInstanceManager::acknowledge_crash(id)` transitions Crashed to Stopped only after the dead child has been fully reaped; it rejects live or unreaped instances. A crash acknowledgment is not a kill operation, permission to mutate a running world, or a substitute for reaping. No live mod reload or dimension-delete acknowledgment bypasses this rule.

The destination is `mods/mcs-bridge-neoforge.jar`. Ownership is recorded in `.mcs/bridge-install.json` as `BridgeInstallReceipt`:

```text
schema, instance_id, artifact_id, bridge_version, mod_id,
protocol, sha256, size, file
```

An existing destination without a matching receipt, edited managed bytes, mismatched receipt, symlink, or another installed JAR declaring the bridge mod ID is a conflict, not permission to overwrite/delete. Receipt fields and actual bytes must agree before adopting, upgrading or uninstalling. The manager does not take ownership of arbitrary user-installed bridges.

Installation stages same-directory temporary files, verifies content and publishes by atomic file replacement. JAR and receipt are separate files: **each rename is atomic, not the whole pair**. Ordinary errors attempt rollback; rollback failure is surfaced. This is not a power-loss journal. After a crash between publications, revalidate both files and fail closed on inconsistent ownership; do not silently adopt or delete mismatched files. Upgrade replaces only verified owned content and updates its receipt; uninstall removes only verified owned content/receipt and preserves unrelated mods. Disabling a managed bridge removes its owned JAR, rather than leaving a loaded mod with an absent manager endpoint.

Launch revalidates managed artifacts and receipt before spawning. This MVP wires core service methods only: **no Bridge REST API or persistent bridge registry is wired**. Managed bridge registration/enablement is in-memory; do not claim automatic durable registration or reconciliation across backend restarts.

## 4. Per-run UDS and wire protocol 1

Rust listens on a new private Unix domain socket; Java connects. The manager creates a short random per-run directory beneath the absolute configured `BridgeConfig.runtime_root` (default `/data/srv/mcs/data/bridge-runtime`) and binds `ipc.sock` there, not under `/tmp` or at a fixed instance `.mcs/bridge.sock`. The directory is mode 0700 and socket 0600. Socket paths must fit Unix platform length limits. Cleanup must only unlink the socket inode owned by that run, never remove a pre-existing entry or another run's endpoint.

The per-run `BridgeSession` (formerly `BridgeCredentials`) is exposed through `BridgeRuntime::session()`. It contains socket/run information, not authentication material. Only the spawned process receives:

```text
MCS_BRIDGE_SOCKET=<absolute socket path>
MCS_BRIDGE_RUN_ID=<fresh run identity>
```

**No bridge secret/token is issued, injected or validated; there is no bridge-IPC authentication.** Access is restricted by the private UDS directory/socket filesystem permissions and the trusted service Unix account. Protocol/run/version checks below are correctness and stale-run protection, not peer identity authentication. This change applies only to bridge IPC: external MiniAuth and other application/API authentication are unchanged.

Frames are UTF-8 **newline-delimited JSON objects**, not length-prefixed JSON-RPC. Each frame and request queue is bounded. Java sends:

```json
{"type":"hello","protocol":1,"run_id":"<run>","mc_version":"1.20.4","loader":"neoforge","loader_version":"20.4.237","bridge_version":"0.1.1","capabilities":["command","complete","telemetry"]}
```

Rust checks protocol, run ID and exact compatibility versions before acknowledging; Java checks the ACK protocol/run ID. These are correctness checks, **not security authentication**. The expected `bridge_version` comes from the selected artifact/manager identity rather than a hardcoded backend value. The example uses the target artifact version:

```json
{"type":"hello_ack","protocol":1,"run_id":"<run>","telemetry_interval_ms":1000}
```

`wait_ready()` means **hello/ack protocol-compatible IPC session**, not an authenticated peer, MC-world readiness or public-network readiness. Arbitrary advertised capabilities are not proof of supported features. Java connects during the server lifecycle when it can service requests; the manager must not make successful live-game claims from hello alone.

### Requests and results

Rust allocates numeric request IDs. Each pending entry records expected result type and has a deadline. Late/cancelled IDs cannot satisfy another request; disconnect fails pending requests. Reconnect clears old telemetry freshness; a new process gets a fresh run ID. Run IDs correlate lifecycle generations and are not authentication credentials.

```json
{"type":"command","id":1,"command":"list"}
{"type":"command_result","id":1,"success":true,"output":["There are 0 players online"],"output_truncated":false}
{"type":"complete","id":2,"buffer":"execute in twi","cursor":14}
{"type":"complete_result","id":2,"success":true,"suggestions":[{"text":"twilightforest:twilight_forest","start":11,"end":14,"tooltip":null}],"truncated":false}
```

`CommandResult.output` is a bounded array of captured command-source feedback, not a guarantee to capture every asynchronous log produced by a command. `output_truncated` is propagated to Rust callers; it must not be discarded or presented as a complete transcript. Completion replies require `success`; `success:false` raises `BridgeError::RemoteRejected`, not a successful empty candidate list. Successful completion preserves `truncated` and optional item `tooltip` (Java explicitly serializes null). Command execution and Brigadier parsing/suggestion access are scheduled on the server thread using the **console source**; they are not player-context emulation and cannot promise identical player Tab behavior.

Wire buffers are canonical, without a leading slash. Strip at most one leading `/` at the outer boundary and shift cursor accordingly; low-level `BridgeRuntime.complete` rejects a slash rather than silently shifting it. Reject newline/NUL command injection, invalid cursor positions and oversized requests. Cursors and suggestion `[start,end)` are UTF-16 units, with surrogate boundaries validated, never UTF-8 byte offsets. `/execute in twi` has length **15**, canonical `execute in twi` length **14**, cursor **14**, replacement **11..14**. Mapping back to raw slash input gives **12..15**. Twilight Forest is a candidate only if actually registered.

Rust-facing APIs are `BridgeRuntime::{command,complete,latest_telemetry,wait_ready,session,close}` and manager `bridge_command(id, command)`, `complete_command(id, buffer, cursor)`, `bridge_telemetry(id)`. Manager command/completion requires Running; bridge-less instances return unavailable, not fabricated native completions. These APIs do not imply registered REST routes.

### Telemetry and failure bounds

Java periodically sends `type: "telemetry"` snapshots containing bounded tick/JVM/player/dimension data. Rust retains the full JSON with `received_at` and computes `stale`; this is **not a strongly typed Rust metric schema**. `tps` is initially null until a positive measured interval exists, not an invented 20. Details are capped at 256 players and 256 dimensions with explicit truncation flags; actual online count is independent of clipped player details. Entity visits are capped globally at 10,000 per snapshot; incomplete counts are null with truncation flags. The entity-budget probe passed on finite and unending iterators, including budget exhaustion across dimensions. No 257-player/dimension live-world claim is made. Do not turn missing/unsupported fields into zero. A future public metrics API still requires a separately versioned typed contract. Repeated cached snapshots with an unchanged sample timestamp do **not** refresh freshness; only a genuinely advancing sample does. This stale-sample regression is fixed and covered by the final Rust tests.

Default Rust settings: handshake 5 s, readiness 60 s, request 10 s, write 5 s, stale threshold 15 s, sample interval 1 s, frame ceiling 1 MiB, outgoing queue 64, pending requests 128. Queue saturation returns Busy; timeouts, invalid frames, wrong response types and disconnects are explicit failures. Match Java limits and test malformed/overlong/no-newline frames and slow peers; a Rust limit alone does not bound Java allocation.

Network I/O and serialization run off the game thread. World reads, command execution and Brigadier work use bounded server-thread tasks. Sampling and overhead numbers are **measurement targets**, not zero-TPS-loss guarantees; measure with realistic mod/player counts and cap work/output.

## 5. Configuration and runtime constraints

Runtime data belongs under **`/data/srv/mcs`**, not `/data/srv/build/mcs`. `bridge_artifacts` config schema defaults `store_dir` to `/data/srv/mcs/data/bridge-artifacts`, `max_jar_bytes` to 32 MiB, with hard valid range 1..128 MiB. Store changes require manager restart and administrative authorization. ConfigStore registration and `BridgeArtifactConfig::from_store` are service integration boundaries; propagate validation errors rather than silently falling back to an unrestricted store.

Bridge IPC timing/queue limits and `runtime_root` are resolved through `BridgeConfig`/its ConfigStore schema, not child-provided values. `runtime_root` must be absolute and defaults to `/data/srv/mcs/data/bridge-runtime`; the manager respects it for private per-run UDS directories. Keep paths service-generated and private, reject invalid configuration, and account for Unix socket path-length limits. There is no `/tmp` fallback or client-controlled instance-path placement.

Set Java path/major and heap bounds through instance governance; do not execute manifest-provided shell commands. The loader-generated `unix_args.txt` remains read-only. Do not overwrite `logs/latest.log`: Minecraft maintains it. Any separate MCS stdout capture needs its own bounded rotation and retention policy.

### Host-run tests versus container deployment

**No service deployment or service restart has been performed.** Current test defaults `/data/srv/mcs/data/...` are appropriate for the host-run harness. The existing `/data/srv/mcs/docker-compose.yml` bind-mounts **host `/data/srv/mcs/data` to container `/data`**; it does not make the host's full absolute pathname available inside the container.

When actually wiring these core service methods into that container, set the effective ConfigStore values using the **actual namespaces**:

```text
bridge_artifacts.store_dir = /data/bridge-artifacts
bridge.runtime_root = /data/bridge-runtime
```

The IPC namespace is **`bridge`** (`BRIDGE_CONFIG_NAMESPACE`), not `bridge_ipc`. Alternatively, deliberately mount the host service data at the same absolute `/data/srv/mcs/data` path inside the container and retain the host defaults. Either approach must keep both locations on a service-managed mount, not the ephemeral container writable layer. Validate effective ConfigStore wiring, private ownership/permissions and UDS path lengths in the deployment environment. The CLI's invocation-local `--store` does not reconfigure a running container; no Compose or service configuration was changed by this documentation update.

## 6. Acceptance and evidence checklist

**Final no-auth revision status: full Gradle rebuild, all 72 Rust all-targets tests, Java real-server integration/probes, real Rust-manager test 15 and final CLI import/select passed.** No tested gate below remains pending. Online bot/player telemetry, profiler and realistic load-performance remain explicitly untested scope exclusions. These results cover core service methods and operator CLI, not a new REST API, frontend, persistent registry or service deployment.

Run from the repository root, with an explicitly prepared NeoForge libraries template and only after accepting the Minecraft EULA:

```bash
MCS_BRIDGE_SERVER_SEED=prepared237 MCS_ACCEPT_EULA=true bash test-scripts/15_test_neoforge_bridge.sh
```

**“Seed” here is not a Minecraft world-generation seed.** `prepared237` names the prepared NeoForge installation/test template: approximately **170 MB of installed loader/server libraries**, not production data. The retained libraries are at **`/data/srv/build/mcs/test-data/bridge-integration/libraries`**; use their parent `/data/srv/build/mcs/test-data/bridge-integration` as `MCS_BRIDGE_SERVER_SEED` when rerunning from that retained template. No production worlds, players or credentials were used. The harness copies only the installed libraries into an isolated test server, creates its own disposable world and exercises the real Rust manager via `verify-bridge`. Test worlds and build/runtime intermediates have been cleaned; the reusable installed libraries remain. Logs are saved under `/data/srv/mcs/logs`. New runs use `/data/srv/build/mcs/test-data/bridge-tests`; `MCS_BRIDGE_KEEP_TEST=true` can retain their disposable test directory.

| Gate | Final no-auth revision status |
| --- | --- |
| Java/Rust protocol and manager | Passed: no secret issuance/validation; private UDS and hello/ack correctness checks |
| Gradle rebuild and release manifest | Passed: 20,230 bytes and SHA-256 above; full rebuild reproduced same hash |
| Rust all-targets suite | **72 passed**, including cached-sample freshness regression |
| Real Rust-manager test 15 | Passed: exact/idempotent injection, startup/readiness, telemetry/dimensions, commands/completion/concurrent errors/multiline rejection, stop/uninstall/restart |
| Java-direct integration and probes | Passed: no-auth real-server integration, blocked-write and entity-budget probes; see [TESTING.md](../mc-bridge/TESTING.md) |
| Operator import/select | Passed: final 0.1.1 imported into default store and exact tuple selected; unused unreferenced prototype cache retired |
| Online-player/bot telemetry | Not tested |
| Profiler and realistic load performance | Not tested; no performance guarantee |

Final Rust-manager evidence is preserved at **`/data/srv/mcs/logs/bridge-manager-acceptance.log`**. The no-auth run measured **22 ticks over 1.014479987 s**, reported TPS **20** and MSPT **18.97508086**, with initial TPS null before a measurable sample window. This is a successful functional smoke sample, not a realistic-load benchmark or sustained-20-TPS guarantee. Java evidence is in [mc-bridge/TESTING.md](../mc-bridge/TESTING.md). Disposable test roots/worlds and intermediates are cleaned after runs while service logs and the reusable libraries template are retained. No production service was restarted.

Operational correctness gates: no hot dimension deletion; SIGKILL is not proof of OOM (Unix `ExitStatus.signal()` differs from shell `128+signal`); local SLP is not proof of public reachability; Minecraft owns `latest.log`; unavailable telemetry is unknown/stale, never invented. See [runtime design](instance-runtime-and-monitoring-design.md) for lifecycle background.

Offline fallback for digest-pinned retirement and rollback: [bridge-retirement.md](bridge-retirement.md).
