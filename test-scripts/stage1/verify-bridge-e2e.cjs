// End-to-end bridge verification: create a NeoForge instance matching a bridge build,
// install the bridge, start it, and confirm the JVM telemetry arrives from inside the JVM.
// This starts a real Minecraft server inside the container and stops it again.
const fs = require('node:fs');
const assert = require('node:assert/strict');
const base = process.env.MCS_URL || 'https://mc.kczhang.x';
const pause = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const pages = await (await fetch('http://127.0.0.1:9222/json')).json();
  const ws = new WebSocket(pages.find(p => p.type === 'page').webSocketDebuggerUrl);
  await new Promise(r => ws.addEventListener('open', r, { once: true }));
  const cookies = await new Promise((res, rej) => { ws.addEventListener('message', e => { const m = JSON.parse(e.data); if (m.id === 1) m.error ? rej(m.error) : res(m.result); }); ws.send(JSON.stringify({ id: 1, method: 'Network.getCookies', params: { urls: [base] } })); });
  ws.close();
  const session = process.env.MCS_TEST_SESSION || cookies.cookies.find(c => c.name === 'auth_session').value;
  const H = { Cookie: `auth_session=${session}`, Origin: base, 'X-MCS-Request': '1' };
  const req = async (path, method = 'GET', body) => {
    const response = await fetch(base + path, { method, headers: { ...H, ...(body ? { 'Content-Type': 'application/json' } : {}) }, body: body ? JSON.stringify(body) : undefined });
    const text = await response.text();
    let data; try { data = JSON.parse(text); } catch { data = { raw: text.slice(0, 300) }; }
    return { status: response.status, data };
  };
  const pollJob = async (id, timeout = 600000) => {
    const start = Date.now();
    while (Date.now() - start < timeout) {
      const r = await req(`/api/installations/${id}`);
      assert.equal(r.status, 200, JSON.stringify(r));
      if (['succeeded', 'failed', 'cancelled'].includes(r.data.status)) return r.data;
      await pause(1500);
    }
    throw new Error('install timeout');
  };
  const out = process.env.EVIDENCE_DIR || '/data/srv/build/mcs/test-data/integration-import';
  fs.mkdirSync(out, { recursive: true });
  const instanceId = 'verify-bridge-' + Date.now().toString(36);
  const evidence = { instanceId };
  try {
    const created = await req('/api/installations/base', 'POST', {
      kind: 'neoforge', mc_version: '1.20.4', loader_version: '20.4.237',
      name: '验收桥接 NeoForge 1.20.4', instance_id: instanceId, agree_eula: true,
    });
    assert.equal(created.status, 202, JSON.stringify(created));
    const job = await pollJob(created.data.id);
    assert.equal(job.status, 'succeeded', JSON.stringify(job).slice(0, 800));
    evidence.installed = job.result?.instance?.metadata?.id;

    const status0 = await req(`/api/instances/${instanceId}/bridge`);
    assert.equal(status0.status, 200, JSON.stringify(status0));
    evidence.bridgeBefore = status0.data;
    // The instance may already have the bridge because registration installs it
    // best-effort for a compatible instance; either way it must end up installed.
    assert.equal(status0.data.compatible, true, 'a matching bridge build must be selectable: ' + JSON.stringify(status0.data));

    const installed = await req(`/api/instances/${instanceId}/bridge`, 'POST');
    assert.equal(installed.status, 200, JSON.stringify(installed));
    evidence.receipt = installed.data;
    const status1 = await req(`/api/instances/${instanceId}/bridge`);
    assert.equal(status1.data.installed, true, JSON.stringify(status1.data));
    evidence.bridgeAfter = status1.data;


    const started = await req(`/api/instances/${instanceId}/start`, 'POST');
    assert.equal(started.status, 200, JSON.stringify(started));
    let telemetry = null;
    const start = Date.now();
    while (Date.now() - start < 240000) {
      const m = await req(`/api/instances/${instanceId}/metrics`);
      if (m.status === 200 && m.data?.bridge?.connected) { telemetry = m.data; break; }
      const detail = await req(`/api/instances/${instanceId}`);
      if (detail.data?.metadata?.state === 'crashed' || detail.data?.metadata?.state === 'stopped') {
        evidence.crashed = detail.data?.last_error;
        break;
      }
      await pause(3000);
    }
    evidence.telemetry = telemetry ? { bridge: telemetry.bridge, jvm: telemetry.telemetry?.jvm, tps: telemetry.telemetry?.tps, players: telemetry.telemetry?.online_players } : null;
    await req(`/api/instances/${instanceId}/stop`, 'POST');
    await pause(3000);

    fs.writeFileSync(`${out}/bridge-e2e.json`, JSON.stringify(evidence, null, 2));
    console.log(JSON.stringify(evidence, null, 2));
    assert(telemetry, 'bridge telemetry must arrive once the server is running: ' + JSON.stringify(evidence));
    assert(telemetry.telemetry?.jvm?.heap_used_bytes > 0, 'JVM heap must be reported from inside the JVM');
  } catch (error) {
    fs.writeFileSync(`${out}/bridge-e2e.json`, JSON.stringify(evidence, null, 2));
    throw error;
  }
})().catch(e => { console.error(e); process.exitCode = 1; });
