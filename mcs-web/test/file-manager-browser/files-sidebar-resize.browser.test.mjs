import test from 'node:test';
import assert from 'node:assert/strict';
import { startHarness } from './harness.mjs';

let harness;
test.before(async () => { harness = await startHarness(); });
test.after(async () => { await harness?.close(); });

const handle = page => page.getByRole('separator', { name: '调整文件浏览器宽度' });
async function expectWidth(page, expected) {
  await page.waitForFunction(width => {
    const sidebar = document.querySelector('.file-sidebar');
    const separator = document.querySelector('.file-sidebar-resizer');
    return Math.abs(sidebar.getBoundingClientRect().width - width) < 1
      && Number(separator.getAttribute('aria-valuenow')) === width;
  }, expected);
}
async function startDrag(page) {
  const box = await handle(page).boundingBox();
  const point = { x: box.x + box.width / 2, y: box.y + 80 };
  await page.mouse.move(point.x, point.y);
  await page.mouse.down();
  return point;
}
async function expectStopped(page) {
  await page.waitForFunction(() => !document.querySelector('.file-workspace').classList.contains('is-resizing'));
}
function noErrors(session) {
  assert.deepEqual(session.pageErrors, []);
  assert.deepEqual(session.consoleErrors, []);
}

test('files sidebar: captured mouse drag, min/max bounds, release outside handle and reset', async () => {
  const session = await harness.openSession();
  try {
    const { page } = session;
    await expectWidth(page, 420);
    const point = await startDrag(page);
    await page.mouse.move(point.x + 140, point.y, { steps: 5 });
    await expectWidth(page, 560);
    await page.mouse.move(1250, point.y);
    await expectWidth(page, 600);
    await page.mouse.move(0, point.y);
    await expectWidth(page, 240);
    await page.mouse.up();
    await expectStopped(page);
    await page.mouse.move(900, point.y);
    await expectWidth(page, 240);
    await handle(page).dblclick();
    await expectWidth(page, 420);
    // Resizing also applies to the search sidebar, without resetting its width.
    await handle(page).press('ArrowRight');
    await page.getByRole('button', { name: '搜索', exact: true }).click();
    await expectWidth(page, 430);
    noErrors(session);
  } finally { await session.close(); }
});

test('files sidebar: focusable separator, keyboard increments, accessible values and container bounds', async () => {
  const session = await harness.openSession();
  try {
    const { page } = session;
    const separator = handle(page);
    const sidebarId = await separator.getAttribute('aria-controls');
    assert.equal(await page.locator('.file-sidebar').getAttribute('id'), sidebarId);
    assert.equal(await separator.getAttribute('aria-orientation'), 'vertical');
    // Tab from the preceding sidebar control reaches the separator.
    await separator.focus();
    await page.keyboard.press('Shift+Tab');
    await page.keyboard.press('Tab');
    assert.equal(await separator.evaluate(el => el === document.activeElement), true);
    await page.keyboard.press('ArrowRight');
    await expectWidth(page, 430);
    await page.keyboard.press('Shift+ArrowRight');
    await expectWidth(page, 480);
    await page.keyboard.press('ArrowLeft');
    await expectWidth(page, 470);
    await page.keyboard.press('Home');
    await expectWidth(page, 240);
    await page.keyboard.press('ArrowLeft');
    await expectWidth(page, 240);
    await page.keyboard.press('End');
    await expectWidth(page, 600);
    await page.keyboard.press('ArrowRight');
    await expectWidth(page, 600);
    // The available workspace, not just the viewport, limits the sidebar.
    await page.locator('.instance-files').evaluate(el => { el.style.width = '704px'; });
    await expectWidth(page, 372); // 700 inner pixels - 320 preview - 8 handle
    assert.equal(await separator.getAttribute('aria-valuemax'), '372');
    assert.ok((await page.locator('.file-preview').boundingBox()).width >= 320);
    await page.locator('.instance-files').evaluate(el => { el.style.width = '504px'; });
    await expectWidth(page, 172);
    assert.equal(await separator.getAttribute('aria-valuemin'), '172');
    assert.equal(await separator.getAttribute('aria-valuemax'), '172');
    await page.locator('.instance-files').evaluate(el => { el.style.width = ''; });
    await expectWidth(page, 600);
    await separator.press('Enter');
    await expectWidth(page, 420);
    noErrors(session);
  } finally { await session.close(); }
});

test('files sidebar: mobile remains single pane and restores desktop width, including resize during drag', async () => {
  const session = await harness.openSession();
  try {
    const { page } = session;
    const point = await startDrag(page);
    await page.mouse.move(point.x + 150, point.y);
    await expectWidth(page, 570);
    await page.setViewportSize({ width: 390, height: 844 });
    await expectStopped(page);
    await page.mouse.up();
    assert.equal(await handle(page).count(), 0);
    assert.equal(await page.locator('.file-sidebar-resizer').getAttribute('tabindex'), '-1');
    const workspace = await page.locator('.file-workspace').boundingBox();
    assert.equal((await page.locator('.file-sidebar').boundingBox()).width, workspace.width);
    assert.equal(await page.locator('.file-preview').isVisible(), false);
    await page.locator('.file-tree-row', { hasText: 'notes.txt' }).click();
    await page.locator('.file-preview-path', { hasText: 'notes.txt' }).waitFor();
    assert.equal(await page.locator('.file-sidebar').isVisible(), false);
    assert.equal((await page.locator('.file-preview').boundingBox()).width, workspace.width);
    await page.getByRole('button', { name: '返回文件列表', exact: true }).click();
    assert.equal(await page.locator('.file-sidebar').isVisible(), true);
    assert.equal(await page.locator('.instance-files').evaluate(el => el.scrollWidth <= el.clientWidth), true);
    await page.setViewportSize({ width: 1280, height: 800 });
    await expectWidth(page, 570);
    assert.equal(await handle(page).getAttribute('tabindex'), '0');
    noErrors(session);
  } finally { await session.close(); }
});

test('files sidebar: touch drag, pointer cancellation, lost capture, Escape and window blur clean up', async () => {
  const session = await harness.openSession();
  try {
    const { page, context } = session;
    const cdp = await context.newCDPSession(page);
    const box = await handle(page).boundingBox();
    const touch = { x: box.x + 4, y: box.y + 80 };
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [touch] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ ...touch, x: touch.x + 100 }] });
    await expectWidth(page, 520);
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchCancel', touchPoints: [] });
    await expectStopped(page);
    await expectWidth(page, 520);
    await cdp.detach();
    let point = await startDrag(page);
    await page.mouse.move(point.x + 70, point.y);
    await expectWidth(page, 590);
    await page.keyboard.press('Escape');
    await expectStopped(page);
    await page.mouse.up();
    await expectWidth(page, 520);
    // Remember the real mouse pointer ID, then simulate browser capture loss.
    await handle(page).evaluate(el => el.addEventListener('pointerdown', event => {
      el.dataset.pointerId = String(event.pointerId);
    }, { once: true }));
    point = await startDrag(page);
    await page.mouse.move(point.x + 20, point.y);
    await expectWidth(page, 540);
    await handle(page).evaluate(el => el.releasePointerCapture(Number(el.dataset.pointerId)));
    await page.mouse.move(point.x + 21, point.y);
    await expectStopped(page);
    await page.mouse.up();
    await expectWidth(page, 540);
    await startDrag(page);
    await page.evaluate(() => window.dispatchEvent(new Event('blur')));
    await expectStopped(page);
    await page.mouse.up();
    await expectWidth(page, 540);
    noErrors(session);
  } finally { await session.close(); }
});
