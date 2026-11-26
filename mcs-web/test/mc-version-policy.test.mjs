import test from 'node:test';
import assert from 'node:assert/strict';
import {
  MIN_SUPPORTED_MC_VERSION,
  compareMcVersionsDesc,
  evaluateMcVersion,
  isReleaseMcVersion,
  isSupportedMcVersion,
  partitionMcVersions,
} from '../src/utils/mc-version-policy.ts';

test('MIN_SUPPORTED_MC_VERSION is 1.20', () => {
  assert.equal(MIN_SUPPORTED_MC_VERSION, '1.20');
});

test('isReleaseMcVersion accepts canonical numeric releases and rejects snapshots/ranges/malformed', () => {
  for (const ok of ['1.7.10', '1.20', '1.20.1', '1.20.2', '1.21.11', '26.1', '26.1.2', '26.3']) {
    assert.equal(isReleaseMcVersion(ok), true, `expected release: ${ok}`);
  }
  for (const bad of ['', '   ', '25w02a', '1.20.2-rc1', '26.1-snapshot-1', '>=1.21', '1..2', '1', 'v1.21', '1.20.2 '.repeat(10)]) {
    assert.equal(isReleaseMcVersion(bad), false, `expected non-release: ${bad}`);
  }
});

test('isSupportedMcVersion enforces >= 1.20 and 26.x+, and honors backend override', () => {
  for (const supported of ['1.20', '1.20.1', '1.20.2', '1.20.4', '1.20.6', '1.21', '1.21.1', '1.21.11', '26.1', '26.1.2', '26.3', '27.0']) {
    assert.equal(isSupportedMcVersion(supported), true, `expected supported: ${supported}`);
  }
  for (const historical of ['1.19.4', '1.19', '1.18.2', '1.16.5', '1.12.2', '1.7.10', '1.20.2-rc1', '25w02a', '']) {
    assert.equal(isSupportedMcVersion(historical), false, `expected unsupported: ${historical}`);
  }
  // Authoritative backend hint wins
  assert.equal(isSupportedMcVersion('25w02a', true), true);
  assert.equal(isSupportedMcVersion('1.21.4', false), false);
});

test('compareMcVersionsDesc orders 26.x ahead of 1.21.x ahead of 1.20.x ahead of legacy releases', () => {
  const unsorted = ['1.7.10', '1.20.1', '1.21.4', '26.1', '1.20.2', '1.21', '26.1.2', '1.21.11', '26.3', '1.20'];
  const sorted = [...unsorted].sort(compareMcVersionsDesc);
  assert.deepEqual(sorted, ['26.3', '26.1.2', '26.1', '1.21.11', '1.21.4', '1.21', '1.20.2', '1.20.1', '1.20', '1.7.10']);
});

test('partitionMcVersions splits items into supported and historical preserving order', () => {
  const rows = [
    { id: '26.3' },
    { id: '1.21.4' },
    { id: '1.20' },
    { id: '1.19.4' },
    { id: '1.12.2' },
    { id: '25w02a', supported: true },
  ];
  const { supported, historical } = partitionMcVersions(
    rows,
    (r) => r.id,
    (r) => r.supported,
  );
  assert.deepEqual(supported.map((r) => r.id), ['26.3', '1.21.4', '1.20', '25w02a']);
  assert.deepEqual(historical.map((r) => r.id), ['1.19.4', '1.12.2']);
});

test('evaluateMcVersion produces structured evaluation for supported and legacy versions', () => {
  const ok = evaluateMcVersion('1.20');
  assert.equal(ok.supported, true);
  assert.equal(ok.tier, 'supported');
  assert.equal(ok.bridge_supported, true);
  assert.equal(ok.validation_supported, true);
  assert.equal(ok.reason_code, null);

  const legacy = evaluateMcVersion('1.19.4');
  assert.equal(legacy.supported, false);
  assert.equal(legacy.tier, 'historical_unsupported');
  assert.equal(legacy.bridge_supported, false);
  assert.equal(legacy.validation_supported, false);
  assert.equal(legacy.min_supported_version, '1.20');
  assert.equal(legacy.reason_code, 'mc_below_min_supported');
  assert.ok(legacy.reason && legacy.reason.includes('1.20'));
});
