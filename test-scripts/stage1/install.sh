#!/usr/bin/env bash
# Dependencies are prepared by prepare.py and prefetch-forge.py; no host Java.
set -euo pipefail
cd /data/srv/mcs
ROOT=/data/srv/mcs/data/integration-stage1
mkdir -p "$ROOT/evidence" "$ROOT/tmp"
compose() { docker compose -f /data/srv/mcs/docker-compose.integration-stage1.yml "$@"; }
compose run --rm -T --name mcs-stage1-java-probe runner /bin/sh -ec '/stage1/java/8/bin/java -version; /stage1/java/17/bin/java -version' 2>&1 | tee "$ROOT/evidence/java-probe.log"
if python3 - <<'PY'
import hashlib,json,pathlib,zipfile,sys
r=pathlib.Path('/data/srv/mcs/data/integration-stage1')
p=r/'servers/forge-1.12.2/forge-1.12.2-14.23.5.2860.jar'
with zipfile.ZipFile(r/'downloads/forge-installer.jar') as z:
    v=json.loads(z.read('version.json'))
    a=next(x['downloads']['artifact'] for x in v['libraries'] if x['name'].startswith('net.minecraftforge:forge:'))
if not p.exists() or hashlib.sha1(p.read_bytes()).hexdigest()!=a['sha1']: sys.exit(1)
print('PASS reuse existing Forge server JAR: exact installer-declared SHA1; declared dependencies verified during prefetch')
(r/'evidence/forge-reuse.txt').write_text('Reused Forge 14.23.5.2860 server JAR, exact installer version.json SHA1 verified; official dependencies verified by prefetch-forge.py.\n')
PY
then
    : # Intentionally reuse a previously installed, checksum-verified fixture.
else
    compose run --rm -T --name mcs-stage1-forge-install runner /bin/sh -ec 'cd /stage1/servers/forge-1.12.2; timeout --foreground 420s /stage1/java/8/bin/java -Xmx768M -jar /stage1/downloads/forge-installer.jar --installServer .' 2>&1 | tee "$ROOT/evidence/forge-install.log"
    grep -q 'server installed successfully' "$ROOT/evidence/forge-install.log"
fi
# Existing NeoForge server was copied read-only-at-source, including exact patched
# server JAR. Verify *all original copied files* before using it. Its official
# installer DOWNLOAD_MOJMAPS processor requires container HTTPS egress and cannot
# complete on this host. This is explicitly a reuse path, NOT an install success.
if [[ -f "$ROOT/reused-libraries.sha256.json" ]]; then
    python3 - <<'PY'
import hashlib,json,pathlib
r=pathlib.Path('/data/srv/mcs/data/integration-stage1')
m=json.loads((r/'reused-libraries.sha256.json').read_text())
for name,expected in m['files'].items():
    p=r/'servers/neoforge-1.20.4/libraries'/name
    assert p.is_file() and hashlib.sha256(p.read_bytes()).hexdigest()==expected, str(p)
(r/'evidence/neoforge-reuse.txt').write_text('Verified exact existing NeoForge 20.4.237 libraries against reused-libraries.sha256.json; official installer not fully completed due container HTTPS timeout.\n')
print('PASS exact NeoForge copied libraries inventory')
PY
else
    compose run --rm -T --name mcs-stage1-neo-install runner /bin/sh -ec 'cd /stage1/servers/neoforge-1.20.4; timeout --foreground 420s /stage1/java/17/bin/java -Xmx768M -jar /stage1/downloads/neoforge-installer.jar --installServer .' 2>&1 | tee "$ROOT/evidence/neoforge-install.log"
    grep -q 'server installed successfully' "$ROOT/evidence/neoforge-install.log"
fi
