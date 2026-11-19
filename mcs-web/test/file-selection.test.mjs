import test from 'node:test';
import assert from 'node:assert/strict';
import {
  canCopyEntries,
  canCutEntries,
  canPasteIntoDirectory,
  computeRangeSelection,
  dedupeTopLevelEntries,
  describeClipboard,
  directoryReadOnlyReason,
  entryReadOnlyReason,
  pathAffectedByChange,
  remapPathAfterRename,
  resolveTargetDirectoryPath,
  resolveTargetDirectoryFromElement,
  togglePathSelection,
} from '../src/components/workspace/files/fileSelection.ts';

function makeEntry(overrides = {}) {
  return {
    path: 'config/a.toml',
    name: 'a.toml',
    kind: 'file',
    revision: 'rev-1',
    capabilities: {
      browse: false,
      read: true,
      editable: true,
      create: false,
      delete: true,
      move: true,
      download: true,
    },
    ...overrides,
  };
}

function makeDirEntry(path, overrides = {}) {
  return makeEntry({
    path,
    name: path.split('/').pop() || '',
    kind: 'directory',
    capabilities: {
      browse: true,
      create: true,
      delete: true,
      move: true,
    },
    ...overrides,
  });
}

test('computeRangeSelection handles forward and backward Shift selection', () => {
  const visible = ['a.txt', 'dir', 'dir/1.txt', 'dir/2.txt', 'z.txt'];
  assert.deepEqual(
    computeRangeSelection(visible, 'dir', 'dir/2.txt'),
    ['dir', 'dir/1.txt', 'dir/2.txt'],
  );
  assert.deepEqual(
    computeRangeSelection(visible, 'z.txt', 'dir'),
    ['dir', 'dir/1.txt', 'dir/2.txt', 'z.txt'],
  );
  assert.deepEqual(computeRangeSelection(visible, 'missing', 'z.txt'), ['z.txt']);
});

test('togglePathSelection toggles items cleanly', () => {
  assert.deepEqual(togglePathSelection(['a.txt'], 'b.txt'), ['a.txt', 'b.txt']);
  assert.deepEqual(togglePathSelection(['a.txt', 'b.txt'], 'a.txt'), ['b.txt']);
});

test('dedupeTopLevelEntries keeps top-level folders when Shift range spans children', () => {
  const dir = makeDirEntry('config');
  const child = makeEntry({ path: 'config/a.toml', name: 'a.toml' });
  const nestedDir = makeDirEntry('config/sub');
  const grandchild = makeEntry({ path: 'config/sub/b.toml', name: 'b.toml' });
  const sibling = makeEntry({ path: 'readme.txt', name: 'readme.txt' });

  const deduped = dedupeTopLevelEntries([dir, child, nestedDir, grandchild, sibling]);
  assert.deepEqual(
    deduped.map(e => e.path),
    ['config', 'readme.txt'],
  );
});

test('canCopyEntries allows readonly sources, dedupes nested children, and blocks restricted or missing revision', () => {
  const readonlyMod = makeEntry({
    path: 'mods/sodium.jar',
    name: 'sodium.jar',
    readonly_reason: '模组文件由模组管理维护',
    capabilities: { read: false, editable: false, delete: false, move: false, download: true },
  });
  const configDir = makeDirEntry('config');
  const configChild = makeEntry({ path: 'config/c.yml', name: 'c.yml' });

  const ok = canCopyEntries([readonlyMod, configDir, configChild]);
  assert.equal(ok.allowed, true);
  assert.deepEqual(
    ok.normalized.map(e => e.path),
    ['mods/sodium.jar', 'config'],
  );

  const restricted = makeEntry({ path: '.secret', name: '.secret', kind: 'restricted', revision: '' });
  assert.equal(canCopyEntries([restricted]).allowed, false);

  const noRevision = makeEntry({ path: 'broken.txt', name: 'broken.txt', revision: '' });
  assert.equal(canCopyEntries([noRevision]).allowed, false);

  const root = makeDirEntry('');
  assert.equal(canCopyEntries([root]).allowed, false);

  const readonlyModsDir = makeDirEntry('mods', {
    readonly_reason: '模组文件由模组管理维护',
    capabilities: { browse: true, create: false, delete: false, move: false },
  });
  const blockedDirCopy = canCopyEntries([readonlyModsDir]);
  assert.equal(blockedDirCopy.allowed, false);
  assert.match(blockedDirCopy.reason || '', /模组/);
});

test('canCutEntries blocks readonly sources and non-writable server state', () => {
  const writableFile = makeEntry({ path: 'notes.txt', name: 'notes.txt' });
  assert.equal(canCutEntries([writableFile], true).allowed, true);
  assert.equal(canCutEntries([writableFile], false).allowed, false);

  const readonlyFile = makeEntry({
    path: 'server.properties',
    name: 'server.properties',
    readonly_reason: '服务配置需要专用校验；请到服务配置页面修改。',
    capabilities: { read: true, editable: false, delete: false, move: false, download: true },
  });
  const cutReadonly = canCutEntries([readonlyFile], true);
  assert.equal(cutReadonly.allowed, false);
  assert.match(cutReadonly.reason || '', /服务配置/);
});

test('canPasteIntoDirectory blocks collapsed readonly subdirectories, in-place paste, and non-writable state', () => {
  const clipboard = {
    mode: 'copy',
    entries: [makeEntry({ path: 'notes.txt', name: 'notes.txt' })],
  };
  const modsEntry = makeDirEntry('mods', {
    readonly_reason: '模组文件由模组管理维护',
    capabilities: { browse: true, create: false, delete: false, move: false },
  });

  // Collapsed mods folder: dir is undefined, dirEntry is present from parent listing
  const collapsedModsPaste = canPasteIntoDirectory(clipboard, undefined, modsEntry, 'mods', true);
  assert.equal(collapsedModsPaste.allowed, false);
  assert.match(collapsedModsPaste.reason || '', /模组管理/);

  // Unloaded unknown non-root directory fails closed
  const unknownPaste = canPasteIntoDirectory(clipboard, undefined, undefined, 'unloaded', true);
  assert.equal(unknownPaste.allowed, false);

  // Loaded writable root directory
  const rootDir = {
    path: '',
    revision: 'root-rev',
    entries: [],
    incomplete: false,
    capabilities: { browse: true, create: true },
  };

  // Cross-directory paste succeeds
  const crossClipboard = {
    mode: 'copy',
    entries: [makeEntry({ path: 'config/notes.txt', name: 'notes.txt' })],
  };
  assert.equal(canPasteIntoDirectory(crossClipboard, rootDir, undefined, '', true).allowed, true);
  assert.equal(canPasteIntoDirectory(crossClipboard, rootDir, undefined, '', false).allowed, false);

  // In-place paste into same parent directory is rejected
  const inplaceCopy = canPasteIntoDirectory(clipboard, rootDir, undefined, '', true);
  assert.equal(inplaceCopy.allowed, false);
  assert.match(inplaceCopy.reason || '', /原地复制/);

  const moveClipboard = {
    mode: 'move',
    entries: [makeEntry({ path: 'notes.txt', name: 'notes.txt' })],
  };
  const inplaceMove = canPasteIntoDirectory(moveClipboard, rootDir, undefined, '', true);
  assert.equal(inplaceMove.allowed, false);
  assert.match(inplaceMove.reason || '', /原地剪切/);
});

test('resolveTargetDirectoryPath, entryReadOnlyReason, directoryReadOnlyReason, describeClipboard, and rename remapping work as expected', () => {
  const dir = makeDirEntry('config');
  const file = makeEntry({ path: 'config/server.toml', name: 'server.toml' });
  assert.equal(resolveTargetDirectoryPath(dir, ''), 'config');
  assert.equal(resolveTargetDirectoryPath(file, ''), 'config');
  assert.equal(resolveTargetDirectoryPath(undefined, 'logs'), 'logs');

  assert.match(entryReadOnlyReason(file, false) || '', /运行中/);
  assert.equal(directoryReadOnlyReason(null, dir, 'config', true), null);

  assert.equal(
    describeClipboard({ mode: 'copy', entries: [file] }),
    '已复制 1 项（server.toml）',
  );
  assert.equal(
    describeClipboard({ mode: 'move', entries: [file, dir] }),
    '已剪切 2 项',
  );

  assert.equal(pathAffectedByChange('config/sub/a.toml', 'config'), true);
  assert.equal(pathAffectedByChange('config2/a.toml', 'config'), false);
  assert.equal(remapPathAfterRename('config/sub', 'config', 'config_old'), 'config_old/sub');
  assert.equal(remapPathAfterRename('logs', 'config', 'config_old'), null);
});

test('resolveTargetDirectoryFromElement resolves real DOM boundaries according to folder hover rules', () => {
  function createMockElement({ classList = [], dataset = {}, parent = null } = {}) {
    const el = {
      dataset: { ...dataset },
      getAttribute(name) {
        if (name.startsWith('data-')) {
          const camel = name.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase());
          return this.dataset[camel] ?? null;
        }
        return null;
      },
      closest(selector) {
        let matches = false;
        if (selector.startsWith('.')) {
          matches = classList.includes(selector.slice(1));
        } else if (selector.startsWith('[data-') && selector.endsWith(']')) {
          matches = this.getAttribute(selector.slice(1, -1)) !== null;
        }
        if (matches) return this;
        return parent ? parent.closest(selector) : null;
      },
    };
    return el;
  }

  // 1. Root elements: root bar, root file, root blank fill
  const rootBar = createMockElement({ classList: ['file-tree-root-bar'], dataset: { targetDir: '' } });
  const rootBtn = createMockElement({
    classList: ['file-tree-row'],
    dataset: { path: '', kind: 'directory', targetDir: '' },
    parent: rootBar,
  });
  assert.equal(resolveTargetDirectoryFromElement(rootBtn), '', 'Root row button resolves to root');

  const rootFileBtn = createMockElement({
    classList: ['file-tree-row'],
    dataset: { path: 'notes.txt', kind: 'file', targetDir: '' },
  });
  const rootFileSpan = createMockElement({
    classList: ['file-tree-name'],
    parent: rootFileBtn,
  });
  assert.equal(resolveTargetDirectoryFromElement(rootFileBtn), '', 'Root file row resolves to root');
  assert.equal(resolveTargetDirectoryFromElement(rootFileSpan), '', 'Child span in root file row resolves to root');

  const blankFill = createMockElement({
    classList: ['file-tree-blank-fill'],
    dataset: { targetDir: '' },
  });
  assert.equal(resolveTargetDirectoryFromElement(blankFill), '', 'True root blank fill resolves to root');

  // 2. Directory row: resolves to the directory itself ("目录行指向对应目录")
  const configFolderBtn = createMockElement({
    classList: ['file-tree-row'],
    dataset: { path: 'config', kind: 'directory', targetDir: 'config' },
  });
  assert.equal(resolveTargetDirectoryFromElement(configFolderBtn), 'config', 'Folder row resolves to directory path');

  // 3. Child file row inside expanded directory: resolves to parent directory ("展开目录里的子文件行也属于该文件夹下的区域，Ctrl+V 应落到该文件所在目录，而不是一律到根")
  const configSubtree = createMockElement({
    classList: ['file-tree-group', 'file-tree-subtree'],
    dataset: { subtreeDir: 'config', targetDir: 'config' },
  });
  const configChildFileBtn = createMockElement({
    classList: ['file-tree-row'],
    dataset: { path: 'config/server.json', kind: 'file', targetDir: 'config' },
    parent: configSubtree,
  });
  const configChildFileSpan = createMockElement({
    classList: ['file-tree-name'],
    parent: configChildFileBtn,
  });
  assert.equal(resolveTargetDirectoryFromElement(configChildFileBtn), 'config', 'Child file row resolves to parent directory');
  assert.equal(resolveTargetDirectoryFromElement(configChildFileSpan), 'config', 'Child file span resolves to parent directory');

  // 4. Nested subfolder row inside directory: resolves to the subfolder ("子目录行落到子目录")
  const nestedFolderBtn = createMockElement({
    classList: ['file-tree-row'],
    dataset: { path: 'config/nested', kind: 'directory', targetDir: 'config/nested' },
    parent: configSubtree,
  });
  assert.equal(resolveTargetDirectoryFromElement(nestedFolderBtn), 'config/nested', 'Nested folder row resolves to nested subfolder path');

  // Deeply nested child file
  const nestedSubtree = createMockElement({
    classList: ['file-tree-group', 'file-tree-subtree'],
    dataset: { subtreeDir: 'config/nested', targetDir: 'config/nested' },
    parent: configSubtree,
  });
  const deepChildFileBtn = createMockElement({
    classList: ['file-tree-row'],
    dataset: { path: 'config/nested/item.txt', kind: 'file', targetDir: 'config/nested' },
    parent: nestedSubtree,
  });
  assert.equal(resolveTargetDirectoryFromElement(deepChildFileBtn), 'config/nested', 'Deep child file resolves to its parent folder');

  // 5. Empty directory placeholder inside expanded directory ("空目录占位")
  const emptyDirPlaceholder = createMockElement({
    classList: ['file-tree-status', 'file-tree-empty-dir'],
    dataset: { subtreeDir: 'config', targetDir: 'config' },
    parent: configSubtree,
  });
  assert.equal(resolveTargetDirectoryFromElement(emptyDirPlaceholder), 'config', 'Empty directory placeholder resolves to folder');

  // 6. Subtree blank element at the end of expanded folder ("子树空白")
  const subtreeBlank = createMockElement({
    classList: ['file-tree-subtree-blank'],
    dataset: { subtreeDir: 'config', targetDir: 'config' },
    parent: configSubtree,
  });
  assert.equal(resolveTargetDirectoryFromElement(subtreeBlank), 'config', 'Subtree blank resolves to folder');

  // 7. Subtree container itself (e.g. indentation zone outside row button)
  assert.equal(resolveTargetDirectoryFromElement(configSubtree), 'config', 'Subtree list container resolves to folder');

  // 8. Context menu element does not hijack tree target
  const contextMenuEl = createMockElement({
    classList: ['file-context-menu'],
  });
  assert.equal(resolveTargetDirectoryFromElement(contextMenuEl), '', 'Context menu element returns root fallback');

  // 9. Null, undefined, empty object
  assert.equal(resolveTargetDirectoryFromElement(null), '', 'Null element resolves to root');
  assert.equal(resolveTargetDirectoryFromElement(undefined), '', 'Undefined element resolves to root');
  assert.equal(resolveTargetDirectoryFromElement({}), '', 'Invalid element resolves to root');
});
