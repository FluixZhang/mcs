// Live, read-only; requires an explicit deployment signal from the operator.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { X509Certificate, createHash } = require('node:crypto');
const { chromium } = require('/home/ubuntu/.npm/_npx/e41f203b7505f1fb/node_modules/playwright');
const host = 'mc.kczhang.x', origin = `https://${host}`;
const instance = 'homestead-2-0-1-07c545c50f774eb76167d36c';
const file = 'expandeddelight-0.3.2.jar', title = 'Expanded Delight';
const inventory = `/api/instances/${instance}/mods`, project = '/api/catalog/mods/curseforge/620770';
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
      return await auth.evaluate(async ({path, data}) => (await fetch(path, {method:'POST', headers:{'Content-Type':'application/json', 'X-MCS-Request':'1'}, body:JSON.stringify(data)})).status, {path, data});
    } finally { allowedPost = null; }
  }
  try {
    const ctx = await browser.newContext({serviceWorkers:'block', viewport:{width:1536,height:960}});
    ctx.setDefaultTimeout(45000);
    await ctx.route('**/*', async route => {
      const r = route.request(), u = new URL(r.url());
      if (u.origin !== origin) return route.abort(); // no external media or external navigation
      if (u.pathname === '/api/catalog/mods/search' || u.pathname === `${inventory}/${file}/description`) {
        violations.push('unexpected fallback: ' + u.pathname); return route.abort();
      }
      if (['GET','HEAD'].includes(r.method())) return route.continue();
      if (r.method() === 'POST' && allowedPost === u.pathname && auth && r.frame() === auth.mainFrame()) return route.continue();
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
    const button = name => page.getByRole('button',{name,exact:true});
    async function observe(path, action) {
      const [r] = await Promise.all([page.waitForResponse(r => new URL(r.url()).origin === origin && new URL(r.url()).pathname === path && r.request().method() === 'GET'), action()]);
      assert.equal(r.status(), 200); return [await r.json(), new URL(r.url()).searchParams];
    }
    stage = 'identify installed Homestead jar';
    const [info] = await observe(inventory, () => page.goto(origin));
    const matches = info.mods.filter(m => m.file === file);
    assert.equal(matches.length, 1); const [mod] = matches;
    assert.equal(mod.mod_id, 'expandeddelight');
    assert.deepEqual(mod.platforms, [], 'fixture unexpectedly has a platform association');
    assert.deepEqual(mod.upgrade_projects, [], 'fixture unexpectedly has an upgrade association');
    assert.ok(mod.catalog_projects?.some(p => p.provider === 'curseforge' && String(p.project_id) === '620770'),
      'missing CurseForge project 620770 in catalog_projects');
    await page.getByRole('textbox',{name:'搜索模组',exact:true}).fill(file);
    await button(`查看 ${mod.name || file} 的详情`).click();
    stage = 'open local CurseForge description directly';
    const [detail] = await observe(project, () => button('模组详细介绍').click());
    assert.equal(detail.provider, 'curseforge'); assert.equal(String(detail.project_id), '620770');
    assert.equal(detail.name, title); assert.equal(detail.description_format, 'html');
    const view = page.getByRole('group',{name:'项目详情视图',exact:true});
    assert.equal(await view.getByRole('button',{name:'模组介绍',exact:true}).getAttribute('aria-pressed'), 'true');
    // Match actual visible prose to the CF description, not just the name/summary or HTTP 200.
    const rich = page.locator('dialog:modal div.break-words.leading-7');
    await rich.waitFor();
    assert.ok(await rich.evaluate((el, html) => {
      const norm = s => s.replace(/\s+/g,' ').trim();
      const rendered = norm(el.innerText), doc = new DOMParser().parseFromString(html,'text/html');
      const snippets = [...doc.querySelectorAll('p,li,h1,h2,h3')].map(e => norm(e.textContent)).filter(s => s.length >= 25);
      return rendered.length >= 50 && snippets.some(s => rendered.includes(s));
    },detail.description));
    console.log(`PASS: ${title} (${file}) → readable CurseForge description, directly from local details.`);
    await button('返回模组信息').click();
    stage = 'open compatible CF releases directly from local details';
    const [list, query] = await observe(project + '/versions', () => button('版本升级').click());
    const cf = page.getByRole('group',{name:'版本来源',exact:true}).getByRole('button',{name:'CurseForge',exact:true});
    assert.equal(await cf.getAttribute('aria-pressed'), 'true');
    assert.equal(await view.getByRole('button',{name:'选择版本',exact:true}).getAttribute('aria-pressed'), 'true');
    assert.equal(query.get('loader'),'fabric'); assert.equal(query.get('game_version'),'1.20.1');
    assert.equal(String(list.project_id),'620770'); assert.ok(list.versions.length);
    const first = list.versions[0], label = first.name || first.version_number;
    assert.ok(label); const row = page.locator('article button[aria-expanded]').filter({hasText:label}).first();
    const [release] = await observe(project + '/versions/' + encodeURIComponent(first.version_id), () => row.click());
    assert.equal(release.version_id,first.version_id); assert.equal(await row.getAttribute('aria-expanded'),'true');
    assert.ok(release.game_versions.includes('1.20.1') && release.loaders.some(s => s.toLowerCase() === 'fabric'));
    await page.getByRole('heading',{name:'版本信息',exact:true}).waitFor();
    console.log(`PASS: browsed ${list.versions.length} CurseForge releases; opened ${first.version_id} (${label}). No version selected for upgrade.`);
  } finally {
    try {
      if (logged) { const code = await session('/api/auth/logout',{}); if (code < 200 || code >= 300) throw Error('logout failed'); }
      assert.deepEqual(violations,[]);
    } finally { await browser.close(); }
  }
}
if (process.argv.length !== 3 || process.argv[2] !== '--deployed') {
  console.error('Not started. After deployment confirmation, pass --deployed.'); process.exitCode = 2;
} else run().catch(e => { console.error('FAIL at ' + stage + ': ' + (['startup','login'].includes(stage) ? e.name : e.message.split('\n').slice(0,3).join(' '))); process.exitCode = 1; });
