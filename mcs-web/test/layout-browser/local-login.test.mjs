import test from 'node:test';
import { workspaceSnapshot } from '../workspace-snapshot.mjs';
import assert from 'node:assert/strict';
import { startHarness } from '../file-manager-browser/harness.mjs';

test('local login gates workspace requests; logout and expiration return to the form', async t => {
  const harness = await startHarness(); t.after(() => harness.close());
  const session = await harness.openSession(); t.after(() => session.close());
  const { page } = session, protectedRequests = [];
  let signedIn = false, available = false, logoutAvailable = false, logoutRequests = 0;
  const actor = { sub: 'test-id', username: 'operator' };
  await page.routeWebSocket('**/api/**', () => {});
  await page.route('**/api/**', async route => {
    const req = route.request(), path = new URL(req.url()).pathname;
    const denied = () => route.fulfill({ status: 401, json: {} });
    if (path === '/api/auth/me') return !available ? route.fulfill({ status: 503 }) : signedIn ? route.fulfill({ json: actor }) : denied();
    if (path.startsWith('/api/auth/')) {
      assert.equal(req.method(), 'POST');
      assert.equal(req.headers()['x-mcs-request'], '1');
      if (path === '/api/auth/login') {
        const { username, password } = req.postDataJSON();
        if (username !== 'operator' || password !== 'correct') return denied();
        signedIn = true;
        return route.fulfill({ json: actor });
      }
      assert.equal(path, '/api/auth/logout');
      logoutRequests++;
      if (!logoutAvailable) return route.fulfill({ status: 503 });
      signedIn = false;
      return route.fulfill({ status: 204 });
    }
    protectedRequests.push(path);
    return signedIn ? route.fulfill({ json: path === '/api/workspace/snapshot' ? workspaceSnapshot([]) : { items: [] } }) : denied();
  });
  await page.goto(new URL('/', harness.baseUrl).href);
  await page.getByRole('alert').waitFor();
  available = true;
  await page.getByRole('button', { name: '重试' }).click();
  const username = page.getByLabel('用户名'), password = page.getByLabel('密码');
  const login = page.getByRole('button', { name: '登录', exact: true });
  const logout = page.getByRole('button', { name: '退出登录' });
  await username.fill('operator'); await password.fill('incorrect'); await login.click();
  await page.getByText('用户名或密码不正确。').waitFor();
  assert.deepEqual(protectedRequests, []);
  await password.fill('correct'); await login.click(); await logout.waitFor();
  await page.reload();
  const dialog = page.getByRole('dialog', { name: '退出登录', exact: true });
  const confirm = dialog.getByRole('button', { name: '确认退出', exact: true });
  for (const dismissal of ['取消', 'Escape']) {
    await logout.click(); await dialog.waitFor();
    if (dismissal === 'Escape') await page.keyboard.press('Escape');
    else await dialog.getByRole('button', { name: '取消', exact: true }).click();
    await dialog.waitFor({ state: 'hidden' });
    assert.ok(await logout.isVisible());
    assert.equal(logoutRequests, 0);
  }
  await logout.click(); await confirm.click();
  await page.getByText('退出失败，请检查连接后重试。').waitFor();
  assert.equal(logoutRequests, 1);
  logoutAvailable = true;
  await page.getByRole('button', { name: '系统管理', exact: true }).click();
  await page.getByRole('navigation', { name: '系统管理子菜单' }).waitFor();
  await logout.click();
  await confirm.click(); await login.waitFor();
  assert.equal(logoutRequests, 2);
  assert.equal(await password.inputValue(), '');
  await page.reload(); await username.fill('operator'); await password.fill('correct'); await login.click();
  await logout.waitFor(); signedIn = false;
  // Returning to a visible tab revalidates the HTTP snapshot, even if the socket is quiet.
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await login.waitFor();
  assert.equal(await logout.count(), 0);
  assert.deepEqual(session.pageErrors, []);
});
