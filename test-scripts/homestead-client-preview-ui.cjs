// Live, read-only; requires an explicit deployment signal from the operator.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { X509Certificate, createHash } = require('node:crypto');
const { chromium } = require('/home/ubuntu/.npm/_npx/e41f203b7505f1fb/node_modules/playwright');
const host = 'mc.kczhang.x', origin = `https://${host}`;
const instance = 'homestead-2-0-1-07c545c50f774eb76167d36c';
const inventory = `/api/instances/${instance}/mods`, disable = `${inventory}/disable-clients`;
let stage = 'startup';
function creds() {
  const raw = fs.readFileSync('/data/srv/mcs/.local-admin-initial', 'utf8');
  let obj;
  try { obj = JSON.parse(raw); } catch {
    obj = Object.fromEntries([...raw.matchAll(/^\s*([\w.-]+)\s*[:=]\s*(.+)$/gm)].map(([,k,v]) => [k,v.trim().replace(/^["']|["']$/g,'')]));
  }
  const get = re => Object.entries(obj).find(([k]) => re.test(k))?.[1];
  const username = get(/(username|user|用户名|账号)$/i), password = get(/(password|密码)$/i);
  if (!username || !password) throw Error('credential format');
  return { username, password };
}
async function run() {
  const cert = new X509Certificate(fs.readFileSync('/data/srv/nginx/cert/1286-kczhang.x.crt'));
  const pin = createHash('sha256').update(cert.publicKey.export({format:'der', type:'spki'})).digest('base64');
  const browser = await chromium.launch({executablePath:'/home/ubuntu/.cache/ms-playwright/chromium-1248/chrome-linux64/chrome', args:[`--host-resolver-rules=MAP ${host} 127.0.0.1`, `--ignore-certificate-errors-spki-list=${pin}`, '--no-proxy-server']});
  let auth, logged = false, allowedPost = null;
  const violations = [];
  async function session(path, data) {
    allowedPost = path;
    try {
      return await auth.evaluate(async ({path, data}) => (await fetch(path, {method:'POST', redirect:'error', headers:{'Content-Type':'application/json', 'X-MCS-Request':'1'}, body:JSON.stringify(data)})).status, {path, data});
    } finally { allowedPost = null; }
  }
  try {
    const ctx = await browser.newContext({serviceWorkers:'block', viewport:{width:1536,height:960}});
    ctx.setDefaultTimeout(45000);
    await ctx.route('**/*', async route => {
      const r = route.request(), u = new URL(r.url());
      if (u.origin !== origin) return route.abort(); // no external media or external navigation
      if (u.pathname === disable) { violations.push('disable endpoint requested'); return route.abort(); }
      if (['GET','HEAD'].includes(r.method())) return route.continue();
      if (r.method() === 'POST' && ['/api/auth/login','/api/auth/logout'].includes(u.pathname) && allowedPost === u.pathname && !u.search && auth && r.frame() === auth.mainFrame()) return route.continue();
      violations.push(r.method() + ' ' + u.pathname); return route.abort();
    });
    // Only server-to-browser traffic on the application's read-only subscriptions.
    await ctx.routeWebSocket('**/*', ws => {
      const u = new URL(ws.url());
      if (u.origin !== `wss://${host}` || !(/^\/api\/(workspace|tasks)\/stream$/.test(u.pathname) || u.pathname === inventory + '/status/stream')) return ws.close();
      ws.onMessage(() => { violations.push('client WebSocket frame'); ws.close(); });
      ws.connectToServer();
    });
    auth = await ctx.newPage(); stage = 'login';
    await auth.goto(origin + '/api/auth/me');
    assert.equal(await session('/api/auth/login', creds()), 200); logged = true;
    const page = await ctx.newPage();
    await page.addInitScript(id => { localStorage.setItem('mcs.selectedInstanceId',id); sessionStorage.setItem('mcs.workspace.taskTab','mods'); }, instance);
    stage = 'open Homestead batch preview';
    await page.goto(origin);
    const response = page.waitForResponse(r => r.url() === origin + disable + '/preview' && r.request().method() === 'GET');
    const [r] = await Promise.all([response, page.getByRole('button',{name:'禁用客户端模组',exact:true}).click()]);
    assert.equal(r.status(),200);
    const plan = await r.json();
    assert.deepEqual([plan.candidate_count,plan.cascade_count,plan.total_count],[76,2,78]);
    assert.equal(plan.requires_ack,true);
    assert.ok(Array.isArray(plan.unknown) && plan.unknown.length > 0);
    const dialog = page.getByRole('dialog',{name:'确认停用客户端模组',exact:true});
    for (const text of ['初始目标 76','级联停用 2','合计 78']) await dialog.getByText(text,{exact:true}).waitFor();
    stage = 'verify visible coverage risk';
    const warning = dialog.locator('section').filter({has:page.getByRole('heading',{name:'部分依赖无法核实',exact:true})});
    await warning.getByText('下面这些模组不会被停用。我们还不能确定它们是否依赖这次要停用的模组。如果有依赖，下次启动服务器时，它们可能加载失败。',{exact:true}).waitFor();
    const risks = warning.getByRole('listitem');
    await risks.first().waitFor();
    assert.deepEqual(await risks.allInnerTexts(),plan.unknown);
    console.log(`Preview: 76 initial + 2 cascades = 78. Displayed ${plan.unknown.length} coverage risks. Example: ${plan.unknown[0]}`);
    stage = 'verify acknowledgement gate and cancel';
    const check = warning.getByRole('checkbox',{name:'我已核对上述未确认的依赖风险，仍要按此清单停用',exact:true});
    const confirm = dialog.getByRole('button',{name:'确认停用 78 个模组',exact:true});
    assert.equal(await check.isChecked(),false);
    assert.equal(await confirm.isDisabled(),true);
    await check.check();
    assert.equal(await confirm.isEnabled(),true);
    await dialog.getByRole('button',{name:'取消',exact:true}).click();
    await dialog.waitFor({state:'detached'});
    await page.close();
  } finally {
    try {
      if (logged) { const code = await session('/api/auth/logout',{}); if (code < 200 || code >= 300) throw Error('logout failed'); }
      assert.deepEqual(violations,[]);
    } finally { await browser.close(); }
  }
  console.log('PASS: confirmation gated by acknowledgement; canceled without submitting. Logged out; no mutation attempted.');
}
if (process.argv.length !== 3 || process.argv[2] !== '--deployed') {
  console.error('Not started. After deployment confirmation, pass --deployed.'); process.exitCode = 2;
} else run().catch(e => { console.error('FAIL at ' + stage + ': ' + (['startup','login'].includes(stage) ? e.name : e.message.split('\n').slice(0,3).join(' '))); process.exitCode = 1; });
