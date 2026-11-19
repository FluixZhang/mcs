// Read-only smoke test using an already signed-in MCS browser session. Never export cookies.
// MCS_SITE=https://mc.example MCS_CDP=http://127.0.0.1:9222 node test-scripts/messages-live-smoke.mjs
import assert from 'node:assert/strict';
const site = new URL(process.env.MCS_SITE || 'https://mc.kczhang.x').origin;
const cdp = process.env.MCS_CDP || 'http://127.0.0.1:9222';
const tabs = await fetch(`${cdp}/json/list`).then(r => r.json());
const tab = tabs.find(p => p.type === 'page' && p.url.startsWith(site + '/'));
if (!tab) throw new Error('Open a signed-in MCS tab first');
const ws = new WebSocket(tab.webSocketDebuggerUrl);
await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = reject; });
try {
  const expression = `(${async function () {
    const get = async path => {
      const r = await fetch(path, {cache:'no-store'});
      if (!r.ok) throw new Error(path + ' HTTP ' + r.status);
      return r.json();
    };
    const response = await get('/api/instances');
    const list = Array.isArray(response) ? response : response.instances;
    const id = list?.[0]?.metadata?.id ?? list?.[0]?.id;
    if (!id) throw new Error('No instance found');
    const root = `/api/instances/${encodeURIComponent(id)}/messages`;
    const [config, archive, live] = await Promise.all([get(root+'/config'),get(root+'/runs'),get(root)]);
    return {id, config, archives:Array.isArray(archive.runs), historyCount:archive.runs.length, matched:live.instance_id===id, supported:live.status.supported};
  }})()`;
  const reply = new Promise((resolve,reject) => { ws.onmessage = e => { const data=JSON.parse(e.data); if(data.id===1) resolve(data); }; ws.onerror=reject; });
  ws.send(JSON.stringify({id:1,method:'Runtime.evaluate',params:{expression,awaitPromise:true,returnByValue:true}}));
  const result=await Promise.race([reply,new Promise((_,reject)=>setTimeout(()=>reject(new Error('CDP timeout')),15000).unref())]);
  if(result.result?.exceptionDetails) throw new Error(result.result.exceptionDetails.exception?.description || 'Browser check failed');
  const value=result.result.result.value;
  assert.equal(value.archives,true); assert.equal(value.matched,true); assert.equal(typeof value.supported,'boolean');
  console.log(JSON.stringify(value));
} finally { ws.close(); }
