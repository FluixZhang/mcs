import test from 'node:test';
import assert from 'node:assert/strict';
import { filesRequest, FileFailure } from '../src/components/workspace/files/api.ts';
import {
  TEXT_COMPARE_MAX_BYTES,
  TransferProtocolError,
  applyBatchResolution,
  buildCommitDecisions,
  buildPreflightItems,
  canTextCompareConflict,
  classifyTextCompareError,
  classifyTransferError,
  fetchTransferTextPair,
  initTransferDecisions,
  parseCommitResponse,
  parsePreflightResponse,
  summarizeTransferPlan,
  validateTransferInputs,
  classifyTransferItemTier,
  sortTransferPreflightItems,
} from '../src/components/workspace/files/transferApi.ts';
import { computeGitDiff } from '../src/components/workspace/files/gitDiff.ts';

function fakeEntry(overrides = {}) {
  return {
    path: overrides.path ?? 'mods/demo.jar',
    name: overrides.name ?? 'demo.jar',
    kind: overrides.kind ?? 'file',
    size: overrides.size ?? 128,
    mtime: overrides.mtime ?? 1700000000,
    revision: overrides.revision === undefined ? 'rev-1' : overrides.revision,
    capabilities: overrides.capabilities ?? { read: true, move: true },
  };
}

test('filesRequest only coerces /text, /create, /move, /delete non-GET responses into MutationOutcome', async () => {
  const originalFetch = globalThis.fetch;
  try {
    globalThis.fetch = async (url) => {
      if (String(url).endsWith('/transfer/preflight')) {
        return new Response(JSON.stringify({ token: 'tok-1', items: [] }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response(JSON.stringify({ revision: 'rev-2', committed: true }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    };

    const rawTransfer = await filesRequest('/api/instances/s1/files', '/transfer/preflight', 'POST', {});
    assert.deepEqual(rawTransfer, { token: 'tok-1', items: [] });

    const mutation = await filesRequest('/api/instances/s1/files', '/move', 'POST', {});
    assert.equal(mutation.revision, 'rev-2');
    assert.equal(mutation.committed, true);
    assert.equal(mutation.requires_review, true);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test('text comparison reads the two preflight revisions and preserves old/new content, including empty text', async t => {
  const source = fakeEntry({ path: '配置/a & b.txt', revision: 'src-rev' });
  const target = fakeEntry({ path: '目标/a & b.txt', revision: 'dst-rev' });
  const calls = [];
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    const { searchParams, pathname } = new URL(url, 'https://mcs.test');
    calls.push([pathname, searchParams.get('path'), searchParams.get('expected_revision'), options.method]);
    const content = searchParams.get('path') === source.path ? '新内容\n' : '';
    return Response.json({ content, encoding: 'utf-8', newline: 'lf', bom: false, truncated: false });
  });
  const pair = await fetchTransferTextPair('/files', { source, target, destination: target.path, status: 'conflict' });
  assert.deepEqual(calls.sort(), [
    ['/files/text', source.path, source.revision, 'GET'],
    ['/files/text', target.path, target.revision, 'GET'],
  ].sort());
  assert.equal(pair.targetDoc.content, '');
  assert.equal(pair.sourceDoc.content, '新内容\n');
});

test('validateTransferInputs and buildPreflightItems enforce required fields and path safety', () => {
  assert.match(
    validateTransferInputs([fakeEntry()], 'target', false, 'copy'),
    /不可执行粘贴/,
  );
  assert.match(
    validateTransferInputs([fakeEntry({ revision: '' })], 'target', true, 'copy'),
    /缺少版本信息/,
  );
  assert.match(
    validateTransferInputs(
      [fakeEntry({ path: 'config', name: 'config', kind: 'directory' })],
      'config/sub',
      true,
      'copy',
    ),
    /自身或子目录/,
  );
  assert.match(
    validateTransferInputs([fakeEntry({ path: 'server.properties', name: 'server.properties' })], '', true, 'copy'),
    /受保护/,
  );
  assert.match(
    validateTransferInputs([fakeEntry({ path: 'mods/a.jar', name: 'a.jar' })], 'mods', true, 'move'),
    /已在目标目录中/,
  );
  assert.equal(validateTransferInputs([fakeEntry()], 'backup', true, 'copy'), null);
  assert.equal(validateTransferInputs([fakeEntry({ path: 'server.properties', name: 'server.properties' })], 'backup', true, 'copy'), null);

  assert.deepEqual(buildPreflightItems([fakeEntry({ path: 'a.txt', revision: 'r1' })]), [
    { path: 'a.txt', expected_revision: 'r1' },
  ]);
  assert.throws(
    () => buildPreflightItems([fakeEntry({ path: 'a.txt', revision: '' })]),
    TransferProtocolError,
  );
});

test('parsePreflightResponse strictly validates schema and rejects incomplete payloads', () => {
  assert.throws(() => parsePreflightResponse(null), TransferProtocolError);
  assert.throws(() => parsePreflightResponse({ items: [] }), TransferProtocolError);
  assert.throws(() => parsePreflightResponse({ token: 't1' }), TransferProtocolError);

  // conflict without target must fail
  assert.throws(
    () =>
      parsePreflightResponse({
        token: 't1',
        items: [
          {
            source: { path: 'a.txt', kind: 'file', size: 10, mtime: 100, revision: 'r1' },
            target: null,
            destination: 'dest/a.txt',
            status: 'conflict',
          },
        ],
      }),
    TransferProtocolError,
  );

  // missing revision on source must fail
  assert.throws(
    () =>
      parsePreflightResponse({
        token: 't1',
        items: [
          {
            source: { path: 'a.txt', kind: 'file', size: 10, mtime: 100, revision: '' },
            target: null,
            destination: 'dest/a.txt',
            status: 'create',
          },
        ],
      }),
    TransferProtocolError,
  );

  const valid = parsePreflightResponse({
    token: 'tok-abc',
    items: [
      {
        source: { path: 'dir', kind: 'directory', size: null, mtime: null, revision: 'r-dir' },
        target: { path: 'dest/dir', kind: 'directory', size: null, mtime: null, revision: 'r-dst' },
        destination: 'dest/dir',
        status: 'merge',
      },
      {
        source: { path: 'dir/a.txt', kind: 'file', size: 20, mtime: 200, revision: 'r-a' },
        target: { path: 'dest/dir/a.txt', kind: 'file', size: 10, mtime: 100, revision: 'r-old' },
        destination: 'dest/dir/a.txt',
        status: 'conflict',
      },
      {
        source: { path: 'dir/sub', kind: 'directory', size: null, mtime: 200, revision: 'r-sub' },
        target: { path: 'dest/dir/sub', kind: 'file', size: 5, mtime: 100, revision: 'r-file' },
        destination: 'dest/dir/sub',
        status: 'skip_only',
        reason: '目录与文件类型不一致，仅支持跳过',
      },
    ],
  });
  assert.equal(valid.token, 'tok-abc');
  assert.equal(valid.items.length, 3);
});

test('parseCommitResponse rejects incomplete responses and accepts exact schema', () => {
  assert.throws(() => parseCommitResponse({ completed: 1 }), TransferProtocolError);
  assert.throws(
    () =>
      parseCommitResponse({
        completed: 1,
        skipped: 0,
        failed: 0,
        requires_reload: false,
      }),
    TransferProtocolError,
  );

  const parsed = parseCommitResponse({
    completed: 2,
    skipped: 1,
    failed: 0,
    requires_reload: false,
    audit_pending: true,
    message: 'ok',
  });
  assert.equal(parsed.completed, 2);
  assert.equal(parsed.audit_pending, true);
});

test('decision initialization, batch apply, summary, and commit decision validation', () => {
  const preflight = parsePreflightResponse({
    token: 'tok-1',
    items: [
      {
        source: { path: 'new.txt', kind: 'file', size: 1, mtime: 1, revision: 'r1' },
        target: null,
        destination: 'dst/new.txt',
        status: 'create',
      },
      {
        source: { path: 'c1.txt', kind: 'file', size: 2, mtime: 2, revision: 'r2' },
        target: { path: 'dst/c1.txt', kind: 'file', size: 1, mtime: 1, revision: 'r2o' },
        destination: 'dst/c1.txt',
        status: 'conflict',
      },
      {
        source: { path: 'c2.txt', kind: 'file', size: 3, mtime: 3, revision: 'r3' },
        target: { path: 'dst/c2.txt', kind: 'file', size: 1, mtime: 1, revision: 'r3o' },
        destination: 'dst/c2.txt',
        status: 'conflict',
      },
      {
        source: { path: 'mismatch', kind: 'directory', size: null, mtime: 3, revision: 'r4' },
        target: { path: 'dst/mismatch', kind: 'file', size: 1, mtime: 1, revision: 'r4o' },
        destination: 'dst/mismatch',
        status: 'skip_only',
        reason: '类型冲突',
      },
    ],
  });

  const initial = initTransferDecisions(preflight.items);
  assert.deepEqual({ ...initial }, { 'dst/mismatch': 'skip' });

  const s0 = summarizeTransferPlan(preflight.items, initial);
  assert.equal(s0.createCount, 1);
  assert.equal(s0.conflictCount, 2);
  assert.equal(s0.skipOnlyCount, 1);
  assert.equal(s0.unresolved, 2);
  assert.equal(s0.readyToCommit, false);
  assert.throws(() => buildCommitDecisions(preflight.items, initial), TransferProtocolError);

  const afterManual = { ...initial, 'dst/c1.txt': 'skip' };
  const batchUnresolved = applyBatchResolution(preflight.items, afterManual, 'overwrite', 'unresolved');
  assert.equal(batchUnresolved.decisions['dst/c1.txt'], 'skip');
  assert.equal(batchUnresolved.decisions['dst/c2.txt'], 'overwrite');
  assert.equal(batchUnresolved.decisions['dst/mismatch'], 'skip');
  assert.equal(batchUnresolved.appliedCount, 1);

  const batchAllOverwrite = applyBatchResolution(preflight.items, afterManual, 'overwrite', 'all');
  assert.equal(batchAllOverwrite.decisions['dst/c1.txt'], 'overwrite');
  assert.equal(batchAllOverwrite.decisions['dst/c2.txt'], 'overwrite');
  assert.equal(batchAllOverwrite.decisions['dst/mismatch'], 'skip');
  assert.equal(batchAllOverwrite.appliedCount, 2);
  assert.equal(batchAllOverwrite.skippedOnlyCount, 1);

  const s1 = summarizeTransferPlan(preflight.items, batchAllOverwrite.decisions);
  assert.equal(s1.readyToCommit, true);
  assert.equal(s1.overwriteCount, 2);
  assert.equal(s1.skipCount, 1);

  const commitDecisions = buildCommitDecisions(preflight.items, batchAllOverwrite.decisions);
  assert.deepEqual(commitDecisions, [
    { destination: 'dst/c1.txt', resolution: 'overwrite' },
    { destination: 'dst/c2.txt', resolution: 'overwrite' },
    { destination: 'dst/mismatch', resolution: 'skip' },
  ]);
});

test('classifyTransferError maps 409 to stale with clipboard refresh guidance and commit uncertainty safely', () => {
  const preflight409 = classifyTransferError(new FileFailure(409), 'preflight');
  assert.equal(preflight409.kind, 'stale');
  assert.match(preflight409.message, /剪贴板不会自动刷新/);
  assert.match(preflight409.message, /重新复制或剪切/);

  const commit409 = classifyTransferError(new FileFailure(409), 'commit');
  assert.equal(commit409.kind, 'stale');
  assert.match(commit409.message, /原剪贴板不会自动刷新/);

  assert.equal(classifyTransferError(new FileFailure(500), 'commit').kind, 'uncertain');
  assert.equal(classifyTransferError(new Error('network'), 'commit').kind, 'uncertain');
  assert.equal(classifyTransferError(new TransferProtocolError('bad'), 'commit').kind, 'uncertain');
  assert.equal(classifyTransferError(new TransferProtocolError('bad'), 'preflight').kind, 'protocol');
});

test('canTextCompareConflict allows only <=1MiB ordinary file conflicts and classifies text compare errors', () => {
  const baseItem = {
    source: { path: 'a.yml', kind: 'file', size: 1024, mtime: 100, revision: 'r1' },
    target: { path: 'dst/a.yml', kind: 'file', size: TEXT_COMPARE_MAX_BYTES, mtime: 100, revision: 'r2' },
    destination: 'dst/a.yml',
    status: 'conflict',
  };
  assert.equal(canTextCompareConflict(baseItem), true);
  assert.equal(
    canTextCompareConflict({
      ...baseItem,
      target: { ...baseItem.target, size: TEXT_COMPARE_MAX_BYTES + 1 },
    }),
    false,
  );
  assert.equal(
    canTextCompareConflict({
      ...baseItem,
      source: { ...baseItem.source, size: null },
    }),
    false,
  );
  assert.equal(
    canTextCompareConflict({
      ...baseItem,
      status: 'skip_only',
      target: { ...baseItem.target, kind: 'directory', size: null },
    }),
    false,
  );

  assert.match(classifyTextCompareError(new FileFailure(415)), /二进制/);
  assert.match(classifyTextCompareError(new FileFailure(415)), /元数据/);
  assert.match(classifyTextCompareError(new FileFailure(409)), /版本已过期/);
  assert.match(classifyTextCompareError(new FileFailure(413)), /超过文本比较限制/);
});

test('classifyTransferItemTier and sortTransferPreflightItems sort unresolved before marked and clean', () => {
  const itemCreate = {
    source: { path: 'a.txt', kind: 'file', size: 1, mtime: 1, revision: 'r1' },
    target: null,
    destination: 'dst/a.txt',
    status: 'create',
  };
  const itemMerge = {
    source: { path: 'dir', kind: 'directory', size: null, mtime: 1, revision: 'r2' },
    target: { path: 'dst/dir', kind: 'directory', size: null, mtime: 1, revision: 'r2t' },
    destination: 'dst/dir',
    status: 'merge',
  };
  const itemConflict1 = {
    source: { path: 'c1.txt', kind: 'file', size: 2, mtime: 2, revision: 'r3' },
    target: { path: 'dst/c1.txt', kind: 'file', size: 1, mtime: 1, revision: 'r3t' },
    destination: 'dst/c1.txt',
    status: 'conflict',
  };
  const itemConflict2 = {
    source: { path: 'c2.txt', kind: 'file', size: 3, mtime: 3, revision: 'r4' },
    target: { path: 'dst/c2.txt', kind: 'file', size: 1, mtime: 1, revision: 'r4t' },
    destination: 'dst/c2.txt',
    status: 'conflict',
  };
  const itemSkipOnly = {
    source: { path: 'mismatch', kind: 'directory', size: null, mtime: 1, revision: 'r5' },
    target: { path: 'dst/mismatch', kind: 'file', size: 1, mtime: 1, revision: 'r5t' },
    destination: 'dst/mismatch',
    status: 'skip_only',
    reason: '类型冲突',
  };

  const initialDecisions = { 'dst/mismatch': 'skip' };

  assert.equal(classifyTransferItemTier(itemConflict1, initialDecisions), 'unresolved');
  assert.equal(classifyTransferItemTier(itemConflict2, initialDecisions), 'unresolved');
  assert.equal(classifyTransferItemTier(itemSkipOnly, initialDecisions), 'skip_only');
  assert.equal(classifyTransferItemTier(itemCreate, initialDecisions), 'clean');
  assert.equal(classifyTransferItemTier(itemMerge, initialDecisions), 'clean');

  const allItems = [itemCreate, itemMerge, itemConflict2, itemSkipOnly, itemConflict1];
  const sorted0 = sortTransferPreflightItems(allItems, initialDecisions);
  assert.deepEqual(
    sorted0.map((i) => i.destination),
    ['dst/c1.txt', 'dst/c2.txt', 'dst/mismatch', 'dst/a.txt', 'dst/dir'],
  );

  const decidedDecisions = {
    ...initialDecisions,
    'dst/c1.txt': 'overwrite',
  };
  assert.equal(classifyTransferItemTier(itemConflict1, decidedDecisions), 'marked');
  const sorted1 = sortTransferPreflightItems(allItems, decidedDecisions);
  assert.deepEqual(
    sorted1.map((i) => i.destination),
    ['dst/c2.txt', 'dst/mismatch', 'dst/c1.txt', 'dst/a.txt', 'dst/dir'],
  );
});

test('computeGitDiff accurately detects git-like line-by-line diffs without false block tagging', () => {
  const orig = ['# Server Config', 'difficulty=easy', 'max-players=20', 'pvp=true', 'level-name=world'].join('\n');
  const changed = ['# Server Config', 'difficulty=hard', 'max-players=20', 'pvp=false', 'level-name=world'].join('\n');

  const diff = computeGitDiff(orig, changed, { context: 1 });
  assert.equal(diff.identical, false);
  assert.equal(diff.totalAdded, 2);
  assert.equal(diff.totalDeleted, 2);

  // Unchanged lines (like max-players=20) must be tagged as context, NOT deleted/added as a whole block
  const lines = diff.hunks.flatMap(h => h.lines);
  const contextLines = lines.filter(l => l.type === 'context').map(l => l.text);
  assert.ok(contextLines.includes('max-players=20'), 'Unchanged line in between must remain context');
  assert.ok(contextLines.includes('# Server Config'));
  assert.ok(contextLines.includes('level-name=world'));

  const addedLines = lines.filter(l => l.type === 'added').map(l => l.text);
  const deletedLines = lines.filter(l => l.type === 'deleted').map(l => l.text);
  assert.deepEqual(addedLines, ['difficulty=hard', 'pvp=false']);
  assert.deepEqual(deletedLines, ['difficulty=easy', 'pvp=true']);
});

test('differences outside the preview are not reported as identical files', () => {
  const diff = computeGitDiff('one\ntwo\nold', 'one\ntwo\nnew', { maxLines: 2 });
  assert.equal(diff.identical, false);
  assert.equal(diff.truncated, true);
  assert.deepEqual(diff.hunks, []);
});

test('computeGitDiff handles empty strings and identical content cleanly', () => {
  const emptyDiff = computeGitDiff('', '');
  assert.equal(emptyDiff.identical, true);
  assert.equal(emptyDiff.totalAdded, 0);
  assert.equal(emptyDiff.totalDeleted, 0);
  assert.equal(emptyDiff.hunks.length, 0);

  const addFromEmpty = computeGitDiff('', 'first-line\nsecond-line');
  assert.equal(addFromEmpty.identical, false);
  assert.equal(addFromEmpty.totalAdded, 2);
  assert.equal(addFromEmpty.totalDeleted, 0);
  assert.equal(addFromEmpty.hunks[0].newStart, 1);
  assert.equal(addFromEmpty.hunks[0].newCount, 2);
  assert.equal(addFromEmpty.hunks[0].lines.every(l => l.type === 'added'), true);

  const delToEmpty = computeGitDiff('one\ntwo', '');
  assert.equal(delToEmpty.identical, false);
  assert.equal(delToEmpty.totalAdded, 0);
  assert.equal(delToEmpty.totalDeleted, 2);
  assert.equal(delToEmpty.hunks[0].oldStart, 1);
  assert.equal(delToEmpty.hunks[0].oldCount, 2);
  assert.equal(delToEmpty.hunks[0].lines.every(l => l.type === 'deleted'), true);

  const same = computeGitDiff('exact\nsame\ncontent', 'exact\nsame\ncontent');
  assert.equal(same.identical, true);
  assert.equal(same.hunks.length, 0);
});

test('summarizeTransferPlan tracks overwrite count specifically for prominent notice', () => {
  const items = [
    { destination: 'a.txt', status: 'conflict' },
    { destination: 'b.txt', status: 'conflict' },
    { destination: 'c.txt', status: 'skip_only' },
    { destination: 'd.txt', status: 'create' },
  ];
  const decisions = {
    'a.txt': 'overwrite',
    'b.txt': 'skip',
    'c.txt': 'skip',
  };
  const summary = summarizeTransferPlan(items, decisions);
  assert.equal(summary.overwriteCount, 1);
  assert.equal(summary.skipCount, 2);
  assert.equal(summary.conflictCount, 2);
  assert.equal(summary.skipOnlyCount, 1);
  assert.equal(summary.resolved, 3);
  assert.equal(summary.actionableTotal, 3);
  assert.equal(summary.readyToCommit, true);
});
