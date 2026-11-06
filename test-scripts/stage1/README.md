# Stage 1 — isolated real Minecraft API acceptance

## Boundaries

- All JVMs, installers, backend and auth/client processes run through **Docker Compose V2**, using only `/data/srv/mcs/docker-compose.integration-stage1.yml` (project `mcs-stage1`). Never execute `compose up` from the build tree, `docker run`, host Java, or the production compose.
- Only test data mount: `/data/srv/mcs/data/integration-stage1`. All containers join existing external `nginx_net`, have explicit container names, `restart: unless-stopped`, `TZ=Asia/Shanghai`; no host port mappings. UID/GID is `1000:1000` on this host. Runner/backend container memory limit 1536MiB includes JVM and backend overhead; game JVMs are sequential, Xms256M/Xmx1024M.
- `online-mode=false` and empty `server-ip` are **only** for these isolated test fixtures. No public ingress is configured. Do not route production traffic to these containers.
- Production compose and services are not changed. Auth mock is isolated; only exact `auth_session=stage1` plus `X-App-Client-ID: mcs-stage1` receives admin. This fixed test credential is not a production credential; do not reuse the mock for production.

## Consent and pinned provenance

Minecraft EULA: <https://aka.ms/MinecraftEULA>. Preparation **refuses** unless the invoking operator explicitly exports `MCS_ACCEPT_EULA=true`. The current test session's user explicitly authorized this EULA, so this session may set it; a committed fixture, past execution or this README does **not** establish consent for another operator/session. No script accepts additional third-party terms.

The committed `fixtures.lock.json` is the default and mandatory source of exact Java/MC/installer URLs, versions, upstream SHA1/SHA256 and local SHA256. Existing runtime lock must agree with the committed matrix and artifact identities. **No implicit latest resolution or `--refresh-lock` exists.** The recorded Adoptium metadata URLs describe the initial resolution only; downloads use locked package URLs. Host-side Python handles downloads/checksums/extraction, never launches Java. Requires Python 3.12+ (safe tar extraction filter).

Forge installer metadata includes a project request not to automate downloading/installing and suggests supporting its developers. This advisory was reported to the operator. If a future dependency requires additional affirmative agreement, stop and ask rather than auto-accept.

`reused-libraries.sha256.json` records the original local source and every copied NeoForge library hash. Existing `/data/srv/build/mcs/test-data/bridge-integration/libraries` was copied, not modified or mounted. This is exact NeoForge 1.20.4/20.4.237 runtime reuse; it is **not** a claim that a fresh NeoForge installation completed. Official NeoForge installer reached processors but `DOWNLOAD_MOJMAPS` requires external HTTPS and timed out. Existing patched server/args/libraries passed real launch acceptance. Installer failure logs remain in runtime evidence.

## Single entry (recommended)

After explicitly agreeing to Minecraft EULA for this invocation:

```bash
export MCS_ACCEPT_EULA=true
bash /data/srv/build/mcs/test-scripts/stage1/run.sh \
  /data/srv/build/mcs/mcs-backend/target/release/mcs-backend
```

This single entry checks prerequisites and a nonblocking per-test-root `flock`, cleans only the dedicated project from an interrupted prior run, prepares/checksums pinned fixtures, prefetches Forge-declared dependencies, builds the small runtime image, verifies/reuses installed loader fixtures (or runs their official installers in Compose when absent), runs the complete API matrix and container-recovery phases, tears down, and writes `results.json`. An EXIT trap also tears down the dedicated Compose on failure. The binary must already have been built by the main release build; this harness does not rebuild Rust/production.

`client` and `runner` are in the opt-in `tools` Compose profile, so even an unqualified `compose up` does **not** start a completed test client in a restart loop. The scripts explicitly `up auth backend` only and use one-shot `compose run --rm -T` for tools. Do not enable the tools profile with `up`; target tools with `run`.

An existing Forge main JAR is reused only if its SHA1 matches the pinned official installer's `version.json`; all declared dependency files have already been checked by preparation. Existing NeoForge reuse verifies the committed inventory. This avoids repeated downloads/installers on successful fixtures. A first fresh installation remains bounded by a 420s timeout and fails clearly on network failure; it does not fabricate a usable loader.

## Individual steps / diagnosis

The commands below are host-side orchestration/download/build only. Do not run while another stage1 acceptance session owns the fixtures. Build context is the stage1 source directory; all `compose` commands execute after `cd /data/srv/mcs`.

```bash
SRC=/data/srv/build/mcs/test-scripts/stage1
# Only after the current operator explicitly agrees to the EULA:
export MCS_ACCEPT_EULA=true
python3 "$SRC/prepare.py"
python3 "$SRC/prefetch-forge.py"
docker build -t mcs-stage1-runtime:local -f "$SRC/Dockerfile" "$SRC"
cp "$SRC/compose.yml" /data/srv/mcs/docker-compose.integration-stage1.yml
cd /data/srv/mcs
docker compose -f docker-compose.integration-stage1.yml config --quiet
# First fixture installation (do not needlessly repeat on the installed fixtures):
bash "$SRC/install.sh"
# Main agent builds the release binary separately; this script never compiles it.
bash "$SRC/run-api.sh" /data/srv/build/mcs/mcs-backend/target/release/mcs-backend
```

On this host container outbound HTTPS times out while host downloads work; official Forge-declared dependencies and vanilla server jar were prefetched and validated on the host, then the real Forge installer succeeded in Compose. Installer startup can still spend time resolving/checking external hosts. A repeated installation attempt was aborted when host checks stalled; it is not required for rerunning API tests. No firewall/DNS/production configuration was changed. A new host without reusable NeoForge libraries requires working container HTTPS to finish its official installer; it cannot reproduce the reuse path from these manifests alone.

The minimal runtime image pins the Ubuntu base digest and adds CA certificates. Package repositories are not immutable snapshots; actual image identity is saved in `evidence/runtime-image.json`. This is artifact-provenance reproducibility, not a promise of bit-identical apt image rebuilds.

`run-api.sh` stages the binary safely after stopping backend, stores its hash and resolved Compose, and runs:

1. Public health, unauthenticated/bad-session 401, authenticated identity, missing/wrong Origin and missing marker 403.
2. Register all five exact combinations (or reuse existing registrations), preflight, two concurrent start calls (200+409), wait for **new** `Done (` log output and TCP 25565 via `mcs-stage1-backend`, stop, confirm closed run records.
3. Stop/delete/recreate backend; verify all registrations and historical runs persist.
4. Start real Vanilla, SIGKILL/delete/recreate backend; require quarantine, blocked start409, explicit recovery confirmation, new real readiness and clean stop.
5. Capture final logs and `compose down --remove-orphans` in an EXIT trap, including on failure. Does not delete fixtures or databases. No Minecraft child remains running after Compose teardown. `run.sh` then executes `summarize.py` to refresh the committed small summary.

State `running` alone is **not** game readiness. MC 1.7.10 has legacy security behavior; use only in this test environment.

## Evidence

Large logs and DB stay under the service data directory, not Git. `evidence/api-{matrix,retention,crash-start,recovery}.json` records API responses without cookie headers; process logs stay in each fixture's `logs/`. `results.json` is the small reviewable summary with binary/image/fixture hashes and outcomes. Historical run records may remain across reruns; no production history is involved.

