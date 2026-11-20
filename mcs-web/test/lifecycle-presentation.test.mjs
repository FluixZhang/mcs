import test from 'node:test';
import assert from 'node:assert/strict';
import { lifecycleOperationSummary, lifecycleEventSummary, lifecycleResultSummary } from '../src/components/workspace/lifecyclePresentation.ts';
import { eventKindLabel } from '../src/components/workspace/EventVisual.ts';
import { operationKindLabel, operationPhaseLabel } from '../src/components/workspace/operationsTypes.ts';

test('immediate stop, delayed restart and daily restart are distinct in history', () => {
  assert.equal(operationKindLabel('lifecycle_stop'), '停止实例');
  assert.equal(operationKindLabel('lifecycle_restart'), '重启实例');
  assert.equal(operationPhaseLabel('countdown'), '倒计时中');
  const summary = (kind, context) => lifecycleOperationSummary({kind, context});
  assert.match(summary('lifecycle_stop', {delay_seconds:0, trigger:'manual'}), /手动触发 · 不使用倒计时/);
  assert.equal(summary('lifecycle_restart', {delay_seconds:10}), '倒计时：10 秒');
  assert.equal(summary('lifecycle_restart', {delay_seconds:300, trigger:'daily'}), '每日定时重启 · 倒计时：5 分钟');
});

test('only recorded facts are shown; unknown evidence remains available via existing fallbacks', () => {
  assert.equal(eventKindLabel('lifecycle_announcement'), '倒计时提醒');
  assert.equal(lifecycleEventSummary({kind:'lifecycle_announcement', details:{remaining_seconds:30}}), '记录时剩余 30 秒');
  for (const value of [null, -1, '30', {}, 0.1, Infinity]) {
    assert.equal(lifecycleEventSummary({kind:'lifecycle_announcement', details:{remaining_seconds:value}}), '');
  }
  assert.equal(lifecycleOperationSummary({kind:'other', context:{delay_seconds:10}}), '');
  assert.equal(lifecycleEventSummary({kind:'other', details:{remaining_seconds:0}}), '');
  assert.equal(eventKindLabel('future_event'), 'future_event');
});


test('terminal summaries explain the recorded outcome rather than inferring it from a timer', () => {
  const explain = (code, payload, kind = 'lifecycle_restart') => lifecycleResultSummary({kind, result:{code, payload}});
  assert.match(explain('failed', {phase:'starting'}), /重新启动阶段失败/);
  assert.match(explain('interrupted', {reason:'supervisor_restarted'}), /未恢复/);
  assert.match(explain('interrupted', {reason:'supervisor_shutdown'}), /已中断/);
  assert.match(explain('succeeded', {}, 'lifecycle_stop'), /正常停止/);
  assert.equal(explain('future_outcome', {}), '');
  assert.equal(explain('succeeded', {}, 'run'), '');
});
