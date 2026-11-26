import test from 'node:test';
import assert from 'node:assert/strict';
import {
  candidates,
  cleanupLabStorage,
  maintainedMcVersion,
  needsCatalog,
  readMcVersions,
  submit,
  updateLabConfig,
} from '../src/components/admin/bridgeValidation.ts';

const target = { mc_version: '1.20.4', loader: 'neoforge', loader_version: '20.4.237' };
const artifact = (id, mc, builds, loader = 'neoforge') => ({
  artifact_id: id,
  file: `${id}.jar`,
  loader,
  mc_versions: [mc],
  loader_versions: builds,
});

test('bridge validation strictly allows >= 1.20 and 26.x+ numeric releases only', () => {
  assert.deepEqual(
    ['1.7.10', '1.19.4', '1.20', '1.20.1', '1.20.2', '1.21.4', '26.1', '26.3', '1.20.2-rc1', '>=1.21', '1..2'].filter(
      maintainedMcVersion,
    ),
    ['1.20', '1.20.1', '1.20.2', '1.21.4', '26.1', '26.3'],
  );
});

test('rank manifest hints for the target; prioritize same-MC earlier builds ahead of other experiments', () => {
  const choices = candidates(
    [
      artifact('excluded', '1.20.4', ['20.4.237'], 'forge'),
      artifact('undeclared-mc', '1.21', ['20.4.237']),
      artifact('older', '1.20.4', ['20.4.20']),
      artifact('declared-range', '>=1.20 <1.21', ['>20.4.19 <=20.4.237.0']),
      artifact('exact-pin', '1.20.4', ['20.4.237']),
      artifact('newer', '1.20.4', ['>20.4.237']),
    ],
    target,
  );
  assert.deepEqual(
    choices.map(c => [c.artifact.artifact_id, c.rank]),
    [
      ['exact-pin', 3],
      ['declared-range', 2],
      ['older', 1],
      ['newer', 0],
      ['undeclared-mc', -1],
    ],
  );
  assert.ok(choices.every(c => c.reason));
});

test('a wildcard allows validation of an unlisted build without promising installation', () => {
  const choices = candidates(
    [artifact('match', '1.20.4', ['*']), artifact('other-mc', '1.21', ['*'])],
    { ...target, loader_version: '20.4.900-beta' },
  );
  assert.equal(choices[0].artifact.artifact_id, 'match');
  assert.match(choices[0].reason, /实测通过后才可安装/);
  assert.equal(choices[1].rank, -1);
});

test('unrecognized prerelease rules do not silently turn into recommended stable builds', () => {
  const choices = candidates([artifact('beta', '1.20.4', ['>=20.4.237-beta'])], target);
  assert.equal(choices[0].rank, 0);
});

test('for .129 prefer the .128 build over .71, then newest Bridge revision, never cross-MC', () => {
  const mc = '26.1.2';
  const t = { ...target, mc_version: mc, loader_version: mc + '.129' };
  const at = (id, build, bridge_version) => ({ ...artifact(id, mc, [mc + '.' + build]), bridge_version });
  const choices = candidates(
    [
      at('a-first', 71, '1.0.0'),
      at('b-older', 128, '0.1.9'),
      at('z-best', 128, '0.1.20'),
      artifact('other-MC', '26.2', [t.loader_version]),
      at('future', 131, '0.1.20'),
    ],
    t,
  );
  assert.deepEqual(
    choices.map(c => c.artifact.artifact_id),
    ['z-best', 'b-older', 'a-first', 'future', 'other-MC'],
  );
  assert.match(choices[0].reason, /26\.1\.2\.128/);
  assert.ok(choices[0].rank > 0 && choices.at(-1).rank < 0);
});

test('activity performs lightweight updates until a reconciliation boundary (including optimistic matches)', () => {
  const run = { id: 'a', status: 'running' };
  const job = { id: 's', status: 'running' };
  const match = { id: 'm', status: 'running', matched: 1, optimistic_matched: 0 };
  const catalog = { runs: [run], sync_jobs: [job], auto_match_jobs: [match] };
  assert.ok(!needsCatalog(catalog, { run: { ...run, log_tail: 'more logs' }, sync_jobs: [job], auto_match_jobs: [match] }));
  assert.ok(needsCatalog(catalog, { run: { ...run, status: 'partial' }, sync_jobs: [job], auto_match_jobs: [match] }));
  assert.ok(needsCatalog(catalog, { run: { ...run, id: 'b' }, sync_jobs: [job], auto_match_jobs: [match] }));
  assert.ok(needsCatalog(catalog, { run, sync_jobs: [{ ...job, status: 'completed' }], auto_match_jobs: [match] }));
  assert.ok(needsCatalog(catalog, { run, sync_jobs: [job], auto_match_jobs: [{ ...match, optimistic_matched: 3 }] }));
});

test('readMcVersions accepts both structured policy response and legacy array, strictly filtering < 1.20', async t => {
  const ctrl = new AbortController();
  const mockFetch = t.mock.method(globalThis, 'fetch', async () =>
    new Response(
      JSON.stringify({
        versions: [
          { id: '1.19.4', type: 'release', supported: false },
          { id: '1.20', type: 'release', supported: true },
          { id: '26.1', type: 'release', supported: true },
          { id: '25w02a', type: 'snapshot', supported: false },
        ],
        policy: { min_mc_version: '1.20', supported_schemes: ['1.20+', '26.x+'] },
        historical_count: 1,
      }),
      { status: 200, headers: { 'Content-Type': 'application/json' } },
    ),
  );
  assert.deepEqual(await readMcVersions(ctrl.signal), ['26.1', '1.20']);
  assert.equal(mockFetch.mock.calls[0].arguments[0], '/api/mc/versions?include_historical=false');

  mockFetch.mock.mockImplementationOnce(async () =>
    new Response(
      JSON.stringify([
        { id: '1.19.4', type: 'release' },
        { id: '1.21.1', type: 'release' },
      ]),
      { status: 200, headers: { 'Content-Type': 'application/json' } },
    ),
  );
  assert.deepEqual(await readMcVersions(ctrl.signal), ['1.21.1']);
});

test('lab mutations send X-MCS-Request header and exact contract payloads', async t => {
  const fetchMock = t.mock.method(globalThis, 'fetch', async () =>
    new Response(JSON.stringify({}), { status: 202, headers: { 'Content-Type': 'application/json' } }),
  );
  for (const [action, body] of [
    ['sync', { scope: 'all' }],
    ['verify', { ...target, artifact_id: 'selected' }],
    ['auto-match', { scope: 'all', optimistic_minor_match: true, stop_on_unmatched: true, max_candidates: 2, seed_cleanup_policy: 'after_target' }],
  ]) {
    await submit(action, body);
    const [url, options] = fetchMock.mock.calls.at(-1).arguments;
    assert.equal(url, '/api/admin/bridge-validation/' + action);
    assert.equal(options.method, 'POST');
    assert.equal(new Headers(options.headers).get('X-MCS-Request'), '1');
    assert.deepEqual(JSON.parse(options.body), body);
  }

  await updateLabConfig({ optimistic_minor_match_default: true, seed_cleanup_policy: 'after_job' });
  const [cfgUrl, cfgOpts] = fetchMock.mock.calls.at(-1).arguments;
  assert.equal(cfgUrl, '/api/admin/bridge-validation/config');
  assert.equal(cfgOpts.method, 'PUT');
  assert.equal(new Headers(cfgOpts.headers).get('X-MCS-Request'), '1');

  await cleanupLabStorage({ scope: 'seeds' });
  const [cleanUrl, cleanOpts] = fetchMock.mock.calls.at(-1).arguments;
  assert.equal(cleanUrl, '/api/admin/bridge-validation/storage/cleanup');
  assert.equal(cleanOpts.method, 'POST');
  assert.deepEqual(JSON.parse(cleanOpts.body), { scope: 'seeds' });
});
