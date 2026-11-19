import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from './harness.mjs';
import { makeEntry } from './mock-files-api.mjs';

let harness;

test.before(async () => {
  harness = await startHarness();
});

test.after(async () => {
  await harness?.close();
});

test('fixture: Vite renders real FileManager with isolated scripted API and saves text edits', async () => {
  const session = await harness.openSession();
  try {
    const { page, api, pageErrors, consoleErrors } = session;

    await page.locator('.file-tree-row', { hasText: 'notes.txt' }).click();
    await page.locator('.file-preview-path', { hasText: 'notes.txt' }).waitFor({ state: 'visible' });

    await page.getByRole('button', { name: '编辑' }).click();
    await page.locator('.file-text-area textarea').fill('Root editable notes\nupdated from browser fixture\n');
    await page.getByRole('button', { name: '保存' }).click();
    await page.locator('.file-notice', { hasText: '已保存' }).waitFor({ state: 'visible' });
    assert.equal(await page.locator('.instance-files > .file-notice').count(), 0);
    assert.ok(await page.locator('.file-bottom-bar .file-notice').isVisible());

    const putReq = api.getRequests().find((r) => r.method === 'PUT' && r.subroute === '/text');
    assert.ok(putReq, 'Expected PUT /text request');
    assert.equal(putReq.body.path, 'notes.txt');
    assert.equal(putReq.body.content, 'Root editable notes\nupdated from browser fixture\n');
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('readonly: protects five root entries and running serverState while preserving read and download', async () => {
  const session = await harness.openSession();
  try {
    const { page, pageErrors, consoleErrors } = session;

    for (const protectedName of ['.mcs', 'libraries', 'mods', 'world', 'server.properties']) {
      const row = page.locator('.file-tree-row', { hasText: protectedName }).first();
      await row.waitFor({ state: 'visible' });
      await row.locator('.file-tree-ro-tag', { hasText: '只读' }).waitFor({ state: 'visible' });
    }

    await page.locator('.file-tree-row', { hasText: 'server.properties' }).click();
    await page.locator('.file-preview-heading .file-tree-ro-tag', { hasText: '只读' }).waitFor({ state: 'visible' });
    await page.locator('.file-readonly-reason').waitFor({ state: 'visible' });
    assert.equal(await page.getByRole('button', { name: '编辑' }).count(), 0);
    assert.equal(await page.getByRole('button', { name: '删除' }).count(), 0);
    assert.equal(await page.getByRole('button', { name: '重命名' }).count(), 0);
    assert.equal(await page.getByRole('button', { name: '移动' }).count(), 0);
    assert.equal(await page.getByRole('button', { name: '下载' }).isEnabled(), true);

    await page.locator('.file-tree-row', { hasText: 'world' }).first().click();
    await page.locator('.file-tree-row', { hasText: 'notes.txt' }).first().click();
    await page.locator('.file-preview-path', { hasText: 'world/notes.txt' }).waitFor({ state: 'visible' });
    assert.equal(await page.getByRole('button', { name: '编辑' }).count(), 0);
    assert.equal(await page.getByRole('button', { name: '下载' }).isEnabled(), true);

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }

  const running = await harness.openSession({ serverState: 'RUNNING' });
  try {
    const { page, pageErrors, consoleErrors } = running;
    await page.locator('.file-hint', { hasText: '实例运行中或状态未就绪，仅可浏览和下载' }).waitFor({ state: 'visible' });
    assert.equal(await page.getByRole('button', { name: '+ 新建文件' }).count(), 0);

    await page.locator('.file-tree-row', { hasText: 'notes.txt' }).click();
    await running.page.locator('.file-preview-path', { hasText: 'notes.txt' }).waitFor({ state: 'visible' });
    assert.equal(await page.getByRole('button', { name: '编辑' }).count(), 0);
    assert.equal(await page.getByRole('button', { name: '删除' }).count(), 0);
    assert.equal(await page.getByRole('button', { name: '下载' }).isEnabled(), true);

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await running.close();
  }
});

test('context-menu: right-click works normally and inside fullscreen modal, respecting readonly', async () => {
  const session = await harness.openSession();
  try {
    const { page, pageErrors, consoleErrors } = session;

    // 1. Standard right-click on writable file
    const notesRow = page.locator('.file-tree-row', { hasText: 'notes.txt' }).first();
    await notesRow.click({ button: 'right' });

    const menu = page.locator('.file-context-menu[role="menu"]');
    await menu.waitFor({ state: 'visible' });
    for (const label of ['打开', '复制', '剪切', '重命名', '删除']) {
      const btn = menu.getByRole('menuitem', { name: new RegExp(`^${label}`) });
      await btn.waitFor({ state: 'visible' });
      assert.equal(await btn.isEnabled(), true, `${label} should be enabled on writable file`);
    }
    await page.keyboard.press('Escape');
    await menu.waitFor({ state: 'hidden' });

    // 2. Standard right-click on readonly file
    const roRow = page.locator('.file-tree-row', { hasText: 'server.properties' }).first();
    await roRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    await menu.locator('.file-context-menu-ro').waitFor({ state: 'visible' });
    for (const label of ['剪切', '重命名', '删除']) {
      const btn = menu.getByRole('menuitem', { name: new RegExp(`^${label}`) });
      assert.equal(await btn.isDisabled(), true, `${label} must be disabled on readonly file`);
    }
    assert.equal(await menu.getByRole('menuitem', { name: /^复制/ }).isEnabled(), true);
    await page.keyboard.press('Escape');
    await menu.waitFor({ state: 'hidden' });

    // 3. Fullscreen modal right-click: menu must portal into dialog[open] top-layer and respond to click
    await page.getByRole('button', { name: '展开为全屏窗口' }).click();
    const fsDialog = page.locator('dialog[open]').first();
    await fsDialog.waitFor({ state: 'visible' });

    const fsNotesRow = fsDialog.locator('.file-tree-row', { hasText: 'notes.txt' }).first();
    await fsNotesRow.click({ button: 'right' });

    const fsMenu = fsDialog.locator('.file-context-menu[role="menu"]');
    await fsMenu.waitFor({ state: 'visible' });
    const box = await fsMenu.boundingBox();
    assert.ok(box && box.width > 100 && box.height > 80, 'Fullscreen context menu must have visible bounding box inside dialog');

    await fsMenu.getByRole('menuitem', { name: /^复制/ }).click();
    await fsMenu.waitFor({ state: 'hidden' });
    await fsDialog.locator('.file-tree-status-strip', { hasText: /已复制 1 项/ }).waitFor({ state: 'visible' });

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('shift-cut: Shift+Click range select, cut, and paste sends mode=move and moves entries', async () => {
  let moved = false;
  const session = await harness.openSession({
    responder: ({ method, subroute, query, body, directories }) => {
      if (method === 'GET' && subroute === '') {
        const dirPath = query.path || '';
        if (moved && dirPath === 'data') {
          return {
            body: {
              path: 'data',
              revision: 'dir-data-after',
              entries: [makeEntry('data/existing.txt', 'file', { size: 19 })],
              incomplete: false,
              capabilities: { browse: true, create: true, delete: true, move: true },
              reason: '',
            },
          };
        }
        if (moved && dirPath === 'config') {
          return {
            body: {
              path: 'config',
              revision: 'dir-config-after',
              entries: [
                ...directories.config.entries,
                makeEntry('config/alpha.txt', 'file', { size: 14 }),
                makeEntry('config/beta.txt', 'file', { size: 13 }),
              ],
              incomplete: false,
              capabilities: { browse: true, create: true, delete: true, move: true },
              reason: '',
            },
          };
        }
      }
      if (method === 'POST' && subroute === '/transfer/preflight') {
        return {
          body: {
            token: 'preflight-move-1',
            items: body.items.map((item) => {
              const name = item.path.split('/').pop();
              return {
                source: { path: item.path, kind: 'file', size: 14, mtime: 1730000000, revision: item.expected_revision },
                target: null,
                destination: `${body.destination}/${name}`,
                status: 'create',
              };
            }),
          },
        };
      }
      if (method === 'POST' && subroute === '/transfer') {
        moved = true;
        return {
          body: { completed: 2, skipped: 0, failed: 0, requires_reload: false, audit_pending: false },
        };
      }
      return null;
    },
  });

  try {
    const { page, api, pageErrors, consoleErrors } = session;

    await page.locator('.file-tree-row', { hasText: /^data$/ }).click();
    const alphaRow = page.locator('.file-tree-row', { hasText: 'alpha.txt' }).first();
    const betaRow = page.locator('.file-tree-row', { hasText: 'beta.txt' }).first();
    await alphaRow.waitFor({ state: 'visible' });

    await alphaRow.click();
    await betaRow.click({ modifiers: ['Shift'] });
    await page.locator('.file-tree-status-strip', { hasText: '已选中 2 项' }).waitFor({ state: 'visible' });

    await betaRow.click({ button: 'right' });
    const menu = page.locator('.file-context-menu[role="menu"]');
    await menu.waitFor({ state: 'visible' });
    await menu.getByRole('menuitem', { name: /^剪切 \(2 项\)/ }).click();

    await page.locator('.file-tree-status-strip', { hasText: /已剪切 2 项/ }).waitFor({ state: 'visible' });
    await alphaRow.and(page.locator('.is-cut')).waitFor({ state: 'visible' });
    await betaRow.and(page.locator('.is-cut')).waitFor({ state: 'visible' });
    assert.equal(await page.locator('.file-tree-clip-tag').count(), 0);

    const configRow = page.locator('.file-tree-row', { hasText: /^config$/ }).first();
    await configRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    await menu.getByRole('menuitem', { name: '剪切到此目录下' }).click();

    const dialog = page.locator('dialog[open]').filter({ has: page.locator('.file-transfer-dialog') });
    await dialog.waitFor({ state: 'visible' });
    await dialog.getByRole('button', { name: '确认移动粘贴' }).click();
    await dialog.waitFor({ state: 'hidden' });

    const preflightReq = api.getRequests().find((r) => r.subroute === '/transfer/preflight');
    assert.ok(preflightReq, 'Expected POST /transfer/preflight');
    assert.equal(preflightReq.body.mode, 'move');
    assert.equal(preflightReq.body.destination, 'config');
    assert.deepEqual(
      preflightReq.body.items.map((i) => i.path),
      ['data/alpha.txt', 'data/beta.txt'],
    );

    const transferReq = api.getRequests().find((r) => r.subroute === '/transfer');
    assert.ok(transferReq, 'Expected POST /transfer');
    assert.equal(transferReq.body.mode, 'move');
    assert.equal(transferReq.body.destination, 'config');
    assert.equal(transferReq.body.token, 'preflight-move-1');
    assert.equal(transferReq.body.confirmed, true);

    // FileManager auto-expands destination directory (`config`) after transfer
    await page.locator('.file-tree-row', { hasText: 'alpha.txt' }).waitFor({ state: 'visible' });
    await page.locator('.file-tree-row', { hasText: 'beta.txt' }).waitFor({ state: 'visible' });
    assert.equal(await configRow.getAttribute('aria-expanded'), 'true');

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('paste-conflict: enforces skip/overwrite decisions, skip_only guard, and overwrite count notice', async () => {
  const session = await harness.openSession({
    responder: ({ method, subroute }) => {
      if (method === 'POST' && subroute === '/transfer/preflight') {
        return {
          body: {
            token: 'preflight-conflict-1',
            items: [
              {
                source: { path: 'data/alpha.txt', kind: 'file', size: 14, mtime: 1730000200, revision: 'rev-data/alpha.txt' },
                target: null,
                destination: 'config/nested/alpha.txt',
                status: 'create',
              },
              {
                source: { path: 'data/merge-dir', kind: 'directory', size: 0, mtime: 1730000200, revision: 'rev-data/merge-dir' },
                target: { path: 'config/nested/merge-dir', kind: 'directory', size: 0, mtime: 1730000100, revision: 'rev-config/nested/merge-dir' },
                destination: 'config/nested/merge-dir',
                status: 'merge',
              },
              {
                source: { path: 'data/existing.txt', kind: 'file', size: 19, mtime: 1730000200, revision: 'rev-data/existing.txt' },
                target: { path: 'config/nested/existing.txt', kind: 'file', size: 19, mtime: 1730000100, revision: 'rev-config/nested/existing.txt' },
                destination: 'config/nested/existing.txt',
                status: 'conflict',
                reason: '目标文件已存在，请选择跳过或覆盖',
              },
              {
                source: { path: 'server.properties', kind: 'file', size: 42, mtime: 1730000000, revision: 'rev-server.properties' },
                target: null,
                destination: 'config/nested/server.properties',
                status: 'skip_only',
                reason: '受保护只读路径不可复制到此处',
              },
            ],
          },
        };
      }
      if (method === 'POST' && subroute === '/transfer') {
        return {
          body: { completed: 2, skipped: 1, failed: 0, requires_reload: false, audit_pending: false },
        };
      }
      return null;
    },
  });

  try {
    const { page, api, pageErrors, consoleErrors } = session;

    await page.locator('.file-tree-row', { hasText: /^data$/ }).click();
    const alphaRow = page.locator('.file-tree-row', { hasText: 'alpha.txt' }).first();
    const existingRow = page.locator('.file-tree-row', { hasText: 'existing.txt' }).first();
    const serverPropsRow = page.locator('.file-tree-row', { hasText: 'server.properties' }).first();
    await alphaRow.waitFor({ state: 'visible' });

    await alphaRow.click();
    await existingRow.click({ modifiers: ['Control'] });
    await serverPropsRow.click({ modifiers: ['Control'] });
    await existingRow.click({ button: 'right' });

    const menu = page.locator('.file-context-menu[role="menu"]');
    await menu.waitFor({ state: 'visible' });
    await menu.getByRole('menuitem', { name: /^复制 \(3 项\)/ }).click();

    await page.locator('.file-tree-row', { hasText: /^config$/ }).click();
    const nestedRow = page.locator('.file-tree-row', { hasText: /^nested$/ }).first();
    await nestedRow.waitFor({ state: 'visible' });
    await nestedRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    await menu.getByRole('menuitem', { name: '复制到此目录下' }).click();

    const dialog = page.locator('dialog[open]').filter({ has: page.locator('.file-transfer-dialog') });
    await dialog.waitFor({ state: 'visible' });

    assert.equal(
      api.getRequests().filter((r) => r.subroute === '/transfer').length,
      0,
      'POST /transfer must not fire automatically before user conflict decisions',
    );

    const submitBtn = dialog.getByRole('button', { name: '确认复制粘贴' });
    assert.equal(await submitBtn.isDisabled(), true, 'Submit must remain disabled while conflict is undecided');
    await dialog.locator('.file-transfer-stat', { hasText: '递归合并目录 1 项' }).waitFor({ state: 'visible' });

    // skip_only item must forbid overwrite
    const skipOnlyGroup = dialog.getByRole('group', { name: 'config/nested/server.properties 操作' });
    assert.equal(await skipOnlyGroup.getByRole('button', { name: '覆盖' }).isDisabled(), true);

    // Choose skip (cancel copy) first on existing.txt
    const conflictGroup = dialog.getByRole('group', { name: 'config/nested/existing.txt 操作' });
    await conflictGroup.getByRole('button', { name: '取消复制' }).click();
    assert.equal(await submitBtn.isEnabled(), true);
    await submitBtn.click();
    await dialog.waitFor({ state: 'hidden' });

    const skipTransfer = api.getRequests().filter((r) => r.subroute === '/transfer').at(-1);
    assert.equal(skipTransfer.body.token, 'preflight-conflict-1');
    assert.equal(skipTransfer.body.confirmed, true);
    assert.deepEqual(skipTransfer.body.decisions, [
      { destination: 'config/nested/existing.txt', resolution: 'skip' },
      { destination: 'config/nested/server.properties', resolution: 'skip' },
    ]);

    // Redo copy after first completed transfer cleared the clipboard
    await page.locator('.file-tree-row', { hasText: /^data$/ }).click();
    await alphaRow.click();
    await existingRow.click({ modifiers: ['Control'] });
    await serverPropsRow.click({ modifiers: ['Control'] });
    await existingRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    await menu.getByRole('menuitem', { name: /^复制 \(3 项\)/ }).click();

    // Paste again into config/nested
    await page.locator('.file-tree-row', { hasText: /^config$/ }).click();
    await nestedRow.waitFor({ state: 'visible' });
    await nestedRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    await menu.getByRole('menuitem', { name: '复制到此目录下' }).click();
    await dialog.waitFor({ state: 'visible' });

    // Only displays count notice when overwrite items exist (overwriteCount > 0), no checkbox needed
    assert.equal(await dialog.locator('.file-transfer-overwrite-warning').count(), 0);
    await conflictGroup.getByRole('button', { name: '覆盖' }).click();
    const overwriteWarning = dialog.locator('.file-transfer-overwrite-warning');
    await overwriteWarning.waitFor({ state: 'visible' });
    assert.match(await overwriteWarning.textContent(), /有 1 个文件将被覆盖/);

    assert.equal(await dialog.locator('input[type="checkbox"]').count(), 0, 'No overwrite checkbox should exist');
    assert.equal(await submitBtn.isEnabled(), true);
    await submitBtn.click();
    await dialog.waitFor({ state: 'hidden' });

    const overwriteTransfer = api.getRequests().filter((r) => r.subroute === '/transfer').at(-1);
    assert.equal(overwriteTransfer.body.confirmed, true);
    assert.deepEqual(overwriteTransfer.body.decisions, [
      { destination: 'config/nested/existing.txt', resolution: 'overwrite' },
      { destination: 'config/nested/server.properties', resolution: 'skip' },
    ]);

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('search-include: empty query + include lists directories/files, and content search respects include_logs', async () => {
  const session = await harness.openSession({
    responder: ({ method, subroute, body }) => {
      if (method !== 'POST' || subroute !== '/search') return null;
      if (!body.query && body.include === 'config/**, *.json') {
        return {
          body: {
            hits: [
              { path: 'config', kind: 'directory' },
              { path: 'config/nested', kind: 'directory' },
              { path: 'config/nested/deep.toml', kind: 'file' },
              { path: 'root.json', kind: 'file' },
            ],
            scanned: 12,
            partial: false,
            stop_reason: '',
          },
        };
      }
      if (body.query === 'needle') {
        const hits = [
          { path: 'config/nested/deep.toml', kind: 'file', line: 2, snippet: 'needle = "deep"' },
        ];
        if (body.include_logs) {
          hits.push({ path: 'logs/latest.log', kind: 'file', line: 1, snippet: '[INFO] Needle in latest log' });
        }
        return { body: { hits, scanned: 12, partial: false, stop_reason: '' } };
      }
      return { body: { hits: [], scanned: 0, partial: false, stop_reason: '' } };
    },
  });

  try {
    const { page, api, pageErrors, consoleErrors } = session;

    await page.getByRole('button', { name: '搜索' }).click();
    assert.equal(await page.locator('.file-hint', { hasText: '搜索范围：整个实例' }).count(), 0);
    await page.getByRole('button', { name: /路径筛选 \(include\)/ }).click();
    await page.locator('input[aria-label="路径筛选 include"]').fill('config/**, *.json');

    const submitBtn = page.locator('.file-search-submit');
    assert.equal(await submitBtn.isEnabled(), true, 'Empty query + non-empty include must enable search submit');
    await submitBtn.click();

    const firstSearch = api.getRequests().filter((r) => r.subroute === '/search').at(-1);
    assert.deepEqual(firstSearch.body, {
      query: '',
      mode: 'content',
      include: 'config/**, *.json',
      include_logs: false,
    });

    const nestedHit = page.locator('.search-hit-entry', { hasText: 'config/nested' }).first();
    await nestedHit.waitFor({ state: 'visible' });
    await page.locator('.search-hit-entry', { hasText: 'root.json' }).waitFor({ state: 'visible' });

    // Clicking directory result navigates explorer to config/nested without calling GET /text
    await nestedHit.click();
    await page.locator('.file-tree-row', { hasText: 'deep.toml' }).waitFor({ state: 'visible' });
    assert.equal(
      api.getRequests().filter((r) => r.subroute === '/text' && r.query.path === 'config/nested').length,
      0,
    );

    // Content search with non-empty query + include + include_logs toggle
    await page.getByRole('button', { name: '搜索' }).click();
    await page.locator('input[aria-label="搜索文件内容"]').fill('needle');
    await page.locator('input[aria-label="路径筛选 include"]').fill('config/**/*.toml, *.log');
    await submitBtn.click();

    await page.locator('.search-hit-entry', { hasText: 'config/nested/deep.toml' }).waitFor({ state: 'visible' });
    assert.equal(await page.locator('.search-hit-entry', { hasText: 'logs/latest.log' }).count(), 0);

    await page.locator('.file-search-checkbox input[type="checkbox"]').check();
    await submitBtn.click();
    await page.locator('.search-hit-entry', { hasText: 'logs/latest.log' }).waitFor({ state: 'visible' });

    const lastSearch = api.getRequests().filter((r) => r.subroute === '/search').at(-1);
    assert.deepEqual(lastSearch.body, {
      query: 'needle',
      mode: 'content',
      include: 'config/**/*.toml, *.log',
      include_logs: true,
    });

    // Clicking a content hit opens the file in text viewer
    await page.locator('.search-hit-entry', { hasText: 'logs/latest.log' }).click();
    await page.locator('.file-preview-path', { hasText: 'logs/latest.log' }).waitFor({ state: 'visible' });

    // Clicking content hit with line > 1 (deep.toml line 2) does NOT display "搜索行号仅供参考"
    await page.locator('.file-sidebar-tab', { hasText: '搜索' }).click();
    await page.locator('.search-hit-entry', { hasText: 'config/nested/deep.toml' }).click();
    await page.locator('.file-preview-path', { hasText: 'config/nested/deep.toml' }).waitFor({ state: 'visible' });
    assert.equal(await page.locator('.file-notice', { hasText: '搜索行号仅供参考' }).count(), 0);
    assert.equal(await page.locator('.instance-files > .file-notice').count(), 0);

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});
