import test from 'node:test';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';

test('home displays player latency and degrades gracefully for old metrics or unavailable avatars', async t => {
  const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_PATH || 'playwright');
  const vite = await createServer({ root: fileURLToPath(new URL('../../', import.meta.url)), logLevel: 'error', server: { host: '127.0.0.1', port: 0 } });
  await vite.listen(); t.after(() => vite.close());
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_EXECUTABLE_PATH }); t.after(() => browser.close());
  const page = await browser.newPage(); page.setDefaultTimeout(6000);
  const base = '/api/instances/fixture';
  const uuid = '01234567-89ab-cdef-0123-456789abcdef';
  const missing = '12345678-89ab-cdef-0123-456789abcdef';
  await page.clock.install();
  const requests = [];
  let stale = false, avatarRecovered = false;
  const telemetry = { online_players: 9, players_truncated: true, players: [
    { name: 'Alex', uuid, latency_ms: 0 }, { name: 'Steve', uuid: missing, latency_ms: 25 },
    { name: 'Legacy' }, { name: 'Offline', uuid: '../invalid', latency_ms: null },
  ] };
  await page.routeWebSocket('**/api/**', () => {});
  await page.route('**/api/**', async route => {
    const path = new URL(route.request().url()).pathname;
    if (path === '/api/workspace/snapshot') return route.fulfill({ json: workspaceSnapshot([{ metadata: { id: 'fixture', name: 'Fixture', state: 'running', loader: 'fabric' } }]) });
    if (path === `${base}/metrics`) return route.fulfill({ json: { telemetry, bridge: { stale, connected: !stale } } });
    if (path.endsWith('/avatar')) {
      requests.push(path);
      if (path !== `${base}/players/${uuid}/avatar` && !avatarRecovered) return route.fulfill({ status: 404 });
      return route.fulfill({ contentType: 'image/png', body: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+X2WQAAAAASUVORK5CYII=', 'base64') });
    }
    return route.fulfill({ json: { items: [], running: 0, blocked: 0, cleanup_pending: 0 } });
  });
  await page.route('**/api/auth/me', route => route.fulfill({json:{sub:'fixture',username:'operator'}}));
  await page.goto(`http://127.0.0.1:${vite.httpServer.address().port}`);
  await page.getByText('在线 9 人').waitFor();
  await page.getByText('（列表已截断）').waitFor();
  const list = page.getByRole('list', { name: '在线玩家' });
  const row = name => list.getByRole('listitem').filter({ has: page.getByText(name, { exact: true }) });
  await row('Alex').getByText('0 ms').waitFor();
  await page.waitForFunction(src => document.querySelector(`img[src="${src}"]`)?.naturalWidth > 0, `${base}/players/${uuid}/avatar`);
  await row('Steve').getByText('S', { exact: true }).waitFor();
  await row('Steve').getByText('25 ms').waitFor();
  for (const name of ['Legacy', 'Offline']) {
    await row(name).getByText(name[0], { exact: true }).waitFor();
    await row(name).getByText('延迟未知').waitFor();
  }
  assert.deepEqual(new Set(requests), new Set([`${base}/players/${uuid}/avatar`, `${base}/players/${missing}/avatar`]));
  // The next poll reorders the same identities and loses the aggregate count.
  // This must not remount a failed avatar or turn unknown into zero.
  delete telemetry.online_players;
  telemetry.players.reverse();
  stale = true; avatarRecovered = true;
  await page.clock.fastForward(4 * 60_000);
  await page.getByText('在线人数未知').waitFor();
  await page.getByText(/以下指标和玩家名单为上次采样/).waitFor();
  assert.match(await list.getByRole('listitem').first().textContent(), /Offline/);
  await row('Steve').getByText('S', { exact: true }).waitFor();
  const retryPath = `${base}/players/${missing}/avatar`;
  assert.equal(requests.filter(p => p === retryPath).length, 1);
  stale = false;
  await page.clock.fastForward(61_000);
  await page.waitForFunction(src => document.querySelector(`img[src="${src}"]`)?.naturalWidth > 0, retryPath);
  assert.equal(requests.filter(p => p === retryPath).length, 2);
  await page.getByText(/以下指标和玩家名单为上次采样/).waitFor({ state: 'hidden' });
  telemetry.players = []; telemetry.players_truncated = false;
  await page.reload(); await page.getByText('（玩家名单暂不可用）').waitFor();
  await page.getByText('在线人数未知').waitFor();
  assert.equal(await page.getByText('暂无在线玩家').count(), 0);
  telemetry.online_players = 0;
  await page.reload(); await page.getByText('暂无在线玩家').waitFor();
});
