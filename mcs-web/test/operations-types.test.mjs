import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildCancelRequest,
  classifyResolveTarget,
  cleanupLabel,
  extractOperationFiles,
  formatOperationTimestamp,
  isSafeInternalApiUrl,
  isStructuredFileItem,
  issueCodeLabel,
  mergeOperationsHead,
  nonRunActiveOperations,
  normalizeItemResult,
  operationKindLabel,
  operationOutcomeTone,
  operationPhaseLabel,
  operationProgressUnit,
  operationResultLabel,
  operationStatusMeta,
  prioritizeNonRunSummaries,
  resolveEffectiveCancelAction,
  resolveEffectiveResolveAction,
  resolveResumeButtonLabel,
} from '../src/components/workspace/operationsTypes.ts';

function fakeOp(overrides) {
  return {
    id: overrides.id ?? 'op-default',
    sequence: overrides.sequence ?? 1,
    instance_id: overrides.instance_id ?? 'srv',
    kind: overrides.kind ?? 'mod_sync',
    source_id: overrides.source_id ?? 'src-1',
    status: overrides.status ?? 'running',
    phase: overrides.phase ?? 'running',
    started_at: overrides.started_at ?? '1000',
    updated_at: overrides.updated_at ?? '1000',
    finished_at: overrides.finished_at ?? null,
    progress: null,
    result: overrides.result ?? null,
    blockers: [],
    capabilities: { delete: false, cancel_url: null, resolve_url: null },
    logs: [],
    cleanup: overrides.cleanup ?? 'retained',
  };
}

test('operationStatusMeta maps only running, blocked, finished', () => {
  assert.equal(operationStatusMeta('running').label, '进行中');
  assert.equal(operationStatusMeta('blocked').label, '待处理');
  assert.equal(operationStatusMeta('finished').label, '已结束');
});

test('finished status never implies success by itself', () => {
  assert.equal(
    operationOutcomeTone({ status: 'finished', phase: 'finished', result: { code: 'succeeded', payload: {}, item_results: [], issues: [] } }),
    'success',
  );
  assert.equal(
    operationOutcomeTone({ status: 'finished', phase: 'crashed', result: { code: 'crashed', payload: { exit_code: 1 }, item_results: [], issues: [] } }),
    'danger',
  );
  assert.equal(
    operationOutcomeTone({ status: 'finished', phase: 'interrupted', result: { code: 'interrupted', payload: {}, item_results: [], issues: [] } }),
    'warning',
  );
  assert.equal(
    operationOutcomeTone({ status: 'finished', phase: 'cancelled', result: { code: 'cancelled', payload: {}, item_results: [], issues: [] } }),
    'warning',
  );
});

test('capabilities URL validator rejects null, external URLs, and path traversal', () => {
  assert.equal(isSafeInternalApiUrl(null), false);
  assert.equal(isSafeInternalApiUrl(undefined), false);
  assert.equal(isSafeInternalApiUrl(''), false);
  assert.equal(isSafeInternalApiUrl('https://evil.example/api/cancel'), false);
  assert.equal(isSafeInternalApiUrl('//evil.example/api/cancel'), false);
  assert.equal(isSafeInternalApiUrl('/api/instances/../secret'), false);
  assert.equal(isSafeInternalApiUrl('/api/instances/srv/mods/additions/batches/b1/cancel'), true);
});

test('timestamps format zero-padded decimal epoch-ms and preserve legacy strings', () => {
  assert.equal(formatOperationTimestamp(null), '—');
  assert.equal(formatOperationTimestamp(''), '—');
  const formattedEpoch = formatOperationTimestamp('00000001793922824003');
  assert.ok(formattedEpoch !== '—' && formattedEpoch !== '00000001793922824003');
  assert.ok(!Number.isNaN(Date.parse('2026-11-05T18:48:19Z')));
  assert.notEqual(formatOperationTimestamp('2026-11-05T18:48:19Z'), '—');
  assert.equal(formatOperationTimestamp('legacy-unparsed-stamp'), 'legacy-unparsed-stamp');
});

test('nonRunActiveOperations excludes run and finished items without truncating identity', () => {
  const sample = [
    fakeOp({ id: 'op-1', kind: 'run', status: 'running', sequence: 10 }),
    fakeOp({ id: 'op-2', kind: 'mod_sync', status: 'running', sequence: 9 }),
    fakeOp({ id: 'op-3', kind: 'mod_batch', status: 'blocked', sequence: 8 }),
    fakeOp({ id: 'op-4', kind: 'mod_diagnose', status: 'finished', sequence: 7 }),
  ];
  const filtered = nonRunActiveOperations(sample);
  assert.deepEqual(
    filtered.map((item) => item.id),
    ['op-2', 'op-3'],
  );
});

test('prioritizeNonRunSummaries puts blocked before running before cleanup_failed and excludes run', () => {
  const items = [
    fakeOp({ id: 'run-running', kind: 'run', status: 'running', sequence: 100 }),
    fakeOp({ id: 'run-blocked', kind: 'run', status: 'blocked', sequence: 99 }),
    fakeOp({ id: 'sync-running-new', kind: 'mod_sync', status: 'running', sequence: 50 }),
    fakeOp({ id: 'diag-running-old', kind: 'mod_diagnose', status: 'running', sequence: 40 }),
    fakeOp({ id: 'batch-blocked-old', kind: 'mod_batch', status: 'blocked', sequence: 10 }),
    fakeOp({ id: 'batch-blocked-new', kind: 'mod_batch', status: 'blocked', sequence: 20 }),
    fakeOp({ id: 'cleanup-failed', kind: 'mod_install', status: 'finished', cleanup: 'failed', sequence: 60 }),
    fakeOp({ id: 'cleanup-pending', kind: 'mod_install', status: 'finished', cleanup: 'pending', sequence: 62 }),
    fakeOp({ id: 'finished-ok', kind: 'mod_install', status: 'finished', cleanup: 'retained', sequence: 70 }),
    // Duplicate id with newer sequence should deduplicate cleanly
    fakeOp({ id: 'batch-blocked-old', kind: 'mod_batch', status: 'blocked', sequence: 10 }),
  ];

  const top = prioritizeNonRunSummaries(items, 4);
  assert.deepEqual(
    top.map((item) => item.id),
    ['batch-blocked-new', 'batch-blocked-old', 'sync-running-new', 'diag-running-old'],
  );

  const topAll = prioritizeNonRunSummaries(items, 10);
  assert.deepEqual(
    topAll.map((item) => item.id),
    ['batch-blocked-new', 'batch-blocked-old', 'sync-running-new', 'diag-running-old', 'cleanup-failed', 'cleanup-pending'],
  );
});

test('mergeOperationsHead resets on filter/instance switch and preserves older pages across head updates', () => {
  const existing = [
    fakeOp({ id: 'op-10', sequence: 10 }),
    fakeOp({ id: 'op-9', sequence: 9 }),
    fakeOp({ id: 'op-8', sequence: 8 }), // older cursor-loaded row
    fakeOp({ id: 'op-7', sequence: 7 }), // older cursor-loaded row
  ];

  // resetTail = true drops previous scope completely
  const switched = mergeOperationsHead(existing, [fakeOp({ id: 'other-1', sequence: 1 })], true);
  assert.deepEqual(switched.map((op) => op.id), ['other-1']);
  // New op-11 appears at top with head window [11, 10] (minHeadSeq = 10):
  // op-9 (pushed down below head window) and older pages [8, 7] are preserved.
  const shifted = mergeOperationsHead(
    existing,
    [
      fakeOp({ id: 'op-11', sequence: 11 }),
      fakeOp({ id: 'op-10', sequence: 10, status: 'finished' }),
    ],
    false,
  );
  assert.deepEqual(shifted.map((op) => op.id), ['op-11', 'op-10', 'op-9', 'op-8', 'op-7']);
  assert.equal(shifted.find((op) => op.id === 'op-10')?.status, 'finished');

  // Deletion inside head window: op-9 is absent while head spans down to op-8 (minHeadSeq = 8)
  const withDeleted = mergeOperationsHead(
    existing,
    [
      fakeOp({ id: 'op-11', sequence: 11 }),
      fakeOp({ id: 'op-10', sequence: 10, status: 'finished' }),
      fakeOp({ id: 'op-8', sequence: 8 }),
    ],
    false,
  );
  assert.deepEqual(withDeleted.map((op) => op.id), ['op-11', 'op-10', 'op-8', 'op-7']);
});

test('normalizeItemResult formats file entries in Chinese and detects structured items', () => {
  const uploaded = normalizeItemResult({
    filename: 'sodium-fabric-0.5.8.jar',
    acquired_via: 'manual_upload',
    status: 'verified',
  });
  assert.equal(isStructuredFileItem(uploaded), true);
  assert.equal(uploaded.file, 'sodium-fabric-0.5.8.jar');
  assert.equal(uploaded.actionLabel, '手动上传');
  assert.equal(uploaded.statusLabel, '校验通过');
  assert.equal(uploaded.statusTone, 'success');

  const failed = normalizeItemResult({
    file: 'broken-mod.jar',
    action: 'install',
    ok: false,
    error: '文件摘要校验不匹配',
  });
  assert.equal(isStructuredFileItem(failed), true);
  assert.equal(failed.actionLabel, '安装');
  assert.equal(failed.statusLabel, '失败');
  assert.equal(failed.statusTone, 'danger');
  assert.equal(failed.error, '文件摘要校验不匹配');

  const opaque = normalizeItemResult(42);
  assert.equal(isStructuredFileItem(opaque), false);
});

test('issueCodeLabel localizes known and unknown codes without exposing bare English labels', () => {
  assert.equal(issueCodeLabel('distribution_restricted'), '供方限制自动分发');
  assert.equal(issueCodeLabel('unseen_future_code'), '未分类提示');
});

test('cleanup states and kind labels map cleanly', () => {
  assert.equal(cleanupLabel('retained').label, '已保留');
  assert.equal(cleanupLabel('pending').label, '待清理资源');
  assert.match(cleanupLabel('failed').label, /清理失败/);
  assert.equal(operationKindLabel('run'), '实例运行');
  assert.equal(operationKindLabel('custom_future_kind'), 'custom_future_kind');
});

test('capabilities action resolution strictly validates same-origin paths and methods', () => {
  assert.equal(resolveEffectiveCancelAction({ delete: false, cancel_url: null, resolve_url: null }), null);
  assert.equal(
    resolveEffectiveCancelAction({
      delete: false,
      cancel_url: 'https://attacker.example/api/cancel',
      resolve_url: null,
    }),
    null,
  );
  assert.equal(
    resolveEffectiveCancelAction({
      delete: false,
      cancel_url: null,
      resolve_url: null,
      cancel_action: {
        method: 'DELETE',
        url: '/api/instances/srv/mods/operations/t1/cancel',
        body_schema: null,
        identity: 'admin',
      },
    }),
    null,
  );

  const validSyncCancel = resolveEffectiveCancelAction({
    delete: false,
    cancel_url: '/api/instances/srv/mods/operations/t1/cancel',
    resolve_url: null,
    cancel_action: {
      method: 'POST',
      url: '/api/instances/srv/mods/operations/t1/cancel',
      body_schema: null,
      identity: 'admin',
    },
  });
  assert.equal(validSyncCancel?.url, '/api/instances/srv/mods/operations/t1/cancel');
  assert.equal(validSyncCancel?.method, 'POST');

  const validResolveAlias = resolveEffectiveResolveAction({
    delete: false,
    cancel_url: null,
    resolve_url: '/api/instances/srv/mods/additions/batches/b-1',
  });
  assert.equal(validResolveAlias?.method, 'GET');
  assert.equal(validResolveAlias?.url, '/api/instances/srv/mods/additions/batches/b-1');
});

test('buildCancelRequest omits body for sync/diagnose and creates fresh client_request_id for batches', () => {
  const syncReq = buildCancelRequest({
    method: 'POST',
    url: '/api/instances/srv/mods/operations/scan-1/cancel',
    body_schema: null,
    identity: 'admin',
  });
  assert.equal(syncReq.url, '/api/instances/srv/mods/operations/scan-1/cancel');
  assert.equal(syncReq.body, undefined);

  const batchReq = buildCancelRequest({
    method: 'POST',
    url: '/api/instances/srv/mods/additions/batches/b-1/cancel',
    body_schema: {
      type: 'object',
      required: ['client_request_id'],
      properties: {
        client_request_id: { type: 'string', minLength: 16, maxLength: 64 },
      },
    },
    identity: 'operation_owner',
  });
  assert.equal(batchReq.url, '/api/instances/srv/mods/additions/batches/b-1/cancel');
  assert.ok(batchReq.body && typeof batchReq.body.client_request_id === 'string');
  assert.match(batchReq.body.client_request_id, /^[A-Za-z0-9_-]{16,64}$/);

  const batchReq2 = buildCancelRequest({
    method: 'POST',
    url: '/api/instances/srv/mods/additions/batches/b-1/cancel',
    body_schema: { required: ['client_request_id'] },
    identity: 'operation_owner',
  });
  assert.notEqual(batchReq.body.client_request_id, batchReq2.body?.client_request_id);
});

test('classifyResolveTarget distinguishes batch resume, recovery resume, and null/unsupported', () => {
  assert.equal(
    classifyResolveTarget({ delete: false, cancel_url: null, resolve_url: null }),
    null,
  );

  const batchTarget = classifyResolveTarget(
    {
      delete: false,
      cancel_url: null,
      resolve_url: '/api/instances/srv/mods/additions/batches/b-99',
      resolve_action: {
        method: 'GET',
        url: '/api/instances/srv/mods/additions/batches/b-99',
        body_schema: null,
        identity: 'operation_owner',
      },
    },
    { batch_id: 'b-99', task_id: 't-1' },
  );
  assert.deepEqual(batchTarget, {
    kind: 'batch',
    batchId: 'b-99',
    url: '/api/instances/srv/mods/additions/batches/b-99',
  });

  const recoveryTarget = classifyResolveTarget({
    delete: false,
    cancel_url: null,
    resolve_url: '/api/instances/srv/mods/additions/recovery',
    resolve_action: {
      method: 'GET',
      url: '/api/instances/srv/mods/additions/recovery',
      body_schema: null,
      identity: 'operation_owner',
    },
  });
  assert.deepEqual(recoveryTarget, {
    kind: 'recovery',
    url: '/api/instances/srv/mods/additions/recovery',
  });
});

test('normalizeItemResult handles Round 2 batch item_results shape cleanly', () => {
  const batchFile = normalizeItemResult({
    file_id: 'f1',
    filename: 'lithium-fabric-0.12.1.jar',
    state: 'verified',
    changed: true,
  });
  assert.equal(isStructuredFileItem(batchFile), true);
  assert.equal(batchFile.file, 'lithium-fabric-0.12.1.jar');
  assert.equal(batchFile.actionLabel, '写入实例');
  assert.equal(batchFile.statusLabel, '校验通过');
  assert.equal(batchFile.statusTone, 'success');
});

test('mod_local_install labels and outcome tones cover local upload projection states', () => {
  assert.equal(operationKindLabel('mod_local_install'), '安装本地模组');
  assert.equal(operationPhaseLabel('receiving_upload'), '接收上传中');
  assert.equal(operationPhaseLabel('releasing_staging'), '清理临时文件中');
  assert.equal(operationPhaseLabel('final_review'), '待确认安装');
  assert.equal(operationResultLabel('outcome_unknown'), '结果待核实');
  assert.equal(issueCodeLabel('plan_blocked'), '安装前还有问题需要处理');
  assert.equal(issueCodeLabel('verify_state'), '请核实实例实际状态');
  assert.equal(
    operationOutcomeTone({
      status: 'finished',
      phase: 'finished',
      result: { code: 'outcome_unknown', payload: {}, item_results: [], issues: [] },
    }),
    'warning',
  );
  assert.equal(
    operationOutcomeTone({
      status: 'finished',
      phase: 'finished',
      result: { code: 'partial_failure', payload: {}, item_results: [], issues: [] },
    }),
    'danger',
  );
});

test('classifyResolveTarget routes mod_local_install task GET without batch and preserves recovery/cancel contract', () => {
  const reviewContext = {
    flow: 'local_upload',
    source_task_id: 'upload-task-1',
    task_id: 'upload-task-1',
    plan_id: 'plan-1',
    execution_task_id: null,
    batch_id: null,
  };
  const reviewTarget = classifyResolveTarget(
    {
      delete: false,
      cancel_url: '/api/instances/srv/mods/additions/tasks/upload-task-1/cancel',
      resolve_url: '/api/instances/srv/mods/additions/tasks/upload-task-1',
      cancel_action: {
        method: 'POST',
        url: '/api/instances/srv/mods/additions/tasks/upload-task-1/cancel',
        body_schema: null,
        identity: 'operation_owner',
      },
      resolve_action: {
        method: 'GET',
        url: '/api/instances/srv/mods/additions/tasks/upload-task-1',
        body_schema: null,
        identity: 'operation_owner',
      },
    },
    reviewContext,
  );
  assert.deepEqual(reviewTarget, {
    kind: 'task',
    taskId: 'upload-task-1',
    url: '/api/instances/srv/mods/additions/tasks/upload-task-1',
  });
  assert.equal(
    resolveResumeButtonLabel({ status: 'blocked', phase: 'final_review' }, reviewTarget),
    '确认安装',
  );

  const runningExecTarget = classifyResolveTarget(
    {
      delete: false,
      cancel_url: '/api/instances/srv/mods/additions/tasks/exec-task-2/cancel',
      resolve_url: '/api/instances/srv/mods/additions/tasks/exec-task-2',
      resolve_action: {
        method: 'GET',
        url: '/api/instances/srv/mods/additions/tasks/exec-task-2',
        body_schema: null,
        identity: 'operation_owner',
      },
    },
    {
      flow: 'local_upload',
      source_task_id: 'upload-task-1',
      task_id: 'exec-task-2',
      plan_id: 'plan-1',
      execution_task_id: 'exec-task-2',
      batch_id: null,
    },
  );
  assert.deepEqual(runningExecTarget, {
    kind: 'task',
    taskId: 'exec-task-2',
    url: '/api/instances/srv/mods/additions/tasks/exec-task-2',
  });
  assert.equal(
    resolveResumeButtonLabel({ status: 'running', phase: 'publishing' }, runningExecTarget),
    '查看进度',
  );
  assert.equal(
    resolveResumeButtonLabel({ status: 'finished', phase: 'finished' }, runningExecTarget),
    null,
  );

  // Cancel action for local upload tasks omits request body (body_schema = null)
  const localCancelAction = resolveEffectiveCancelAction({
    delete: false,
    cancel_url: '/api/instances/srv/mods/additions/tasks/upload-task-1/cancel',
    resolve_url: null,
    cancel_action: {
      method: 'POST',
      url: '/api/instances/srv/mods/additions/tasks/upload-task-1/cancel',
      body_schema: null,
      identity: 'operation_owner',
    },
  });
  assert.ok(localCancelAction);
  const cancelReq = buildCancelRequest(localCancelAction);
  assert.deepEqual(cancelReq, {
    method: 'POST',
    url: '/api/instances/srv/mods/additions/tasks/upload-task-1/cancel',
    body: undefined,
  });

  // Blank/encoded-empty task id is rejected as unsupported, and non-GET/cross-origin resolve is rejected
  assert.deepEqual(
    classifyResolveTarget({
      delete: false,
      cancel_url: null,
      resolve_url: '/api/instances/srv/mods/additions/tasks/%20',
    }),
    {
      kind: 'unsupported',
      url: '/api/instances/srv/mods/additions/tasks/%20',
    },
  );
  assert.equal(
    classifyResolveTarget({
      delete: false,
      cancel_url: null,
      resolve_url: null,
      resolve_action: {
        method: 'POST',
        url: '/api/instances/srv/mods/additions/tasks/upload-task-1',
        body_schema: null,
        identity: 'operation_owner',
      },
    }),
    null,
  );
});

test('file operations and short operations kinds map cleanly to Chinese', () => {
  assert.equal(operationKindLabel('file_edit'), '编辑文件');
  assert.equal(operationKindLabel('file_create'), '新建文件或目录');
  assert.equal(operationKindLabel('file_upload'), '上传文件');
  assert.equal(operationKindLabel('file_delete'), '删除文件或目录');
  assert.equal(operationKindLabel('file_move'), '移动或重命名');
  assert.equal(operationKindLabel('file_copy'), '复制文件');
  assert.equal(operationKindLabel('file_cut'), '剪切移动');
  assert.equal(operationKindLabel('file_copy_batch'), '批量复制文件');
  assert.equal(operationKindLabel('file_move_batch'), '批量剪切移动');
  assert.equal(operationKindLabel('file_transfer'), '文件传输');
  assert.equal(operationKindLabel('jvm_config'), 'JVM 配置更新');
  assert.equal(operationKindLabel('jvm_import'), 'JVM 配置导入');
  assert.equal(operationKindLabel('properties_update'), '配置文件更新');
  assert.equal(operationKindLabel('properties_raw'), '原始配置编辑');
  assert.equal(operationKindLabel('java_runtime'), 'Java 运行时配置');
});

test('file operation result codes, phases and outcome tones', () => {
  assert.equal(operationResultLabel('committed'), '已完成');
  assert.equal(operationResultLabel('batch_incomplete'), '批量部分失败');
  assert.equal(operationResultLabel('http_error'), '请求失败');
  assert.equal(operationResultLabel('durability_unknown'), '持久化状态待核实');
  assert.equal(operationResultLabel('audit_pending'), '审计待同步');

  assert.equal(operationPhaseLabel('executing'), '执行中');
  assert.equal(operationPhaseLabel('committed'), '已完成');
  assert.equal(operationPhaseLabel('started'), '开始处理');
  assert.equal(operationPhaseLabel('preflight'), '预检中');
  assert.equal(operationPhaseLabel('transferring'), '传输中');
  assert.equal(operationPhaseLabel('validating'), '校验中');
  assert.equal(operationPhaseLabel('outcome_unknown'), '结果待核实');
  assert.equal(operationResultLabel('outcome_unknown'), '结果待核实');

  assert.equal(
    operationOutcomeTone({ status: 'finished', phase: 'finished', result: { code: 'committed', payload: {}, item_results: [], issues: [] } }),
    'success',
  );
  assert.equal(
    operationOutcomeTone({ status: 'finished', phase: 'finished', result: { code: 'batch_incomplete', payload: {}, item_results: [], issues: [] } }),
    'warning',
  );
  assert.equal(
    operationOutcomeTone({ status: 'finished', phase: 'finished', result: { code: 'durability_unknown', payload: {}, item_results: [], issues: [] } }),
    'warning',
  );
  assert.equal(
    operationOutcomeTone({ status: 'finished', phase: 'finished', result: { code: 'http_error', payload: {}, item_results: [], issues: [] } }),
    'danger',
  );
});

test('file operation issue codes map to Chinese explanations', () => {
  assert.equal(issueCodeLabel('invalid_request'), '请求格式或参数无效');
  assert.equal(issueCodeLabel('path_read_only'), '路径只读或无写权限');
  assert.equal(issueCodeLabel('resource_not_found'), '文件或资源未找到');
  assert.equal(issueCodeLabel('transfer_timeout'), '文件传输超时');
  assert.equal(issueCodeLabel('state_or_revision_conflict'), '状态或版本冲突');
  assert.equal(issueCodeLabel('size_limit_exceeded'), '文件大小超出限制');
  assert.equal(issueCodeLabel('validation_failed'), '参数或路径校验失败');
  assert.equal(issueCodeLabel('revision_required'), '缺少版本号 (revision)');
  assert.equal(issueCodeLabel('capacity_exhausted'), '存储空间或配额不足');
  assert.equal(issueCodeLabel('durability_unknown'), '写入持久化状态待核实');
  assert.equal(issueCodeLabel('verify_executor_state'), '请核实操作状态');
  assert.equal(issueCodeLabel('request_rejected'), '请求被拒绝');
  assert.equal(issueCodeLabel('audit_pending'), '审计记录待写入');
  assert.equal(issueCodeLabel('event_write_failed'), '事件记录写入失败');
  assert.equal(issueCodeLabel('batch_incomplete'), '批量操作部分失败');
});

test('normalizeItemResult supports transfer item shape with source and destination', () => {
  const transferFile = normalizeItemResult({
    source: 'data/a.txt',
    destination: 'backup/a.txt',
    kind: 'file',
    status: 'completed',
  });
  assert.equal(isStructuredFileItem(transferFile), true);
  assert.equal(transferFile.file, 'data/a.txt');
  assert.equal(transferFile.source, 'data/a.txt');
  assert.equal(transferFile.destination, 'backup/a.txt');
  assert.equal(transferFile.kind, 'file');
  assert.equal(transferFile.statusLabel, '已完成');
  assert.equal(transferFile.statusTone, 'success');

  const transferDir = normalizeItemResult({
    source: 'config',
    destination: 'backup/config',
    kind: 'directory',
    status: 'directory',
  });
  assert.equal(isStructuredFileItem(transferDir), true);
  assert.equal(transferDir.statusLabel, '目录已完成');
  assert.equal(transferDir.statusTone, 'success');

  const conflictItem = normalizeItemResult({
    source: 'old.txt',
    destination: 'new.txt',
    status: 'conflict',
  });
  assert.equal(conflictItem.statusLabel, '存在冲突');
  assert.equal(conflictItem.statusTone, 'warning');

  const editItem = normalizeItemResult({
    path: 'server.properties',
    action: 'edit',
    status: 'committed',
  });
  assert.equal(editItem.actionLabel, '编辑');
  assert.equal(editItem.statusLabel, '已完成');
  assert.equal(editItem.statusTone, 'success');

  const unknownItem = normalizeItemResult({
    source: 'unknown.txt',
    status: 'outcome_unknown',
  });
  assert.equal(unknownItem.statusLabel, '结果待核实');
  assert.equal(unknownItem.statusTone, 'warning');

  const unknownRaw = normalizeItemResult('outcome_unknown');
  assert.equal(unknownRaw.statusLabel, '结果待核实');
  assert.equal(unknownRaw.statusTone, 'warning');
});

test('extractOperationFiles extracts single-file edit and move operations accurately', () => {
  const editOp = fakeOp({
    id: 'op-edit-1',
    kind: 'file_edit',
    status: 'finished',
    result: {
      code: 'succeeded',
      payload: {
        committed: true,
        summary: {
          action: 'edit',
          path: 'server.properties',
          bytes: 2048,
          label: '编辑文件',
          message: '编辑文件：已完成',
        },
      },
      item_results: [],
      issues: [],
    },
  });

  const editSummary = extractOperationFiles(editOp);
  assert.equal(editSummary.isFileOperation, true);
  assert.equal(editSummary.primaryPath, 'server.properties');
  assert.equal(editSummary.actionLabel, '编辑文件');
  assert.equal(editSummary.bytes, 2048);
  assert.equal(editSummary.totalCount, 1);
  assert.deepEqual(editSummary.files, ['server.properties']);
  assert.equal(editSummary.message, '编辑文件：已完成');

  const moveOp = fakeOp({
    id: 'op-move-1',
    kind: 'file_move',
    status: 'finished',
    result: {
      code: 'succeeded',
      payload: {
        summary: {
          action: 'move',
          path: 'data/old.txt',
          destination: 'data/new.txt',
          label: '重命名或移动',
          item_count: 1,
        },
      },
      item_results: [],
      issues: [],
    },
  });

  const moveSummary = extractOperationFiles(moveOp);
  assert.equal(moveSummary.isFileOperation, true);
  assert.equal(moveSummary.primaryPath, 'data/old.txt');
  assert.equal(moveSummary.destination, 'data/new.txt');
  assert.equal(moveSummary.actionLabel, '重命名或移动');
  assert.equal(moveSummary.totalCount, 1);
  assert.deepEqual(moveSummary.files, ['data/old.txt']);
});

test('extractOperationFiles extracts batch copy and cut/move operations with 64 cap honoring', () => {
  const batchCopyOp = fakeOp({
    id: 'op-copy-batch-1',
    kind: 'file_copy_batch',
    status: 'finished',
    result: {
      code: 'succeeded',
      payload: {
        completed: 64,
        skipped: 0,
        failed: 0,
        summary: {
          action: 'copy',
          label: '复制文件',
          destination: 'backups/v1',
          item_count: 80,
          item_result_count: 80,
          items_truncated: true,
          item_result_limit: 64,
          completed: 64,
          skipped: 0,
          failed: 0,
          message: '复制文件：已完成',
        },
      },
      item_results: [
        { source: 'mods/mod-a.jar', destination: 'backups/v1/mod-a.jar', kind: 'file', status: 'completed' },
        { source: 'mods/mod-b.jar', destination: 'backups/v1/mod-b.jar', kind: 'file', status: 'completed' },
        { source: 'config', destination: 'backups/v1/config', kind: 'directory', status: 'directory' },
      ],
      issues: [],
    },
  });

  const batchSummary = extractOperationFiles(batchCopyOp);
  assert.equal(batchSummary.isFileOperation, true);
  assert.equal(batchSummary.actionLabel, '复制文件');
  assert.equal(batchSummary.destination, 'backups/v1');
  assert.equal(batchSummary.totalCount, 80);
  assert.equal(batchSummary.truncated, true);
  assert.equal(batchSummary.itemLimit, 64);
  assert.equal(batchSummary.files.length, 3);
  assert.ok(batchSummary.files.includes('mods/mod-a.jar'));
  assert.ok(batchSummary.files.includes('mods/mod-b.jar'));
  assert.ok(batchSummary.files.includes('config'));
  assert.equal(batchSummary.items.length, 3);
  assert.equal(batchSummary.items[0].destination, 'backups/v1/mod-a.jar');

  const batchMoveOp = fakeOp({
    id: 'op-move-batch-1',
    kind: 'file_move_batch',
    status: 'finished',
    result: {
      code: 'succeeded',
      payload: {
        summary: {
          action: 'move',
          label: '剪切移动',
          destination: 'archive',
          item_count: 2,
          item_result_count: 2,
          items_truncated: false,
          item_result_limit: 64,
        },
      },
      item_results: [
        { source: 'logs/latest.log', destination: 'archive/latest.log', status: 'completed' },
        { source: 'logs/debug.log', destination: 'archive/debug.log', status: 'completed' },
      ],
      issues: [],
    },
  });

  const moveBatchSummary = extractOperationFiles(batchMoveOp);
  assert.equal(moveBatchSummary.isFileOperation, true);
  assert.equal(moveBatchSummary.actionLabel, '剪切移动');
  assert.equal(moveBatchSummary.destination, 'archive');
  assert.equal(moveBatchSummary.totalCount, 2);
  assert.equal(moveBatchSummary.truncated, false);
  assert.deepEqual(moveBatchSummary.files, ['logs/latest.log', 'logs/debug.log']);
});

test('extractOperationFiles extracts file arrays from changed_files and cascade_files', () => {
  const modOp = fakeOp({
    id: 'op-mod-1',
    kind: 'mod_disable_clients',
    status: 'finished',
    result: {
      code: 'succeeded',
      payload: {
        changed_files: ['mods/a.jar.disabled', 'mods/b.jar.disabled'],
        cascade_files: ['mods/c.jar.disabled'],
      },
      item_results: [],
      issues: [],
    },
  });

  const modSummary = extractOperationFiles(modOp);
  assert.equal(modSummary.isFileOperation, true);
  assert.equal(modSummary.totalCount, 3);
  assert.ok(modSummary.files.includes('mods/a.jar.disabled'));
  assert.ok(modSummary.files.includes('mods/b.jar.disabled'));
  assert.ok(modSummary.files.includes('mods/c.jar.disabled'));
});

test('mod installation history labels match the steps users can take', () => {
  assert.equal(operationKindLabel('mod_install_batch'), '添加模组');
  assert.equal(operationPhaseLabel('installing'), '安装中');
  assert.equal(operationPhaseLabel('publication_state_unknown'), '安装状态待核实');
  assert.equal(operationProgressUnit('files'), '个文件');
  assert.equal(normalizeItemResult({filename: 'example.jar', state: 'acquiring'}).statusLabel, '下载中');
  const target = {kind:'batch',batchId:'b',url:'/api/instances/srv/mods/additions/batches/b'};
  assert.equal(resolveResumeButtonLabel({status:'blocked',phase:'awaiting_files'},target), '补齐文件');
  assert.equal(resolveResumeButtonLabel({status:'running',phase:'acquiring'},target), '查看进度');
});
