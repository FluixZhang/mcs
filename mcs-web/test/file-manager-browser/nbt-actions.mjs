import assert from 'node:assert/strict';

// The same NBT surface can live inline or inside the native map chunk dialog.
// Use its focused row and accessible actions, not implementation-specific icon buttons.
export const nodeRow = (scope, label) => scope.getByRole('treeitem', { name: label, exact: true });
export const actionItem = (scope, label) => scope.getByRole('menuitem', { name: label, exact: true });
export async function openNodeMenu(scope, label, key) {
  const row = nodeRow(scope, label);
  if (key) { await row.focus(); await row.press(key); }
  else await row.click({ button: 'right' });
  const menu = scope.getByRole('menu');
  await menu.waitFor();
  return menu;
}
export async function chooseNodeAction(scope, label, action, key) {
  await actionItem(await openNodeMenu(scope, label, key), action).click();
}
export async function checkReadOnly(scope, label) {
  const row = nodeRow(scope, label), menu = scope.getByRole('menu');
  // Context menus may remain discoverable for explaining the read-only state;
  // none of the three entry points may expose an enabled mutation.
  for (const open of [() => row.click({ button: 'right' }), () => row.press('Shift+F10'),
    () => scope.getByRole('button', { name: '节点操作' }).click()]) {
    await open(); await menu.waitFor();
    for (const action of ['编辑值','重命名','删除','替换类型','在前面插入','在后面插入','添加子节点','剪切','粘贴']) {
      assert.ok(await actionItem(menu, action).isDisabled(), `read-only action enabled: ${action}`);
    }
    await menu.press('Escape'); await menu.waitFor({ state: 'hidden' });
    assert.equal(await scope.getByRole('dialog').count(), 0);
  }
}

// Read the native confirmation dialog separately from either the draft dialog
// or its enclosing map dialog. Entering this stage must not submit anything.
export async function reviewNbt(page, writes, { highRisk } = {}) {
  const review = page.getByRole('dialog', { name: '确认 NBT 操作', exact: true });
  await review.waitFor();
  assert.equal(writes.length, 0, 'opening the review must not send a PUT');
  if (highRisk !== undefined) {
    assert.equal((await review.innerText()).includes('高危操作'), highRisk, 'warning must reflect the edit scope');
  }
  return review;
}
export async function confirmNbt(page, writes, opts) {
  const review = await reviewNbt(page, writes, opts);
  await review.getByRole('button', { name: '确认执行', exact: true }).click();
}
