// Real-browser verification of the rebuilt instance workspace, task drawer and base-server creation.
// It performs ONE real vanilla install (downloads the official server.jar inside the container)
// and never starts Minecraft.
const fs = require('node:fs');
const assert = require('node:assert/strict');
const pause = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const pages = await (await fetch(process.env.CDP_URL || 'http://127.0.0.1:9222/json')).json();
  const ws = new WebSocket(pages.find(p => p.type === 'page').webSocketDebuggerUrl);
  await new Promise(r => ws.addEventListener('open', r, { once: true }));
  let seq = 0;
  const pending = new Map();
  ws.addEventListener('message', e => { const m = JSON.parse(e.data); if (pending.has(m.id)) { pending.get(m.id)(m); pending.delete(m.id); } });
  const send = (method, params = {}) => new Promise((resolve, reject) => { const id = ++seq; pending.set(id, m => m.error ? reject(m.error) : resolve(m.result)); ws.send(JSON.stringify({ id, method, params })); });
  const run = async expression => { const r = await send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true }); if (r.exceptionDetails) throw Error(JSON.stringify(r.exceptionDetails)); return r.result.value; };
  const wait = async (expression, timeout = 60000) => { const start = Date.now(); while (Date.now() - start < timeout) { try { if (await run(`Boolean(${expression})`)) return; } catch (_) { /* navigation in flight */ } await pause(250); } throw Error('Timed out: ' + expression + '\n' + await run(`document.body ? document.body.innerText.slice(0,1500) : '(no body)'`)); };
  const clickText = async (text, scope = 'document') => { await wait(`Array.from(${scope}.querySelectorAll('button')).some(b=>b.innerText.trim()===${JSON.stringify(text)}&&!b.disabled)`); await run(`Array.from(${scope}.querySelectorAll('button')).find(b=>b.innerText.trim()===${JSON.stringify(text)}&&!b.disabled).click()`); };
  const clickContains = async (text, scope = 'document') => { await wait(`Array.from(${scope}.querySelectorAll('button')).some(b=>b.innerText.includes(${JSON.stringify(text)})&&!b.disabled)`); await run(`Array.from(${scope}.querySelectorAll('button')).find(b=>b.innerText.includes(${JSON.stringify(text)})&&!b.disabled).click()`); };
  const clickSel = async (selector) => { await wait(`document.querySelector(${JSON.stringify(selector)})`); await run(`document.querySelector(${JSON.stringify(selector)}).click()`); };
  const out = process.env.EVIDENCE_DIR || '/data/srv/build/mcs/test-data/ui-verification';
  fs.mkdirSync(out, { recursive: true });
  const evidence = {};
  const shot = async name => { const s = await send('Page.captureScreenshot', { format: 'png' }); fs.writeFileSync(`${out}/${name}.png`, Buffer.from(s.data, 'base64')); };
  const MENU = ['首页', '控制台', '世界与数据', '快照备份', '服务配置', '整合包管理', '文件管理', '监控'];
  try {
    await send('Page.enable'); await send('Network.enable');
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false });
    await send('Network.setCookie', { name: 'auth_session', value: process.env.MCS_TEST_SESSION || '01522730ea9cdf414624c450eb429bc81583feb320466fda97407a3c7588eac6', domain: '.kczhang.x', path: '/', secure: true, httpOnly: true });
    await send('Page.navigate', { url: process.env.MCS_URL || 'https://mc.kczhang.x/' });
    await wait(`document.body.innerText.includes('新建实例')`);

    // The instance selector auto-selects the first instance; wait for the workspace.
    await wait(`document.body.innerText.includes('首页') && document.body.innerText.includes('监控')`);
    const menu = await run(`Array.from(document.querySelectorAll('button')).map(b=>b.innerText.trim().split('\\n')[0]).filter(t=>${JSON.stringify(MENU)}.includes(t))`);
    for (const label of MENU) assert(menu.includes(label), 'missing menu ' + label);
    evidence.menu = menu;

    // Home page hero + controls.
    await clickText('首页');
    await wait(`document.body.innerText.includes('检查更新')`);
    const home = await run(`document.body.innerText`);
    assert(home.includes('Minecraft') || home.includes('MC '), 'home must show a Minecraft version');
    assert(home.includes('启动'), 'home must have a start control');
    assert(home.includes('核心指标') && home.includes('启动参数'), 'home placeholder regions must exist');
    assert(!home.includes('执行沙箱') && !home.includes('工作目录挂载点') && !home.includes('HEALTH INSPECTION'), 'fabricated sidebar fields must be gone');
    evidence.home = home.slice(0, 400);

    // Check-update button returns a real answer.
    await clickText('检查更新');
    await wait(`/已是最新|发现新版本|不是整合包|检查更新失败|暂无/.test(document.body.innerText)`, 40000);
    evidence.update = (await run(`document.body.innerText`)).split('\n').filter(l => /更新|版本/.test(l)).slice(0, 4);
    await shot('home');

    // Top-right global config panel (system config, NOT instance config).
    await clickSel('button[title="查看系统/全局配置（只读）"]');
    await wait(`document.querySelector('[aria-label="系统配置管理"]') && !document.querySelector('[aria-label="系统配置管理"]').innerText.includes('正在读取')`);
    const cfgText = await run(`document.querySelector('[aria-label="系统配置管理"]').innerText`);
    assert(cfgText.includes('应用') && cfgText.includes('认证'), 'config groups missing: ' + cfgText.slice(0, 300));
    assert(!/cf-super|api[_-]?key\s*[:=]\s*[A-Za-z0-9$]/.test(cfgText), 'config panel must not leak secrets');
    assert(!cfgText.includes('/data/instances/'), 'global config must not show instance-specific paths');
    evidence.config = cfgText.slice(0, 400);
    await shot('config');
    await clickSel('[aria-label="系统配置管理"] button[title="关闭"]');

    // Task drawer (live WebSocket-driven) — opens and lists the existing background tasks.
    if (!(await run(`!!document.querySelector('button[title="收起任务面板"]')`))) await clickSel('button[title="切换任务面板"]');
    await wait(`document.body.innerText.includes('导入分析') || document.body.innerText.includes('安装部署') || document.body.innerText.includes('暂无')`);
    const drawer = await run(`document.body.innerText`);
    assert(/导入分析|安装部署|暂无任务|任务/.test(drawer));
    evidence.taskDrawerHasTasks = /导入分析|安装部署/.test(drawer);
    await shot('tasks');

    // Wizard resume: open the base wizard, advance one step, minimize, resume from the drawer.
    await clickText('新建实例');
    await wait(`document.querySelector('[data-testid="installer-wizard"]')`);
    await clickContains('官方原版', `document.querySelector('[data-testid="installer-wizard"]')`);
    await wait(`document.querySelector('[data-testid="installer-wizard"]').innerText.includes('Minecraft 1.20.4')`);
    await run(`Array.from(document.querySelectorAll('[data-testid="installer-wizard"] button')).find(b=>b.innerText.includes('Minecraft 1.20.4')).click()`);
    await pause(300);
    await clickSel('button[aria-label="最小化安装向导"]');
    await wait(`!document.querySelector('[data-testid="installer-wizard"]')`);
    await wait(`document.querySelector('[data-testid="installer-session-entry"]')`, 20000);
    evidence.sessionEntry = await run(`document.querySelector('[data-testid="installer-session-entry"]').innerText`);
    await shot('minimized-session');
    await clickSel('[data-testid="installer-session-entry"] button');
    await wait(`document.querySelector('[data-testid="installer-wizard"]')`);
    assert(await run(`document.querySelector('[data-testid="installer-wizard"]').innerText.includes('Minecraft 1.20.4')`), 'resumed wizard must keep the selection');
    evidence.resumedKeepsSelection = true;

    // Continue to confirmation and really create the vanilla server.
    await clickText('下一步：信息确认');
    await wait(`document.querySelector('[data-testid="install-confirmation"]')`);
    const instanceId = 'verify-vanilla-' + Date.now().toString(36);
    const setInput = (sel, val) => run(`(()=>{const i=document.querySelector(${JSON.stringify(sel)});Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(i,${JSON.stringify(val)});i.dispatchEvent(new Event('input',{bubbles:true}));i.dispatchEvent(new Event('change',{bubbles:true}));})()`);
    await setInput('[data-testid="instance-name-input"]', '浏览器验收原版服');
    await setInput('[data-testid="instance-id-input"]', instanceId);
    await clickSel('[data-testid="eula-checkbox"]');
    const confirmText = await run(`document.querySelector('[data-testid="install-confirmation"]').innerText`);
    assert(!/JVM|内存|端口|server-port|Xmx/.test(confirmText), 'confirmation must not collect runtime settings');
    assert(/Java/.test(confirmText), 'confirmation must state Java handling');
    await shot('base-confirmation');
    await clickText('确认安装');
    await wait(`document.body.innerText.includes('实例创建成功')`, 180000);
    evidence.baseInstall = (await run(`document.body.innerText`)).split('\n').filter(l => /实例创建成功|已返回真实实例/.test(l)).slice(0, 3);
    await shot('base-installed');
    await clickText('完成');
    await wait(`!document.querySelector('[data-testid="installer-wizard"]')`);
    // The new instance must be selectable in the workspace.
    await wait(`document.body.innerText.includes(${JSON.stringify('浏览器验收原版服')})`, 30000);
    evidence.newInstanceVisible = true;
    fs.writeFileSync(`${out}/workspace-results.json`, JSON.stringify(evidence, null, 2));
    console.log(JSON.stringify(evidence, null, 2));
  } finally { ws.close(); }
})().catch(e => { console.error(e); process.exitCode = 1; });
