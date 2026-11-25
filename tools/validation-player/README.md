# Offline validation player

`/opt/mcs-validation-player/probe PORT MC_VERSION USERNAME CHAT_TOKEN` connects to **127.0.0.1 only**. Use an isolated throwaway Java Edition server with `online-mode=false`, `enforce-secure-profile=false`, `network-compression-threshold=-1`, and (when whitelisted) the offline UUID for `USERNAME`. Do not relax authentication on a public server.

After the server replies to the player's private readiness `/tell`, stdout emits `MCS_PLAYER_READY`. Send `chat\n` on stdin to send the token once as ordinary public player chat. `quit\n` or closing stdin disconnects; the total lifetime is limited to 90 seconds. Exit status is zero on controller-requested shutdown and nonzero on protocol/timeout errors. No reconnect, movement loop, chunk storage or rendering.

## Implementation and releases

The production probe is the standalone Rust executable from [`tools/fake_player`](../fake_player/). It connects directly to the game socket, not to the Bridge IPC socket. The worker still owns the assertions: seeing the probe exit successfully is not evidence of a working Bridge event. No Python interpreter, Node player, npm modules, official launcher, or accounts are needed to run the probe.

The allowlist covers the 23 Java releases **1.20.1–1.20.6, 1.21 through 1.21.11 (including 1.21 itself), 26.1, 26.1.1, 26.1.2, 26.2 and 26.3**. Same-protocol patch releases share codecs (wire versions 763–777). Unknown releases and snapshots are rejected before opening the socket. Protocol support does not imply that a modpack accepts vanilla clients, nor that its Bridge has passed validation. This is not a general Forge/FML modpack client.

The historical `legacy.cjs`, npm lockfile and Python client in the bridge submodule are references only, not runtime fallbacks. `probe` in this directory is a checkout-only launcher for the compiled Rust binary. Set `MCS_FAKE_PLAYER_BIN` to test an alternative build with this launcher.

## Tests

From the checkout:

```sh
cargo test --locked --manifest-path tools/fake_player/Cargo.toml
cargo build --locked --manifest-path tools/fake_player/Cargo.toml
python3 -B tools/validation-player/test_probe.py
```

The scripted loopback fixture exercises login, configuration (or the direct Login-to-Play transition on 763), teleport acknowledgement, private readiness echo, one-shot public chat, keepalive, respawn and shutdown for every allowlisted release. It is independent of a real server. For a real round trip use a local official **bundled server JAR**, a compatible JDK and temporary space for a throwaway world. Only pass `--accept-eula` if authorized. Example:

```sh
python3 tools/validation-player/smoke_vanilla.py --accept-eula 1.20.2 /path/to/server-1.20.2.jar
```

Pass `--image LOCAL_IMAGE` to exercise the packaged client instead (Linux Docker host networking, no port published). The test waits for readiness, checks the server log for ordinary public chat, runs `kill`, reads the resulting deathCount, verifies full health after respawn, and stops both processes. It does not install a Bridge or certify loader compatibility.

The worker-to-Bridge path was also exercised end to end on **Fabric 0.20.1 / Minecraft 1.20.2** and **NeoForge 26.1.2.128 / Minecraft 26.1.2**: all 14 advertised checks passed on both. These runs check actual IPC observations (including advancement and death), not just the vanilla game socket.

## Validation environment lifecycle

In System Administration → Bridge compatibility validation, select the **target loader build**, not just a candidate JAR. Under the operator's standing authorization, verification automatically sets `eula=true` for new and existing validation seeds, without a per-build checkbox. This policy does not apply to game instances. For Forge and NeoForge the lab verifies the exact official installer; for Fabric it resolves the official server profile and verified libraries. All three build their isolated target under `bridge-validation/seeds/<loader>/<mc>/<build>/`. A failed or interrupted install does not publish a partially built seed.

An exact published seed skips installation entirely. For a new target, the validation lab first tries the shared server foundation SHA-256 store (`server-foundation/library-cache/`), also used by ordinary server installation. Fabric uses publisher SHA-256; Forge/NeoForge query the derived SHA-1/size index for files explicitly declared by the authenticated installer. Mojang bundle inputs can use the same index. An index hit is a hint: the bytes actually staged must match the content address and the requested checksum/size. Existing verified sibling and official acquisition paths handle misses. Each installer gets private reflinks or byte copies, not writable hard links to the cache. Generated launch arguments, processors and patched outputs are not substituted just because a filename matches.

The separate `server-foundation/library-index/index.sqlite3` is derived metadata, not a source of trusted downloads. Startup reconciles existing objects and seed references in the background under `seed.lock`; new publications update the index. The lab root, index directory, and cache must be owned by the service and not writable by group/others. The catalog's `library_cache` reports **unique object count**, **unique logical bytes**, and **seed-relative path references**. Null means the inventory is not ready/available, not zero. Multiple references to one object count once in the first two metrics. These are not filesystem usage figures. Preparation logs report verified prefill hits/bytes, known misses and private copies/reflinks; hits are not a measurement of download traffic avoided by an official installer. No automatic removal of unreferenced objects is performed. See [server foundation cache](../../doc/server-foundation-cache.md) for upgrade, rollback and manual clearing.

Managed Java runtimes are reused by major version. The executing JVM gets a private copy-on-write tree (or a private copy where reflinks are unavailable). Worlds, configuration, mods, logs and the scoreboard never carry over to the next run. Automatic provisioning does not create a persistent game instance or publish a game port.

For death validation the backend issues `kill McsProbe` on the isolated server. A nonzero vanilla `deathCount` establishes that the player actually died; a matching Bridge death event is separately required to pass. The probe retries an ineffective kill a bounded number of times. Old run records are not reclassified; start a new run for new evidence.
