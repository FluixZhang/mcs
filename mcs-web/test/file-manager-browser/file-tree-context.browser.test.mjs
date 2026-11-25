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

function createExtendedResponder(options = {}) {
  let lastPreflightItems = [];
  return ({ method, subroute, body, directories, texts }) => {
    if (method === 'POST' && subroute === '/create') {
      const dest = body.path;
      const parent = dest.includes('/') ? dest.slice(0, dest.lastIndexOf('/')) : '';
      const dir = directories[parent];
      if (!dir) return { status: 404, body: { error: 'file_404', message: '父目录不存在' } };
      const kind = body.kind === 'directory' ? 'directory' : 'file';
      const entry = makeEntry(dest, kind);
      dir.entries.push(entry);
      dir.revision = `${dir.revision}-c`;
      if (kind === 'directory') {
        directories[dest] = { revision: `dir-${dest}`, entries: [] };
      } else {
        texts[dest] = { content: '', revision: entry.revision };
      }
      return { status: 200, body: { revision: entry.revision, audit_pending: false } };
    }

    if (method === 'POST' && subroute === '/move') {
      const src = body.path;
      const dest = body.destination;
      const srcParent = src.includes('/') ? src.slice(0, src.lastIndexOf('/')) : '';
      const destParent = dest.includes('/') ? dest.slice(0, dest.lastIndexOf('/')) : '';
      const srcDir = directories[srcParent];
      const destDir = directories[destParent];
      if (!srcDir || !destDir) return { status: 404, body: { error: 'file_404', message: '目录不存在' } };
      if (destDir.entries.some(e => e.path === dest)) {
        return { status: 409, body: { error: 'conflict', message: '目标路径已存在，不可覆盖' } };
      }
      const idx = srcDir.entries.findIndex(e => e.path === src);
      if (idx === -1) return { status: 404, body: { error: 'file_404', message: '源不存在' } };
      const oldEntry = srcDir.entries.splice(idx, 1)[0];
      const newEntry = makeEntry(dest, oldEntry.kind);
      destDir.entries.push(newEntry);
      if (oldEntry.kind === 'directory' && directories[src]) {
        directories[dest] = directories[src];
        delete directories[src];
      }
      if (texts[src]) {
        texts[dest] = texts[src];
        delete texts[src];
      }
      return { status: 200, body: { revision: newEntry.revision, audit_pending: false } };
    }

    if (method === 'POST' && subroute === '/transfer/preflight') {
      const destDir = body.destination || '';
      const items = (body.items || []).map(item => {
        const name = item.path.split('/').pop();
        const destination = destDir ? `${destDir}/${name}` : name;
        return {
          source: {
            path: item.path,
            kind: directories[item.path] ? 'directory' : 'file',
            size: 16,
            mtime: 1730000000,
            revision: item.expected_revision || 'rev-src',
          },
          target: null,
          destination,
          status: 'create',
        };
      });
      lastPreflightItems = items;
      return { status: 200, body: { token: 'preflight-tok-1', items } };
    }

    if (method === 'POST' && subroute === '/transfer') {
      const mode = body.mode;
      const decisionMap = new Map((body.decisions || []).map(d => [d.destination, d.resolution]));
      let completed = 0;
      let skipped = 0;
      for (const item of lastPreflightItems) {
        const resolution = decisionMap.get(item.destination);
        if (resolution === 'skip') {
          skipped++;
          continue;
        }
        const src = item.source.path;
        const dest = item.destination;
        const srcParent = src.includes('/') ? src.slice(0, src.lastIndexOf('/')) : '';
        const destParent = dest.includes('/') ? dest.slice(0, dest.lastIndexOf('/')) : '';
        if (mode === 'move' && directories[srcParent]) {
          directories[srcParent].entries = directories[srcParent].entries.filter(e => e.path !== src);
        }
        const entry = makeEntry(dest, 'file');
        const destDir = directories[destParent];
        if (destDir) {
          destDir.entries = destDir.entries.filter(e => e.path !== dest);
          destDir.entries.push(entry);
        }
        if (texts[src]) {
          texts[dest] = { ...texts[src], revision: entry.revision };
          if (mode === 'move') delete texts[src];
        }
        completed++;
      }
      return {
        status: options.requiresReload ? 202 : 200,
        body: {
          completed,
          skipped,
          failed: 0,
          requires_reload: !!options.requiresReload,
          audit_pending: false,
        },
      };
    }

    return null;
  };
}

test('deleting a populated directory warns about its contents and sends one confirmed request', async () => {
  const session = await harness.openSession({ responder: ({ method, subroute, directories }) => {
    if (method !== 'POST' || subroute !== '/delete') return null;
    directories[''].entries = directories[''].entries.filter(entry => entry.path !== 'config');
    delete directories.config;
    delete directories['config/nested'];
    return { body: { revision: '', operation_id: 'delete-config' } };
  } });
  try {
    const { page, api } = session;
    const folder = page.locator('.file-tree-row', { hasText: /^config$/ });
    await folder.click();
    await page.locator('.file-tree-row', { hasText: /^nested$/ }).waitFor();
    const showConfirmation = async () => {
      await folder.click({ button: 'right' });
      await page.getByRole('menuitem', { name: /删除/ }).click();
      const dialog = page.getByRole('dialog', { name: '删除确认' });
      await dialog.waitFor();
      assert.match(await dialog.innerText(), /所有文件和子目录也将被永久删除/);
      return dialog;
    };
    const writes = () => api.getRequests().filter(request => request.method !== 'GET');
    const dialog = await showConfirmation();
    await dialog.getByRole('button', { name: '取消' }).click();
    assert.deepEqual(writes(), []);
    await (await showConfirmation()).getByRole('button', { name: '永久删除' }).click();
    await folder.waitFor({ state: 'detached' });
    assert.deepEqual(writes(), [{ method: 'POST', subroute: '/delete', query: {},
      body: { path: 'config', expected_revision: 'rev-config', confirmed: true } }]);
  } finally {
    await session.close();
  }
});

test('menu-layout: removes top create bar and shows exact menus for file, folder, and root blank area', async () => {
  const session = await harness.openSession();
  try {
    const { page, pageErrors, consoleErrors } = session;

    assert.equal(await page.locator('.file-create-bar').count(), 0);
    assert.equal(await page.getByRole('button', { name: '+ 新建文件' }).count(), 0);
    assert.equal(await page.getByRole('button', { name: '+ 新建目录' }).count(), 0);

    // 1. File menu
    await page.locator('.file-tree-row', { hasText: 'notes.txt' }).first().click({ button: 'right' });
    const menu = page.locator('.file-context-menu');
    await menu.waitFor({ state: 'visible' });
    const fileLabels = await menu.locator('[role="menuitem"]').allInnerTexts();
    assert.ok(fileLabels.some(t => t.includes('打开')));
    assert.ok(fileLabels.some(t => t.includes('复制')));
    assert.ok(fileLabels.some(t => t.includes('剪切')));
    assert.ok(fileLabels.some(t => t.includes('重命名')));
    assert.ok(fileLabels.some(t => t.includes('删除')));
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: '下载' }).isDisabled(), true);
    await page.keyboard.press('Escape');
    await menu.waitFor({ state: 'hidden' });

    // 2. Folder menu
    await page.locator('.file-tree-row', { hasText: /^config$/ }).first().click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    for (const label of [
      '新建空白文件',
      '新建文件夹',
      '复制',
      '剪切',
      '复制到此目录下',
      '剪切到此目录下',
      '重命名',
      '删除',
      '上传',
      '下载',
    ]) {
      await menu.locator('[role="menuitem"]', { hasText: label }).first().waitFor({ state: 'visible' });
    }
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: '复制到此目录下' }).isDisabled(), true);
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: '剪切到此目录下' }).isDisabled(), true);
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: '下载' }).isDisabled(), true);
    await page.keyboard.press('Escape');
    await menu.waitFor({ state: 'hidden' });
    // Press Escape again to clear selection
    await page.keyboard.press('Escape');

    // 3. Blank / Root menu (no selection)
    await page.locator('.file-tree-blank-fill').click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: '重命名' }).count(), 0);
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: '删除' }).count(), 0);
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: '复制所选项' }).first().isDisabled(), true);
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: '剪切' }).first().isDisabled(), true);
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: '新建空白文件' }).isEnabled(), true);
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: '上传' }).isEnabled(), true);

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('readonly-clipboard: readonly source can copy, cannot cut, and Ctrl+V into collapsed readonly folder is blocked', async () => {
  const session = await harness.openSession();
  try {
    const { page, api, pageErrors, consoleErrors } = session;

    // 1. Try to copy protected readonly directory 'mods' itself -> copy item is disabled, Ctrl+C triggers error dialog
    const modsRow = page.locator('.file-tree-row', { hasText: 'mods' }).first();
    await modsRow.click({ button: 'right' });
    const menu = page.locator('.file-context-menu');
    await menu.waitFor({ state: 'visible' });
    const copyModsItem = menu.locator('[role="menuitem"]').filter({ hasText: '复制' }).filter({ hasText: 'Ctrl+C' });
    assert.equal(await copyModsItem.isDisabled(), true);
    assert.match(await copyModsItem.getAttribute('title') || '', /模组/);
    await page.keyboard.press('Control+c');
    await menu.waitFor({ state: 'hidden' });
    const dirCopyErrDialog = page.locator('dialog[open]').first();
    await dirCopyErrDialog.waitFor({ state: 'visible' });
    assert.match(await dirCopyErrDialog.innerText(), /受保护只读目录不可复制|模组/);
    await page.keyboard.press('Escape');
    await dirCopyErrDialog.waitFor({ state: 'hidden' });
    assert.equal(await page.locator('.file-tree-status-strip', { hasText: /已复制/ }).count(), 0);

    // 2. Ordinary readonly file 'server.properties': can copy, cut is disabled in menu, and Ctrl+X triggers error dialog
    const roRow = page.locator('.file-tree-row', { hasText: 'server.properties' }).first();
    await roRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: /^复制/ }).isEnabled(), true);
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: /^剪切/ }).isDisabled(), true);

    // Pressing Control+x triggers read-only error dialog
    await page.keyboard.press('Control+x');
    await menu.waitFor({ state: 'hidden' });
    const cutErrDialog = page.locator('dialog[open]').first();
    await cutErrDialog.waitFor({ state: 'visible' });
    assert.match(await cutErrDialog.innerText(), /只读|配置|不可剪切/);
    await page.keyboard.press('Escape');
    await cutErrDialog.waitFor({ state: 'hidden' });

    // Copying server.properties succeeds (ordinary readonly file is copyable)
    await roRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    await menu.locator('[role="menuitem"]', { hasText: /^复制/ }).click();
    await page.locator('.file-tree-status-strip', { hasText: /已复制 1 项/ }).waitFor({ state: 'visible' });

    // 3. Right-click collapsed readonly 'mods' directory -> '复制到此目录下' is clickable, clicking it triggers error dialog
    await modsRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    const pasteCopyItem = menu.locator('[role="menuitem"]', { hasText: '复制到此目录下' });
    assert.equal(await pasteCopyItem.isEnabled(), true);
    await pasteCopyItem.click();
    await menu.waitFor({ state: 'hidden' });
    const pasteErrDialog = page.locator('dialog[open]').first();
    await pasteErrDialog.waitFor({ state: 'visible' });
    assert.match(await pasteErrDialog.innerText(), /只读|不可粘贴|模组/);
    await page.keyboard.press('Escape');
    await pasteErrDialog.waitFor({ state: 'hidden' });

    // Also hovering modsRow and Ctrl+V triggers read-only error dialog
    await modsRow.focus();
    await modsRow.hover();
    await page.keyboard.press('Control+v');
    const pasteErrDialog2 = page.locator('dialog[open]').first();
    await pasteErrDialog2.waitFor({ state: 'visible' });
    assert.match(await pasteErrDialog2.innerText(), /只读|不可粘贴|模组/);
    await page.keyboard.press('Escape');
    await pasteErrDialog2.waitFor({ state: 'hidden' });

    assert.equal(await page.locator('.file-notice').count(), 0);
    assert.equal(api.getRequests().filter(r => r.subroute === '/transfer/preflight').length, 0);

    await page.locator('.file-tree-status-strip button', { hasText: '取消' }).click();
    assert.equal(await page.locator('.file-tree-status-strip', { hasText: /已复制/ }).count(), 0);

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('shift-cross-folder-and-transfer-modes: preserves multi-select on right-click and toggles copy/move paste items', async () => {
  const session = await harness.openSession({ responder: createExtendedResponder() });
  try {
    const { page, api, pageErrors, consoleErrors } = session;

    const dataRow = page.locator('.file-tree-row', { hasText: /^data$/ }).first();
    await dataRow.click();
    const betaRow = page.locator('.file-tree-row', { hasText: 'beta.txt' }).first();
    await betaRow.waitFor({ state: 'visible' });

    const alphaRow = page.locator('.file-tree-row', { hasText: 'alpha.txt' }).first();
    await alphaRow.click();
    await betaRow.click({ modifiers: ['Shift'] });

    // Right-click betaRow (already selected) -> preserves multi-select (2 items)
    await betaRow.click({ button: 'right' });
    const menu = page.locator('.file-context-menu');
    await menu.waitFor({ state: 'visible' });
    await menu.locator('.file-context-menu-title', { hasText: '已选中 2 项' }).waitFor({ state: 'visible' });

    await menu.locator('[role="menuitem"]', { hasText: /^剪切/ }).click();
    await page.locator('.file-tree-status-strip', { hasText: '已剪切 2 项' }).waitFor({ state: 'visible' });
    assert.equal(await page.locator('.file-tree-row.is-cut').count(), 2);

    // Right-click config: only '剪切到此目录下' is enabled; '复制到此目录下' is disabled
    const configRow = page.locator('.file-tree-row', { hasText: /^config$/ }).first();
    await configRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    assert.equal(await menu.locator('[role="menuitem"]', { hasText: '复制到此目录下' }).isDisabled(), true);
    const cutPasteItem = menu.locator('[role="menuitem"]', { hasText: '剪切到此目录下' });
    assert.equal(await cutPasteItem.isEnabled(), true);
    await cutPasteItem.click();

    const dialog = page.locator('dialog[open]').first();
    await dialog.waitFor({ state: 'visible' });
    await dialog.getByRole('button', { name: '确认移动粘贴' }).click();
    await dialog.waitFor({ state: 'hidden', timeout: 5000 });

    assert.ok(api.getRequests().some(r => r.subroute === '/transfer/preflight'));
    assert.ok(api.getRequests().some(r => r.subroute === '/transfer'));
    assert.ok(api.texts['config/alpha.txt']);
    assert.ok(api.texts['config/beta.txt']);

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('root-create-and-nonempty-rename: root allows blank file creation and non-empty directory allows in-place rename', async () => {
  const session = await harness.openSession({ responder: createExtendedResponder() });
  try {
    const { page, api, pageErrors, consoleErrors } = session;

    // 1. Root blank area -> 新建空白文件
    await page.locator('.file-tree-blank-fill').click({ button: 'right' });
    const menu = page.locator('.file-context-menu');
    await menu.waitFor({ state: 'visible' });
    await menu.locator('[role="menuitem"]', { hasText: '新建空白文件' }).click();

    const opDialog = page.locator('dialog[open]').first();
    await opDialog.waitFor({ state: 'visible' });
    await opDialog.getByLabel('名称或目标路径').fill('root-new.txt');
    await opDialog.getByRole('button', { name: '创建' }).click();
    await opDialog.waitFor({ state: 'hidden', timeout: 5000 });
    assert.ok(api.texts['root-new.txt'] !== undefined, 'Root new file should be created');

    // 2. Non-empty directory 'config' -> 重命名 in place
    const configRow = page.locator('.file-tree-row', { hasText: /^config$/ }).first();
    await configRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    await menu.locator('[role="menuitem"]', { hasText: '重命名' }).click();

    await opDialog.waitFor({ state: 'visible' });
    await opDialog.getByLabel('新名称').fill('config_renamed');
    await opDialog.getByRole('button', { name: '重命名', exact: true }).click();
    await opDialog.waitFor({ state: 'hidden', timeout: 5000 });

    assert.equal(api.directories.config, undefined);
    assert.ok(api.directories.config_renamed, 'Renamed non-empty directory should exist');

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('transfer-review-and-preview-clear: requires_review clears copy clipboard and avoids completed message, clears overwritten preview', async () => {
  const session = await harness.openSession({
    responder: createExtendedResponder({ requiresReload: true }),
  });
  try {
    const { page, pageErrors, consoleErrors } = session;

    // Open config/app.toml in preview pane first
    await page.locator('.file-tree-row', { hasText: /^config$/ }).first().click();
    const appRow = page.locator('.file-tree-row', { hasText: 'app.toml' }).first();
    await appRow.waitFor({ state: 'visible' });
    await appRow.click();
    await page.locator('.file-preview-path', { hasText: 'config/app.toml' }).waitFor({ state: 'visible' });

    // Copy notes.txt and paste into config (which returns requires_reload: true -> requires_review)
    await page.locator('.file-tree-row', { hasText: 'notes.txt' }).first().click({ button: 'right' });
    const menu = page.locator('.file-context-menu');
    await menu.waitFor({ state: 'visible' });
    await menu.locator('[role="menuitem"]', { hasText: /^复制/ }).click();

    await page.locator('.file-tree-row', { hasText: /^config$/ }).first().click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    await menu.locator('[role="menuitem"]', { hasText: '复制到此目录下' }).click();

    const dialog = page.locator('dialog[open]').filter({ has: page.locator('.file-transfer-dialog') });
    await dialog.waitFor({ state: 'visible' });
    await dialog.getByRole('button', { name: '确认复制粘贴' }).click();
    await dialog.getByRole('button', { name: '刷新目录并关闭', exact: true }).click();
    await dialog.waitFor({ state: 'hidden', timeout: 5000 });

    // Clipboard should be cleared on requires_review, notice should NOT say '传输完成'
    assert.equal(await page.locator('.file-tree-status-strip', { hasText: /已复制/ }).count(), 0);
    const noticeText = await page.locator('.file-notice').innerText();
    assert.ok(!noticeText.includes('传输完成'), `Unexpected completed notice: ${noticeText}`);
    assert.match(noticeText, /待核对/);
    assert.equal(await page.locator('.instance-files > .file-notice').count(), 0);
    assert.ok(await page.locator('.file-bottom-bar .file-notice').isVisible());

    // Preview inside destination subtree (config/app.toml) was cleared so stale state isn't kept
    assert.equal(await page.locator('.file-preview-path', { hasText: 'config/app.toml' }).count(), 0);

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('naming-experience: rename conflict preserves modal and input, overlays error dialog, directly renames after retry, and IME composition Enter does not submit', async () => {
  const session = await harness.openSession({ responder: createExtendedResponder() });
  try {
    const { page, api, pageErrors, consoleErrors } = session;

    // notes.txt exists in root; data directory exists in root
    // Right click notes.txt and choose 重命名
    const notesRow = page.locator('.file-tree-row', { hasText: 'notes.txt' }).first();
    await notesRow.click({ button: 'right' });
    const menu = page.locator('.file-context-menu');
    await menu.waitFor({ state: 'visible' });
    await menu.locator('[role="menuitem"]', { hasText: '重命名' }).click();

    // 1. Naming modal appears with current name
    const opDialog = page.getByRole('dialog', { name: '重命名' });
    await opDialog.waitFor({ state: 'visible' });
    const nameInput = opDialog.getByLabel('新名称');
    assert.equal(await nameInput.inputValue(), 'notes.txt');

    // 2. Test Chinese IME composing Enter does NOT submit
    await nameInput.fill('notes_ime.txt');
    await page.evaluate(() => {
      const input = document.querySelector('#rename-input');
      const evt = new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true });
      Object.defineProperty(evt, 'isComposing', { get: () => true });
      input.dispatchEvent(evt);
    });
    // Modal is still visible, no request was made
    await opDialog.waitFor({ state: 'visible' });
    assert.equal(api.texts['notes_ime.txt'], undefined);

    // 3. Rename to existing item 'data' -> triggers conflict
    await nameInput.fill('data');
    await opDialog.getByRole('button', { name: '重命名', exact: true }).click();

    // Error dialog overlays on top
    const errDialog = page.getByRole('dialog', { name: '操作失败' });
    await errDialog.waitFor({ state: 'visible' });
    assert.match(await errDialog.innerText(), /目标路径已存在|操作失败/);
    // Verified: no redundant bottom error notice
    assert.equal(await page.locator('.file-bottom-bar .file-error').count(), 0);

    // Close error dialog
    await page.keyboard.press('Escape');
    await errDialog.waitFor({ state: 'hidden' });

    // 4. Verify naming dialog is preserved and still has the input value 'data'
    await opDialog.waitFor({ state: 'visible' });
    assert.equal(await nameInput.inputValue(), 'data');

    // 5. Directly modify input to new unique name 'notes_renamed.txt' and submit
    await nameInput.fill('notes_renamed.txt');
    await page.keyboard.press('Enter');
    await opDialog.waitFor({ state: 'hidden', timeout: 5000 });

    // Renamed successfully!
    assert.equal(api.texts['notes.txt'], undefined);
    assert.ok(api.texts['notes_renamed.txt'] !== undefined, 'Renamed file should exist in texts');

    assert.deepEqual(pageErrors, []);
    const relevantConsoleErrors = consoleErrors.filter(e => !e.includes('409'));
    assert.deepEqual(relevantConsoleErrors, []);
  } finally {
    await session.close();
  }
});
