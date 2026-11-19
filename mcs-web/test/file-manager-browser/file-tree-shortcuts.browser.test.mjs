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
      return { status: 200, body: { token: 'preflight-tok-shortcuts', items } };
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
        const entry = makeEntry(dest, item.source.kind);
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
        status: 200,
        body: {
          completed,
          skipped,
          failed: 0,
          requires_reload: false,
          audit_pending: false,
        },
      };
    }

    return null;
  };
}

test('event-cancellation: right-click cancels native contextmenu via preventDefault and stopPropagation', async () => {
  const session = await harness.openSession();
  try {
    const { page, pageErrors, consoleErrors } = session;

    // Test native event dispatch on row: verify defaultPrevented is true and propagation is stopped
    const eventResult = await page.evaluate(() => {
      let docBubbled = false;
      const handler = () => { docBubbled = true; };
      document.addEventListener('contextmenu', handler, false);
      const row = document.querySelector('.file-tree-row[data-path="notes.txt"]') || document.querySelector('.file-tree-row');
      const evt = new MouseEvent('contextmenu', { bubbles: true, cancelable: true });
      const notCancelled = row.dispatchEvent(evt);
      document.removeEventListener('contextmenu', handler, false);
      return {
        cancelled: !notCancelled,
        defaultPrevented: evt.defaultPrevented,
        docBubbled,
      };
    });

    assert.equal(eventResult.cancelled, true, 'contextmenu event should be cancelled (dispatchEvent returns false)');
    assert.equal(eventResult.defaultPrevented, true, 'contextmenu event default should be prevented');
    assert.equal(eventResult.docBubbled, false, 'contextmenu event should not bubble to document due to stopPropagation');

    // Also verify Playwright right-click opens the custom menu
    const row = page.locator('.file-tree-row', { hasText: 'notes.txt' }).first();
    await row.click({ button: 'right' });

    const menu = page.locator('.file-context-menu');
    await menu.waitFor({ state: 'visible' });

    await page.keyboard.press('Escape');
    await menu.waitFor({ state: 'hidden' });

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('menu-tag-removed: context menu items remove 『只读/不可用』 badge and preserve disabled + tooltip title', async () => {
  const session = await harness.openSession();
  try {
    const { page, pageErrors, consoleErrors } = session;

    // 1. Read-only root file: server.properties
    const roRow = page.locator('.file-tree-row', { hasText: 'server.properties' }).first();
    await roRow.click({ button: 'right' });
    const menu = page.locator('.file-context-menu');
    await menu.waitFor({ state: 'visible' });

    // Verify right-side 『只读/不可用』 tag element is completely removed
    assert.equal(await menu.locator('.file-context-menu-disabled-tag').count(), 0);
    const itemTexts = await menu.locator('[role="menuitem"]').allInnerTexts();
    for (const text of itemTexts) {
      assert.ok(!text.includes('只读/不可用'), `Unexpected '只读/不可用' tag found in menu item: ${text}`);
    }

    // Verify disabled items (e.g. cut, rename, delete) have disabled=true and tooltip title
    const cutItem = menu.locator('[role="menuitem"]', { hasText: /^剪切/ });
    assert.equal(await cutItem.isDisabled(), true);
    const cutTitle = await cutItem.getAttribute('title');
    assert.ok(cutTitle && cutTitle.length > 0, 'Disabled item should have tooltip title');
    assert.match(cutTitle, /只读|修改|配置/);

    // Verify shortcut is still displayed
    const cutShortcut = await cutItem.locator('.file-context-menu-shortcut').innerText();
    assert.equal(cutShortcut, 'Ctrl+X');

    await page.keyboard.press('Escape');
    await menu.waitFor({ state: 'hidden' });
    // Focus tree and press Escape to clear selection so blank/root menu is evaluated with no selection
    await page.locator('.file-tree-pane-inner').focus();
    await page.keyboard.press('Escape');

    // 2. Blank area / root menu
    await page.locator('.file-tree-blank-fill').click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });

    assert.equal(await menu.locator('.file-context-menu-disabled-tag').count(), 0);
    const copyItem = menu.locator('[role="menuitem"]', { hasText: '复制所选项' }).first();
    assert.equal(await copyItem.isDisabled(), true);
    const copyTitle = await copyItem.getAttribute('title');
    assert.ok(copyTitle && copyTitle.includes('根目录不可复制'));

    await page.keyboard.press('Escape');
    await menu.waitFor({ state: 'hidden' });

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('open-text-ctrl-c: opening a text file does not steal focus, Ctrl+C copies file directly', async () => {
  const session = await harness.openSession();
  try {
    const { page, pageErrors, consoleErrors } = session;

    // Click notes.txt in file tree
    const notesRow = page.locator('.file-tree-row', { hasText: 'notes.txt' }).first();
    await notesRow.click();

    // Wait for text editor to render
    await page.locator('.file-editor').waitFor({ state: 'visible' });

    // Verify textarea did NOT steal focus; active element remains the file tree row
    const activeInfo = await page.evaluate(() => {
      const el = document.activeElement;
      return {
        tagName: el?.tagName,
        className: el?.className,
      };
    });
    assert.notEqual(activeInfo.tagName, 'TEXTAREA', 'Textarea should not steal focus on text open');
    assert.ok(activeInfo.className.includes('file-tree-row'), 'Active element should remain the file tree row');

    // Press Control+c to copy the file
    await page.keyboard.press('Control+c');

    // Status strip should show "已复制 1 项"
    const statusStrip = page.locator('.file-tree-status-strip', { hasText: /已复制 1 项/ });
    await statusStrip.waitFor({ state: 'visible' });

    // Cancel clipboard
    await page.locator('.file-tree-status-strip button', { hasText: '取消' }).click();
    assert.equal(await page.locator('.file-tree-status-strip', { hasText: /已复制/ }).count(), 0);

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('cut-and-paste-shortcuts: Ctrl+X cuts file and Ctrl+V on target folder triggers paste', async () => {
  const session = await harness.openSession({ responder: createExtendedResponder() });
  try {
    const { page, pageErrors, consoleErrors } = session;

    // Focus and click notes.txt
    const notesRow = page.locator('.file-tree-row', { hasText: 'notes.txt' }).first();
    await notesRow.click();

    // Press Control+x to cut
    await page.keyboard.press('Control+x');

    // Verify cut state
    await page.locator('.file-tree-status-strip', { hasText: /已剪切 1 项/ }).waitFor({ state: 'visible' });
    assert.equal(await page.locator('.file-tree-row.is-cut').count(), 1);

    // Focus config directory row and hover over it -> Ctrl+V triggers paste into config
    const configRow = page.locator('.file-tree-row', { hasText: /^config$/ }).first();
    await configRow.hover();

    // Press Control+v to trigger paste into config
    await page.keyboard.press('Control+v');

    // Transfer confirm dialog should appear
    const dialog = page.locator('dialog[open]').first();
    await dialog.waitFor({ state: 'visible' });
    assert.ok((await dialog.innerText()).includes('config'));
    await dialog.getByRole('button', { name: '取消' }).click();
    await dialog.waitFor({ state: 'hidden' });

    // Test: focus stays on config directory row, but mouse moves to blank area -> Ctrl+V targets root!
    // Since notes.txt was in root, pasting into root is an in-place move -> in-place error dialog appears!
    await configRow.focus();
    await page.locator('.file-tree-blank-fill').hover();
    await page.keyboard.press('Control+v');
    const inplaceErrDialog = page.locator('dialog[open]').first();
    await inplaceErrDialog.waitFor({ state: 'visible' });
    assert.match(await inplaceErrDialog.innerText(), /原地/);
    await page.keyboard.press('Escape');
    await inplaceErrDialog.waitFor({ state: 'hidden' });
    // Cancel clipboard
    await page.locator('.file-tree-status-strip button', { hasText: '取消' }).click();

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('context-menu-shortcuts: handles Ctrl+C/X/V during open menu and after menu closes', async () => {
  const session = await harness.openSession({ responder: createExtendedResponder() });
  try {
    const { page, pageErrors, consoleErrors } = session;

    // 1. Ctrl+C while context menu is open
    const notesRow = page.locator('.file-tree-row', { hasText: 'notes.txt' }).first();
    await notesRow.click({ button: 'right' });
    const menu = page.locator('.file-context-menu');
    await menu.waitFor({ state: 'visible' });

    await page.keyboard.press('Control+c');
    await menu.waitFor({ state: 'hidden' });
    await page.locator('.file-tree-status-strip', { hasText: /已复制 1 项/ }).waitFor({ state: 'visible' });

    // Cancel clipboard
    await page.locator('.file-tree-status-strip button', { hasText: '取消' }).click();

    // 2. Ctrl+X on readonly file while context menu is open -> feedback notice
    const roRow = page.locator('.file-tree-row', { hasText: 'server.properties' }).first();
    await roRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });

    await page.keyboard.press('Control+x');
    await menu.waitFor({ state: 'hidden' });
    const roErrDialog = page.locator('dialog[open]').first();
    await roErrDialog.waitFor({ state: 'visible' });
    assert.match(await roErrDialog.innerText(), /服务配置|只读|不可剪切/);
    await page.keyboard.press('Escape');
    await roErrDialog.waitFor({ state: 'hidden' });

    // Feedback notice is shown at the tree bottom status strip without top/global notices
    await page.locator('.file-tree-status-strip', { hasText: /服务配置|只读|不可剪切/ }).waitFor({ state: 'visible' });
    assert.equal(await page.locator('.file-notice').count(), 0);

    // 3. Ctrl+C after context menu closes via Escape
    await notesRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    await page.keyboard.press('Escape');
    await menu.waitFor({ state: 'hidden' });

    // Row retained focus, now press Control+c
    await page.keyboard.press('Control+c');
    await page.locator('.file-tree-status-strip', { hasText: /已复制 1 项/ }).waitFor({ state: 'visible' });

    // 4. Ctrl+V while context menu is open on folder config
    const configRow = page.locator('.file-tree-row', { hasText: /^config$/ }).first();
    await configRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });

    await page.keyboard.press('Control+v');
    await menu.waitFor({ state: 'hidden' });

    const dialog = page.locator('dialog[open]').first();
    await dialog.waitFor({ state: 'visible' });
    await dialog.getByRole('button', { name: '取消' }).click();
    await dialog.waitFor({ state: 'hidden' });
    // 5. Ctrl+V after clicking/hovering blank area: should paste into root, NOT previous focusedPath (config)
    // Currently clipboard has notes.txt from root. Pasting into root triggers in-place copy error dialog!
    const blankFill = page.locator('.file-tree-blank-fill');
    await blankFill.hover();
    await blankFill.click();
    await page.keyboard.press('Control+v');

    const rootErrDialog = page.locator('dialog[open]').first();
    await rootErrDialog.waitFor({ state: 'visible' });
    const errText = await rootErrDialog.innerText();
    assert.ok(!errText.includes('config/notes.txt'), `Expected root target, but found config: ${errText}`);
    assert.match(errText, /原地复制/);
    await page.keyboard.press('Escape');
    await rootErrDialog.waitFor({ state: 'hidden' });

    // 6. External click outside context menu (clicking editor textarea) must NOT steal focus back
    await notesRow.click();
    const editorArea = page.locator('.file-editor textarea');
    await editorArea.waitFor({ state: 'visible' });

    await notesRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    await editorArea.click();
    await menu.waitFor({ state: 'hidden' });
    const activeTagName = await page.evaluate(() => document.activeElement?.tagName);
    assert.equal(activeTagName, 'TEXTAREA', 'External click into editor should keep editor focus');

    // Clean up clipboard
    await page.locator('.file-tree-status-strip button', { hasText: '取消' }).click();

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('native-editing-and-inputs: retains native textarea editing, search input, and clipboard without tree hijacking', async () => {
  const session = await harness.openSession();
  try {
    const { page, pageErrors, consoleErrors } = session;

    // Open notes.txt in TextEditor
    await page.locator('.file-tree-row', { hasText: 'notes.txt' }).first().click();
    await page.locator('.file-editor').waitFor({ state: 'visible' });

    // Click into TextEditor textarea
    const textarea = page.locator('.file-editor textarea');
    await textarea.click();

    // Verify textarea is focused
    const isTextareaFocused = await page.evaluate(() => document.activeElement?.tagName === 'TEXTAREA');
    assert.equal(isTextareaFocused, true, 'Textarea should be focused after click');

    // Press Control+c in textarea -> should NOT trigger file tree copy
    await page.keyboard.press('Control+c');
    assert.equal(await page.locator('.file-tree-status-strip', { hasText: /已复制/ }).count(), 0);

    // Press Control+f inside TextEditor -> opens editor search
    await page.keyboard.press('Control+f');
    const findInput = page.locator('.file-editor-find-input');
    await findInput.waitFor({ state: 'visible' });

    // Verify findInput is focused
    const isFindFocused = await page.evaluate(() => document.activeElement?.className.includes('file-editor-find-input'));
    assert.equal(isFindFocused, true, 'Find input should be focused on Ctrl+F');

    // Type text into find input, press Ctrl+a, verify input text selected without tree all-select
    await page.keyboard.type('hello');
    await page.keyboard.press('Control+a');
    const selectedInputText = await page.evaluate(() => {
      const el = document.activeElement;
      return el.value.slice(el.selectionStart, el.selectionEnd);
    });
    assert.equal(selectedInputText, 'hello');

    // Verify tree multi-select was NOT triggered
    assert.equal(await page.locator('.file-tree-row.is-multi-selected').count(), 0);

    // Escape closes search toolbar
    await page.keyboard.press('Escape');
    await findInput.waitFor({ state: 'hidden' });

    // Test top search bar native behavior
    await page.getByRole('button', { name: '搜索' }).click();
    const topSearch = page.locator('.file-search-input');
    await topSearch.waitFor({ state: 'visible' });
    await topSearch.click();
    await topSearch.fill('keyword');
    await page.keyboard.press('Control+a');

    // Verify tree items are not selected
    assert.equal(await page.locator('.file-tree-row.is-multi-selected').count(), 0);

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});

test('root-selection-clipboard-regression: root/blank focus preserves selection, Ctrl+C/X copies/cuts selected, Ctrl+V targets root (destination: ""), no inline/top notice, and no whole-root copy when unselected', async () => {
  const session = await harness.openSession({ responder: createExtendedResponder() });
  try {
    const { page, api, pageErrors, consoleErrors } = session;

    // 1. Select root-level file notes.txt
    const notesRow = page.locator('.file-tree-row', { hasText: 'notes.txt' }).first();
    await notesRow.click();
    assert.ok((await notesRow.getAttribute('class'))?.includes('is-selected'), 'notes.txt should be selected');

    // 2. Click blank area, verify selection is NOT cleared
    const blankFill = page.locator('.file-tree-blank-fill');
    await blankFill.click();
    assert.ok((await notesRow.getAttribute('class'))?.includes('is-selected'), 'Clicking blank area must not clear selection');

    // 3. Ctrl+C on blank/root copies the selected item
    await page.keyboard.press('Control+c');
    const statusStrip = page.locator('.file-tree-status-strip', { hasText: /已复制 1 项/ });
    await statusStrip.waitFor({ state: 'visible' });
    assert.equal(await page.locator('.file-tree-clip-tag').count(), 0, 'No inline copy tag should be displayed');
    assert.equal(await page.locator('.file-notice').count(), 0, 'No top notice should be displayed');

    // 4. Ctrl+V on blank/root triggers in-place copy error dialog for root-level file
    await page.keyboard.press('Control+v');
    const inplaceErrDialog = page.locator('dialog[open]').first();
    await inplaceErrDialog.waitFor({ state: 'visible' });
    assert.match(await inplaceErrDialog.innerText(), /原地复制/);
    await page.keyboard.press('Escape');
    await inplaceErrDialog.waitFor({ state: 'hidden' });

    // Cancel clipboard
    await page.locator('.file-tree-status-strip button', { hasText: '取消' }).click();

    // Now copy a nested file (data/beta.txt) and paste into root
    const dataRow = page.locator('.file-tree-row', { hasText: /^data$/ }).first();
    await dataRow.click();
    const betaRow = page.locator('.file-tree-row', { hasText: 'beta.txt' }).first();
    await betaRow.waitFor({ state: 'visible' });
    await betaRow.click();
    await page.keyboard.press('Control+c');
    await page.locator('.file-tree-status-strip', { hasText: /已复制 1 项/ }).waitFor({ state: 'visible' });

    // Hover blank area and press Ctrl+V -> cross-directory paste targeting root (destination: "")
    await blankFill.hover();
    await page.keyboard.press('Control+v');
    const dialog = page.locator('dialog[open]').first();
    await dialog.waitFor({ state: 'visible' });
    const dialogText = await dialog.innerText();
    assert.ok(dialogText.includes('实例根目录') || dialogText.includes('/'), 'Destination should be root');
    const confirmBtn = dialog.getByRole('button', { name: /确认.*粘贴/ });
    await confirmBtn.click();
    await dialog.waitFor({ state: 'hidden' });

    const preflightReq = api.getRequests().find(r => r.subroute === '/transfer/preflight' && r.body.destination === '');
    assert.ok(preflightReq, 'Transfer preflight request should be sent targeting root');
    assert.equal(preflightReq.body.destination, '', 'Root destination must be empty string ""');
    assert.equal(preflightReq.body.mode, 'copy');

    // 5. Transfer completed: state is cleared automatically ("传输后清空状态")!
    assert.equal(await page.locator('.file-tree-status-strip', { hasText: /已复制/ }).count(), 0, 'Clipboard state must be cleared after transfer');

    // 6. Right-click blank area with selection shows 『剪切所选项』 and cuts without tag/top notice
    await notesRow.click();
    await blankFill.click({ button: 'right' });
    const menu = page.locator('.file-context-menu[role="menu"]');
    await menu.waitFor({ state: 'visible' });

    const copySelected = menu.locator('[role="menuitem"]', { hasText: '复制所选项' }).first();
    assert.equal(await copySelected.isEnabled(), true, 'Copy selected items should be enabled on root menu');
    const cutSelected = menu.locator('[role="menuitem"]', { hasText: '剪切所选项' }).first();
    assert.equal(await cutSelected.isEnabled(), true, 'Cut selected items should be enabled on root menu');

    await cutSelected.click();
    await menu.waitFor({ state: 'hidden' });
    await page.locator('.file-tree-status-strip', { hasText: /已剪切 1 项/ }).waitFor({ state: 'visible' });
    assert.ok((await notesRow.getAttribute('class'))?.includes('is-cut'), 'Row should have cut style');
    assert.equal(await page.locator('.file-tree-clip-tag').count(), 0, 'No inline cut tag should be displayed');
    assert.equal(await page.locator('.file-notice').count(), 0, 'No top notice should be displayed');

    // Cancel clipboard
    await page.locator('.file-tree-status-strip button', { hasText: '取消' }).click();

    // 7. No selection: press Escape to clear selection, then press Ctrl+C on root -> no whole-root copy
    // 7. No selection: focus tree and press Escape to clear selection, then press Ctrl+C on root -> no whole-root copy
    const rootRow = page.locator('.file-tree-row', { hasText: '实例根目录' }).first();
    await rootRow.focus();
    await page.keyboard.press('Escape');

    await page.keyboard.press('Control+c');
    assert.equal(await page.locator('.file-tree-status-strip', { hasText: /已复制/ }).count(), 0, 'Whole root must not be copied');
    const unselectedErrDialog = page.locator('dialog[open]').first();
    await unselectedErrDialog.waitFor({ state: 'visible' });
    assert.match(await unselectedErrDialog.innerText(), /未选中文件或目录，根目录不可复制/);
    await page.keyboard.press('Escape');
    await unselectedErrDialog.waitFor({ state: 'hidden' });
    assert.equal(await page.locator('.file-notice').count(), 0, 'No top notice for unselected root copy');

    // Right-click root row without selection: copy and cut disabled
    await rootRow.click({ button: 'right' });
    await menu.waitFor({ state: 'visible' });
    const copyItemNoSel = menu.locator('[role="menuitem"]', { hasText: '复制所选项' }).first();
    assert.equal(await copyItemNoSel.isDisabled(), true, 'Copy should be disabled with no selection');
    const cutItemNoSel = menu.locator('[role="menuitem"]', { hasText: '剪切' }).first();
    assert.equal(await cutItemNoSel.isDisabled(), true, 'Cut root should be disabled');
    await page.keyboard.press('Escape');
    await menu.waitFor({ state: 'hidden' });

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  } finally {
    await session.close();
  }
});
