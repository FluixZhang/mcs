import test from 'node:test';
import assert from 'node:assert/strict';
import {
  MODRINTH_SYNC_ACTION,
  buildModrinthSyncRequest,
  filterModrinthEligibleFileIds,
  getBatchModrinthSyncDisabledReason,
  getModrinthSyncLoadingLabel,
  getSingleModrinthSyncDisabledReason,
} from '../src/components/workspace/additions/batchTypes.ts';

function makeFile(overrides = {}) {
  return {
    file_id: overrides.file_id ?? 'file-1',
    item_ids: overrides.item_ids ?? ['item-1'],
    identity: overrides.identity ?? { provider: 'curseforge', project_id: 'cf-proj', version_id: '123' },
    filename: overrides.filename ?? 'example-mod.jar',
    expected_size: overrides.expected_size ?? 1024,
    expected_hashes: overrides.expected_hashes ?? { sha1: 'abcdef1234567890abcdef1234567890abcdef12', sha512: null },
    state: overrides.state ?? 'awaiting_file',
    reason_code: overrides.reason_code ?? 'distribution_restricted',
    message: overrides.message ?? null,
    allowed_methods: overrides.allowed_methods ?? ['modrinth_exact', 'upload_exact'],
    official_project_url: overrides.official_project_url ?? 'https://www.curseforge.com/minecraft/mc-mods/example',
    official_file_url: overrides.official_file_url ?? null,
    observed_hashes: overrides.observed_hashes ?? null,
    acquired_via: overrides.acquired_via ?? null,
    acquired_identity: overrides.acquired_identity ?? null,
  };
}

test('filterModrinthEligibleFileIds only includes files allowing modrinth_exact that are not verified', () => {
  const files = [
    makeFile({ file_id: 'f1', state: 'awaiting_file', allowed_methods: ['modrinth_exact', 'upload_exact'] }),
    makeFile({ file_id: 'f2', state: 'verified', allowed_methods: ['modrinth_exact'] }), // verified -> excluded
    makeFile({ file_id: 'f3', state: 'awaiting_file', allowed_methods: ['official_download', 'upload_exact'] }), // no modrinth_exact -> excluded
    makeFile({ file_id: 'f4', state: 'pending', allowed_methods: ['modrinth_exact'] }), // pending + modrinth_exact -> eligible
    makeFile({ file_id: 'f5', state: 'invalid', allowed_methods: ['upload_exact'] }), // no modrinth_exact -> excluded
  ];

  const eligible = filterModrinthEligibleFileIds(files);
  assert.deepEqual(eligible, ['f1', 'f4']);
});

test('filterModrinthEligibleFileIds filters candidateIds against eligible files, deduplicates, and caps at 32', () => {
  const files = [
    makeFile({ file_id: 'f1', state: 'awaiting_file', allowed_methods: ['modrinth_exact'] }),
    makeFile({ file_id: 'f2', state: 'awaiting_file', allowed_methods: ['upload_exact'] }),
    makeFile({ file_id: 'f3', state: 'awaiting_file', allowed_methods: ['modrinth_exact'] }),
  ];

  // Candidates include f2 (unsupported method), duplicates, and an unknown f99
  const candidates = ['f1', 'f2', 'f1', 'f99', 'f3'];
  const filtered = filterModrinthEligibleFileIds(files, candidates);
  assert.deepEqual(filtered, ['f1', 'f3']);

  // Generates 40 eligible files to verify 32 cap
  const manyFiles = Array.from({ length: 40 }, (_, i) =>
    makeFile({ file_id: `file-${i}`, state: 'awaiting_file', allowed_methods: ['modrinth_exact'] })
  );
  const capped = filterModrinthEligibleFileIds(manyFiles);
  assert.equal(capped.length, 32);
});

test('getBatchModrinthSyncDisabledReason accurately identifies every disable condition with clear reason', () => {
  const baseCaps = { can_sync_modrinth: true };

  // 1. Unknown POST locked
  assert.equal(
    getBatchModrinthSyncDisabledReason({ capabilities: baseCaps, eligibleFileIds: ['f1'], unknownPostLocked: true }),
    '请求核实中，已暂停提交'
  );

  // 2. Currently syncing
  assert.equal(
    getBatchModrinthSyncDisabledReason({ capabilities: baseCaps, eligibleFileIds: ['f1'], inFlightAction: 'sync_modrinth' }),
    '正在从 Modrinth 同步中…'
  );

  // 3. Another in-flight action
  assert.equal(
    getBatchModrinthSyncDisabledReason({ capabilities: baseCaps, eligibleFileIds: ['f1'], inFlightAction: 'upload' }),
    '其他操作进行中，请稍候'
  );

  // 4. Batch uploading
  assert.equal(
    getBatchModrinthSyncDisabledReason({ capabilities: baseCaps, eligibleFileIds: ['f1'], batchUploading: true }),
    '正在上传文件，请稍候'
  );

  // 5. Capability says cannot sync Modrinth
  assert.equal(
    getBatchModrinthSyncDisabledReason({ capabilities: { can_sync_modrinth: false }, eligibleFileIds: ['f1'] }),
    '当前批次暂不支持从 Modrinth 同步'
  );

  // 6. No eligible files
  assert.equal(
    getBatchModrinthSyncDisabledReason({ capabilities: baseCaps, eligibleFileIds: [] }),
    '当前没有支持从 Modrinth 精确同步的待补齐项'
  );

  // 7. All conditions satisfied -> empty string (enabled)
  assert.equal(
    getBatchModrinthSyncDisabledReason({ capabilities: baseCaps, eligibleFileIds: ['f1'] }),
    ''
  );
});

test('getSingleModrinthSyncDisabledReason accurately identifies single file disable condition with clear reason', () => {
  const baseCaps = { can_sync_modrinth: true };
  const eligibleFile = makeFile({ file_id: 'f1', state: 'awaiting_file', allowed_methods: ['modrinth_exact'] });
  const unsupportedFile = makeFile({ file_id: 'f2', state: 'awaiting_file', allowed_methods: ['upload_exact'] });
  const verifiedFile = makeFile({ file_id: 'f3', state: 'verified', allowed_methods: ['modrinth_exact'] });

  // 1. File does not support modrinth_exact
  assert.equal(
    getSingleModrinthSyncDisabledReason({ capabilities: baseCaps, file: unsupportedFile }),
    '该项不支持 Modrinth 精确同步（若 Modrinth 无匹配文件需手动上传）'
  );

  // 2. File is already verified
  assert.equal(
    getSingleModrinthSyncDisabledReason({ capabilities: baseCaps, file: verifiedFile }),
    '该文件已就绪'
  );

  // 3. Batch capability disabled
  assert.equal(
    getSingleModrinthSyncDisabledReason({ capabilities: { can_sync_modrinth: false }, file: eligibleFile }),
    '当前批次暂不支持从 Modrinth 同步'
  );

  // 4. In flight sync
  assert.equal(
    getSingleModrinthSyncDisabledReason({ capabilities: baseCaps, file: eligibleFile, inFlightAction: 'sync_modrinth' }),
    '正在从 Modrinth 同步中…'
  );

  // 5. Normal enabled state -> empty string
  assert.equal(
    getSingleModrinthSyncDisabledReason({ capabilities: baseCaps, file: eligibleFile }),
    ''
  );
});

test('MODRINTH_SYNC_ACTION constant and loading labels conform to expected action and UI strings', () => {
  assert.equal(MODRINTH_SYNC_ACTION, 'sync_modrinth');

  // Batch labels
  assert.equal(getModrinthSyncLoadingLabel('sync_modrinth', false), '从 Modrinth 同步中…');
  assert.equal(getModrinthSyncLoadingLabel(null, false), '从 Modrinth 同步');
  assert.equal(getModrinthSyncLoadingLabel('upload', false), '从 Modrinth 同步');

  // Single item labels
  assert.equal(getModrinthSyncLoadingLabel('sync_modrinth', true), '同步中…');
  assert.equal(getModrinthSyncLoadingLabel(null, true), '从 Modrinth 同步');
});

test('buildModrinthSyncRequest constructs authoritative FileActionRequest payload without extraneous fields', () => {
  const req = buildModrinthSyncRequest(4, ['f1', 'f2'], 'cmrsync_12345');
  assert.deepEqual(req, {
    expected_revision: 4,
    file_ids: ['f1', 'f2'],
    client_request_id: 'cmrsync_12345',
  });
  // Ensure no unexpected extra fields that would trigger #[serde(deny_unknown_fields)]
  assert.deepEqual(Object.keys(req).sort(), ['client_request_id', 'expected_revision', 'file_ids'].sort());
});
