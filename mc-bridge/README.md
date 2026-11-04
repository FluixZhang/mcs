# mc-bridge 0.1.1 — NeoForge server bridge

This is a standalone Gradle project producing a **real server-side NeoForge mod**.
The earlier README described a future multi-loader architecture; this release implements
only **Minecraft 1.20.4 / NeoForge 20.4.237 / Java 17 / IPC protocol 1**. Other loaders,
versions, dimension unload/reset, and entity-type breakdowns are not implemented or advertised.
Loader-independent transport lives in `dev.mcs.bridge.common`; Minecraft adaptation is
in `dev.mcs.bridge.neoforge`. Gson is provided by Minecraft, not shaded into the JAR. NeoForge 20.4 metadata is in
`META-INF/mods.toml`; an identical `META-INF/neoforge.mods.toml` is included for
artifact importers that recognize only the newer name.

## Build

From this standalone repository root (Java 17 toolchain installed):

```sh
./gradlew --max-workers=2 build
```

The included wrapper pins Gradle 8.8. In an MCS checkout, first `cd mc-bridge`.
This repository does not require MCS source or its local `.tools/` directory.

Gradle itself may run on Java 17 or 21; compiled classes target Java 17. NeoGradle
7.0.165 and NeoForge 20.4.237 are pinned, not dynamic versions. The first build downloads
normal upstream Minecraft/NeoForge development dependencies and can take several minutes.
No Gradle installation belongs in the service runtime. Output:

* `build/libs/mc-bridge-neoforge-1.20.4-0.1.1.jar`
* `manifest.json` — release metadata, exact compatibility, SHA-256 and byte size.

## Prototype compatibility boundary

This private-UDS **0.1.1 no-auth prototype is not wire-compatible with the earlier
0.1.0 authenticated prototype**, even though both used protocol number 1. During this
prototype phase, the backend must require exact bridge version **0.1.1** in addition
to protocol/MC/loader consistency. Version checks are not authentication. Do not mix
0.1.0 peers with 0.1.1 or treat the unchanged protocol number as compatibility.

## Installation / backend integration

For **MCS-managed instances**, do not manually copy or rename this mod: import the release
using `bridge-artifact`, then call the stopped-instance `ModpackInstanceManager::install_bridge`
service method. That path verifies compatibility, ownership and integrity and creates the receipt.
See [artifact lifecycle and protocol](https://gitea.fluix.site/fluix/mcs/src/branch/main/doc/bridge-artifacts-and-protocol.md).
The manual steps below describe an isolated protocol harness or a non-managed test server only.

1. Install the exact NeoForge **20.4.237** dedicated server with Minecraft **1.20.4**.
2. Copy the JAR to the server's `mods/` directory. Run the server on **Java 17**.
3. Backend creates/listens on a Unix-domain socket with restrictive parent-directory and
   socket permissions, then launches Minecraft with these environment variables:

   ```sh
   export MCS_BRIDGE_SOCKET=/absolute/private/runtime/bridge.sock
   export MCS_BRIDGE_RUN_ID='<backend-instance-run-id>'
   /usr/lib/jvm/java-17-openjdk-amd64/bin/java @user_jvm_args.txt @libraries/net/neoforged/neoforge/20.4.237/unix_args.txt nogui
   ```

   Missing/empty variables disable the bridge without preventing server startup.
   The bridge is a privileged console, **not a player-permission command gateway**.
   **There is no IPC authentication, credential, or application-level token.** Access
   control relies entirely on the private UDS directory and socket permissions. Anyone
   who can access/replace this socket can act as the backend and run console commands;
   do not expose it to untrusted users or share it across instances.
4. Check hello protocol, run ID, exact bridge version **0.1.1**, Minecraft/loader versions,
   and capabilities for consistency, then send
   `{"type":"hello_ack","protocol":1,"run_id":"<same-run-id>","telemetry_interval_ms":3000}`.
   This exchange is **negotiation only**, not peer authentication or proof of identity.
5. Only after ACK send requests. Match responses by `id`; ordering is not guaranteed.
   If the backend loses the connection after submitting a command, its outcome is unknown:
   **never blindly replay non-idempotent commands**.

The mod connects outbound with Java 17 Unix-domain sockets. UTF-8 JSON objects are
newline-delimited, **maximum 1,048,576 payload bytes per frame** (LF excluded), on both
sides. Invalid UTF-8, malformed JSON, oversized frames, queue overflow, or failed ACK
close the connection. There are no TCP listeners. ACK must include numeric `protocol:1` and the exact string `run_id` from hello; missing
or mismatched fields are rejected. Optional `telemetry_interval_ms` must be an integer
from 100 through 60,000; absent means 3,000 ms. The negotiated interval controls both
socket sends and server-thread snapshot sampling (sampling cannot exceed the actual
tick rate). Malformed/unsupported intervals reject the ACK.

The connection/ACK deadline is 10 s. After negotiation, a partial inbound frame has
a fixed **10 s** budget from its first byte and each outbound frame a fixed **5 s**
budget from dequeue until fully written. Progress does not extend either deadline;
a stalled peer disconnects and reconnects. Idle negotiated sockets without partial
frames are allowed because the backend need not continually send requests. Reconnect
delays grow from 250 ms to 10 s, resetting after a 30 s connection. Reconnect
always reuses the same launch run ID. Server stopping closes the client.
No requests are dispatched before hello negotiation completes. The socket reader never waits for
server work: at most 64 bridge tasks may be queued/executing in `server.execute`;
excess requests receive a structured busy error. Separately, at most 64 unfinished
suggestion providers are retained, each with a 10 s timeout. These limits bound bridge
work, not other mods' independent use of Minecraft's global executor. Late callbacks from old sessions
cannot write to a replacement session. Outbound queue is bounded to 32 frames; command
queue and pending suggestion providers are each bounded to 64.

### Protocol

Client hello (`bridge_version` is read from the installed `mcs_bridge` ModList entry,
not hardcoded in the handshake):

```json
{"type":"hello","protocol":1,"run_id":"...","mc_version":"1.20.4","loader":"neoforge","loader_version":"20.4.237","bridge_version":"0.1.1","capabilities":["telemetry","tick_metrics","players","dimensions","command","complete"]}
```

Requests and representative responses:

```json
{"id":1,"type":"command","command":"list"}
{"id":1,"type":"command_result","success":true,"result":0,"output":["There are 0 of a max of 20 players online: "],"output_truncated":false}
{"id":2,"type":"complete","buffer":"time set d","cursor":10}
{"id":2,"type":"complete_result","success":true,"buffer":"time set d","cursor":10,"suggestions":[{"text":"day","start":9,"end":10,"tooltip":null}],"truncated":false}
```

`complete_result` is the current backend-compatible completion response label (earlier
protocol sketches named it `suggestions`); the array field remains `suggestions`.

`id` is echoed as JSON, not coerced to a number. Input is canonical **without a leading
slash**. Buffers/cursors/ranges use **Java UTF-16 code units**, not UTF-8 bytes or Unicode
code-point indexes. A cursor inside a surrogate pair, outside the buffer, or missing
is invalid. Input must be a string, at most 32,767 UTF-16 units, with no CR/LF or NUL.
Suggestion text replaces `[start,end)` in the original buffer. Tooltips are plain text
or null. Up to 512 suggestions are returned; `truncated` reports clipping. Errors return
`success:false`, an `error` string, and an empty `suggestions` array (or explanatory
`output` for commands). Unsupported message types are ignored.

Execution and completion use **the same `server.createCommandSourceStack()` context**:
console permissions, world, position, identity, and command dispatcher; only output is
replaced by a per-request capture source. Both dispatches are queued with
`server.execute`. Completion futures use callbacks with a 10 s timeout; the server thread
never waits on them. No remote RCON or fake player context is used.

Command feedback captures synchronous `CommandSource.sendSystemMessage` components as
plain text (up to 256 lines / 65,536 UTF-16 units). Components' styling is not preserved.
Asynchronous feedback after the dispatcher returns, global logs, messages sent directly
to players, and output of mods bypassing the command source are **not** guaranteed captured.
Execution uses Minecraft's `performPrefixedCommand` execution context (including function,
execute and return commands). `success` is true when at least one command-result callback
reported success, not transactional game-state success; `result` is the last callback's
integer return value (zero can be valid). `callback_received` identifies commands that
never report an outcome; these conservatively return `success:false`.
Commands calling `sendFailure` but returning normally may therefore have `success:true`:
inspect output/result where business-level success matters. `stop` can end the session
before its response arrives. No transaction/replay guarantees exist.

### Telemetry

A negotiated connection sends the latest server-thread snapshot at the ACK-negotiated
interval (**3 seconds by default**, 100–60,000 ms accepted):

```json
{"type":"telemetry","timestamp":1700000000000,"tps":19.98,"mspt":7.2,"sample_ticks":1200,"sample_seconds":59.95,"online_players":0,"players":[],"dimensions":[{"id":"minecraft:overworld","loaded_chunks":441,"entities":18,"players":0}]}
```

* `timestamp`: Unix epoch milliseconds when the snapshot was sampled, **not send time**.
  During a stalled tick, repeated telemetry may carry a stale timestamp; the backend must
  mark stale data instead of treating repeated samples as fresh health.
* `tps`: null until at least two completed tick samples form a positive interval;
  thereafter measured completed-tick intervals over the last up-to-60 s, capped at 20;
  **not** the estimate `1000 / mspt`. `sample_ticks` and `sample_seconds` expose window size.
* `mspt`: mean elapsed wall-clock time between NeoForge server START/END tick events,
  excluding intentional sleep between ticks. It includes synchronous tick work and pauses
  inside that interval, not all off-thread work or idle-period console tasks.
* Each player: `uuid,name,ping,dimension,x,y,z`; `ping` is Minecraft latency in milliseconds.
* Each dimension: `id,loaded_chunks,entities,players`. Entity count covers all currently loaded
  entities, not just mobs, **only when traversal completes**. Entity visits are capped
  at **10,000 globally per snapshot**; if a dimension cannot be fully counted in the
  remaining budget, it reports `entities:null,entities_truncated:true` instead of a
  guessed count. `entity_scan_truncated` summarizes incomplete entity scans among
  returned dimensions; chunk count is loaded chunks, not necessarily ticking chunks.
  Player/entity snapshots are sampled on the server thread, not by unsafe async iteration.
  At most **256 players and 256 dimensions** are returned, with top-level
  `players_truncated` / `dimensions_truncated` flags. `online_players` remains the
  actual list size even if player details were clipped. Empty dimensions can still
  accurately report zero after the global entity budget is exhausted.

Large snapshots exceeding the frame limit disconnect rather than emit invalid frames.
There are no fabricated TPS/MSPT values and no support claim for safely unloading worlds.

## Integration verification

`tests/integration.py RUNTIME_DIR` runs a fake backend against an already-installed,
EULA-accepted NeoForge 20.4.237 dedicated server. It copies the built mod into that
runtime, checks the hello/ACK gate, telemetry, commands, completion ranges, rejection
of slash-prefixed input, reconnect identity, and clean shutdown. Use a disposable runtime
**outside the build tree**, e.g. `/data/srv/mcs/data/bridge-integration`. The script creates
an offline test world and binds the Minecraft port to loopback. Do not point it at a
production world. See `TESTING.md` for actual release verification results.
