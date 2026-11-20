import test from 'node:test';
import assert from 'node:assert/strict';
import { messageTextRuns, safeMessageColor } from '../src/components/workspace/gameMessages/richText.ts';
import { messageDisplayText, messageLine, MESSAGE_CAPABILITIES, messageEndpoint, messageViewRun, messageRequest, messageRows, messageSendError, mergeMessageRows, parseMessageConfig, parseMessageSnapshot } from '../src/components/workspace/gameMessages/messageApi.ts';

test('game messages render Minecraft styles with inherited and explicit false values', () => {
  assert.deepEqual(messageTextRuns({ text: '你好', color: 'gold', bold: true, extra: [{ text: '世界', bold: false, italic: true }] }), [
    { text: '你好', color: '#ffaa00', bold: true },
    { text: '世界', color: '#ffaa00', bold: false, italic: true },
  ]);
});

test('game messages keep HTML literal and discard command, hover and unsafe CSS payloads', () => {
  const payload = '<img src=x onerror=alert(1)>';
  assert.deepEqual(messageTextRuns({ text: payload, color: 'url(javascript:alert(1))', clickEvent: { action: 'run_command', value: '/op x' }, hoverEvent: { action: 'show_text', value: payload } }), [{ text: payload }]);
  assert.equal(safeMessageColor('red; background:url(https://example.com)'), undefined);
  assert.equal(safeMessageColor('constructor'), undefined);
  assert.equal(safeMessageColor('#aBcD09'), '#aBcD09');
});

test('game messages support legacy formatting and reset without obfuscation', () => {
  assert.deepEqual(messageTextRuns('§a绿§l粗§r正常§k文字'), [
    { text: '绿', color: '#55ff55' }, { text: '粗', color: '#55ff55', bold: true }, { text: '正常' }, { text: '文字' },
  ]);
});

test('game messages keep all JSON-looking strings literal and only format structured objects', () => {
  assert.deepEqual(messageTextRuns('{"text":"消息","underlined":true}'), [{ text: '{"text":"消息","underlined":true}' }]);
  assert.deepEqual(messageTextRuns({ text: '消息', underlined: true }), [{ text: '消息', underlined: true }]);
  assert.deepEqual(messageTextRuns('{bad'), [{ text: '{bad' }]);
  assert.deepEqual(messageTextRuns(null, '纯文本后备'), [{ text: '纯文本后备' }]);
});

test('game message rich components have depth, node and text bounds', () => {
  const deep = { text: 'start' }; let cursor = deep;
  for (let i = 0; i < 100; i++) { const next = { text: 'x' }; cursor.extra = [next]; cursor = next; }
  assert.ok(messageTextRuns(deep).length <= 33);
  assert.ok(messageTextRuns(Array(10000).fill('x')).length <= 2048);
  assert.equal(messageTextRuns('x'.repeat(100000)).map(run => run.text).join('').length, 32768);
});

test('untranslated components remain readable without evaluating selector/NBT payloads', () => {
  assert.equal(messageTextRuns({ translate: 'chat.type.text', with: ['玩家', '你好'] }).map(run => run.text).join(''), 'chat.type.text 玩家 你好');
  assert.deepEqual(messageTextRuns({ selector: '@a', nbt: 'secret', interpret: true }, '后备'), [{ text: '后备' }]);
});

function snapshot(run = 'run-1') {
  return { instance_id: 'server', run_id: run, next_after: 1,
    status: { connected: true, supported: true, run_id: run, dropped: 0, storage_failed: false },
    batches: [{ run_id: run, sequence: 1, dropped: 0, messages: [{ type: 'chat', timestamp_ms: 100, text: '你好', player_name: 'Alex' }] }],
  };
}

test('message snapshots enforce instance/run identity, bounded batches and monotonic sequence', () => {
  const valid = snapshot();
  assert.equal(parseMessageSnapshot(valid, 'server', null), valid);
  assert.equal(parseMessageSnapshot(valid, 'server', 'run-1'), valid);
  assert.throws(() => parseMessageSnapshot(valid, 'other', null));
  assert.throws(() => parseMessageSnapshot(valid, 'server', 'run-2'));
  assert.throws(() => parseMessageSnapshot({ ...valid, next_after: 0 }, 'server', null));
  assert.throws(() => parseMessageSnapshot({ ...valid, batches: [...valid.batches, ...valid.batches] }, 'server', null));
  assert.throws(() => parseMessageSnapshot({ ...valid, batches: [{ ...valid.batches[0], run_id: 'wrong' }] }, 'server', null));
  assert.throws(() => parseMessageSnapshot({ ...valid, batches: [{ ...valid.batches[0], messages: Array(257).fill(valid.batches[0].messages[0]) }] }, 'server', null));
  assert.throws(() => parseMessageSnapshot({ ...valid, status: { ...valid.status, supported: 'yes' } }, 'server', null));
});

test('message rows deduplicate reconnect replay and preserve identical text from different runs', () => {
  const first = messageRows(snapshot('run-1').batches);
  const second = messageRows(snapshot('run-2').batches);
  assert.deepEqual(mergeMessageRows(first, first), first);
  assert.equal(mergeMessageRows(first, second).length, 2);
  assert.deepEqual(mergeMessageRows(first, second, 1), second);
  const many = Array.from({ length: 1500 }, (_, index) => ({ ...first[0], key: String(index) }));
  assert.equal(mergeMessageRows([], many).length, 1000);
  assert.equal(mergeMessageRows([], many)[0].key, '500');
});

test('say input validates Unicode character count and disallows control-character command injection', () => {
  assert.equal(messageSendError('/stop'), null);
  assert.equal(messageSendError('😀'.repeat(996)), null);
  assert.notEqual(messageSendError('😀'.repeat(997)), null);
  for (const input of ['', '  ', 'hello\nstop', 'hello\rstop', '\u0000', '\u001b', '\u0085']) assert.notEqual(messageSendError(input), null);
});

test('message config accepts backend boundaries and rejects invalid or fractional values', () => {
  assert.deepEqual(parseMessageConfig({ retention_runs: 1, max_total_bytes: 1048576, batch_interval_ms: 50 }), { retention_runs: 1, max_total_bytes: 1048576, batch_interval_ms: 50 });
  assert.doesNotThrow(() => parseMessageConfig({ retention_runs: 500, max_total_bytes: 1073741824, batch_interval_ms: 5000 }));
  assert.doesNotThrow(() => parseMessageConfig({ retention_runs: 10, max_total_bytes: 104857600, batch_interval_ms: 250 }));
  for (const config of [null, {}, { retention_runs: 0, max_total_bytes: 1048576, batch_interval_ms: 50 }, { retention_runs: 1.5, max_total_bytes: 1048576, batch_interval_ms: 50 }, { retention_runs: 1, max_total_bytes: 1073741825, batch_interval_ms: 50 }, { retention_runs: 1, max_total_bytes: 1048575, batch_interval_ms: 50 }, { retention_runs: 1, max_total_bytes: 1048576, batch_interval_ms: 49 }, { retention_runs: 1, max_run_bytes: 1048576, batch_interval_ms: 50 }]) assert.throws(() => parseMessageConfig(config));
});

test('legacy panel entries are hidden without changing replay keys or cursors', () => {
  assert.equal(messageEndpoint('a/b'), '/api/instances/a%2Fb/messages');
  const value = snapshot();
  value.status.capabilities = ['events', 'event_player_join', 'event_player_leave'];
  value.batches[0].messages[0].source = 'panel_accepted';
  value.batches[0].messages.push({ ...value.batches[0].messages[0], source: 'server' });
  const parsed = parseMessageSnapshot(value, 'server', null);
  assert.deepEqual(MESSAGE_CAPABILITIES.filter(([key]) => parsed.status.capabilities.includes(key)).map(([, label]) => label), ['加入', '离开']);
  const rows = messageRows(parsed.batches);
  assert.deepEqual(rows.map(row => [row.source, row.key]), [['server', 'run-1:1:1']]);
  value.status.capabilities = [123];
  assert.throws(() => parseMessageSnapshot(value, 'server', null));
});

test('Bridge legacy details are typed, bounded and source-gated with literal plain-text fallback', () => {
  const base = { type: 'death', timestamp_ms: 1, text: 'plain', source: 'bridge', details: { message_legacy: '§c死亡' } };
  assert.equal(messageDisplayText(base), '§c死亡');
  assert.equal(messageDisplayText({ ...base, type: 'chat' }), '§c死亡');
  assert.equal(messageDisplayText({ ...base, source: 'panel_accepted' }), 'plain');
  assert.equal(messageDisplayText({ ...base, details: { message_legacy: { text: 'wrong type' } } }), 'plain');
  assert.equal(messageDisplayText({ ...base, details: { message_legacy: 'x'.repeat(4097) } }), 'plain');
  assert.equal(messageDisplayText({ ...base, details: { message_legacy: '' } }), 'plain');
  const advancement = { ...base, type: 'advancement', details: { title_legacy: '§a进度', description_legacy: '§l描述', description: '描述' } };
  assert.equal(messageDisplayText(advancement), '§a进度');
  for (const source of ['bridge', 'panel_accepted']) {
    const text = '{"text":"不能伪造富文本","bold":true}';
    assert.deepEqual(messageTextRuns(messageDisplayText({ ...base, type: 'chat', source, details: null, text })), [{ text }]);
  }
});

test('system death fallback and chat prefixes use record source, not player name or details', () => {
  const event = { type: 'chat', source: 'bridge', player_name: 'Server', text: 'hello', timestamp_ms: 1, details: { source: 'server' } };
  assert.equal(messageLine(event).prefix, '[Server] ');
  assert.equal(messageLine({ ...event, source: 'server', player_name: undefined }).prefix, '[Server]: ');
  assert.deepEqual(messageLine({ ...event, type: 'death', player_name: 'Alex', text: ' ' }), {
    prefix: '[系统]: ', body: 'Alex died', suffix: '',
  });
});

test('advancement line prefers rich title and description; a missing title falls back to the ID', () => {
  const event = { type: 'advancement', source: 'bridge', timestamp_ms: 1, player_name: 'Alex', text: '',
    details: { title_legacy: '§6石器时代', title: '石器时代', description_legacy: '§a挖掘圆石', description: '挖掘圆石', advancement_id: 'minecraft:story/mine_stone' } };
  assert.deepEqual(messageLine(event), { prefix: '[Alex]达成成就:[', body: '§6石器时代', suffix: ']', description: '§a挖掘圆石' });
  assert.deepEqual(messageLine({ ...event, details: { advancement_id: event.details.advancement_id } }), {
    prefix: '[Alex]达成成就:[', body: 'minecraft:story/mine_stone', suffix: ']', description: null,
  });
});

test('message requests include credentials and mutation payload; errors are Chinese without server body leakage', async () => {
  const originalFetch = globalThis.fetch;
  try {
    let captured;
    globalThis.fetch = async (url, init) => { captured = { url, init }; return new Response('{"accepted":true}', { status: 200 }); };
    assert.deepEqual(await messageRequest('/api/instances/server/messages', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ message: '/stop' }) }), { accepted: true });
    assert.equal(captured.init.credentials, 'include');
    assert.equal(captured.init.headers.get('X-MCS-Request'), '1');
    assert.equal(captured.init.headers.get('Content-Type'), 'application/json');
    assert.deepEqual(JSON.parse(captured.init.body), { message: '/stop' });
    await messageRequest('/api/instances/server/messages/config', { method: 'PUT', body: '{}' });
    assert.equal(captured.init.headers.get('X-MCS-Request'), '1');
    for (const status of [400, 401, 403, 404, 409, 413, 503]) {
      globalThis.fetch = async () => new Response('secret-server-detail', { status });
      await assert.rejects(messageRequest('/test'), error => /[\u4e00-\u9fff]/u.test(error.message) && !error.message.includes('secret-server-detail'));
    }
    globalThis.fetch = async () => { throw new Error('Failed to fetch'); };
    await assert.rejects(messageRequest('/test'), /无法连接游戏消息服务/);
    globalThis.fetch = async () => new Response('not JSON', { status: 200 });
    await assert.rejects(messageRequest('/test'), /无效数据/);
  } finally { globalThis.fetch = originalFetch; }
});


test('automatic view follows lifecycle while an explicit archive remains pinned', () => {
  const runs = [{run_id:'latest',size_bytes:0}, {run_id:'old',size_bytes:512}];
  assert.equal(messageViewRun(true, null, runs), null);
  assert.equal(messageViewRun(false, null, []), undefined);
  assert.equal(messageViewRun(false, null, runs), 'latest');
  for (const running of [true, false]) assert.equal(messageViewRun(running, 'old', runs), 'old');
});
