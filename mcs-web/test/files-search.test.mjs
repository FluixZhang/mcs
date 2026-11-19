import test from 'node:test';
import assert from 'node:assert/strict';
import { buildSearchPayload, resolveSearchHitAction } from '../src/components/workspace/files/api.ts';

test('buildSearchPayload returns null when both query and include are empty or whitespace', () => {
  assert.equal(buildSearchPayload('', '', false), null);
  assert.equal(buildSearchPayload('   ', '  \t ', true), null);
});

test('buildSearchPayload searches content without path when query is non-empty', () => {
  const payload = buildSearchPayload('server-port', ' config/**/*.properties ', true);
  assert.deepEqual(payload, {
    query: 'server-port',
    mode: 'content',
    include: 'config/**/*.properties',
    include_logs: true,
  });
  assert.equal('path' in payload, false);
});

test('buildSearchPayload normalizes whitespace-only query with include to empty query path search', () => {
  const payload = buildSearchPayload('   ', ' *.toml, config/** ', false);
  assert.deepEqual(payload, {
    query: '',
    mode: 'content',
    include: '*.toml, config/**',
    include_logs: false,
  });
  assert.equal('path' in payload, false);
});

test('resolveSearchHitAction opens directory hits as directory navigation', () => {
  assert.deepEqual(
    resolveSearchHitAction({ path: 'config/sub', kind: 'directory' }),
    { type: 'directory', path: 'config/sub' },
  );
});

test('resolveSearchHitAction opens content hits with line in text viewer regardless of default viewer', () => {
  assert.deepEqual(
    resolveSearchHitAction({ path: 'data/custom.unknown', kind: 'file', line: 42, snippet: 'hello' }),
    { type: 'file', path: 'data/custom.unknown', line: 42, targetMode: 'text' },
  );
  assert.deepEqual(
    resolveSearchHitAction({ path: 'logs/latest.log', kind: 'file', line: 1, snippet: 'start' }),
    { type: 'file', path: 'logs/latest.log', line: 1, targetMode: 'text' },
  );
});

test('resolveSearchHitAction opens pure path file hits using default viewer (no targetMode)', () => {
  assert.deepEqual(
    resolveSearchHitAction({ path: 'world/level.dat', kind: 'file' }),
    { type: 'file', path: 'world/level.dat', line: 1, targetMode: undefined },
  );
});
