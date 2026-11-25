import test from 'node:test';
import assert from 'node:assert/strict';
import { candidates, maintainedMcVersion, needsCatalog, submit } from '../src/components/admin/bridgeValidation.ts';

const target = { mc_version: '1.20.4', loader: 'neoforge', loader_version: '20.4.237' };
const artifact = (id, mc, builds, loader = 'neoforge') => ({ artifact_id: id, file: `${id}.jar`, loader, mc_versions: [mc], loader_versions: builds });

test('both historic and newer numeric MC releases appear in the validation selector', () => {
  assert.deepEqual(['1.7.10', '1.20.1', '26.1', '1.20.2-rc1', '>=1.21', '1..2'].filter(maintainedMcVersion), ['1.7.10', '1.20.1', '26.1']);
});

test('rank manifest hints for the target; prioritize same-MC earlier builds ahead of other experiments', () => {
  const choices = candidates([
    artifact('excluded', '1.20.4', ['20.4.237'], 'forge'),
    artifact('undeclared-mc', '1.21', ['20.4.237']),
    artifact('older', '1.20.4', ['20.4.20']),
    artifact('declared-range', '>=1.20 <1.21', ['>20.4.19 <=20.4.237.0']),
    artifact('exact-pin', '1.20.4', ['20.4.237']),
    artifact('newer', '1.20.4', ['>20.4.237']),
  ], target);
  assert.deepEqual(choices.map(c => [c.artifact.artifact_id, c.rank]), [
    ['exact-pin', 3], ['declared-range', 2], ['older', 1], ['newer', 0], ['undeclared-mc', -1],
  ]);
  assert.ok(choices.every(c => c.reason));
});
test('a wildcard allows validation of an unlisted build without promising installation', () => {
  const choices = candidates([artifact('match', '1.20.4', ['*']), artifact('other-mc', '1.21', ['*'])], { ...target, loader_version: '20.4.900-beta' });
  assert.equal(choices[0].artifact.artifact_id, 'match');
  assert.match(choices[0].reason, /实测通过后才能安装/);
  assert.equal(choices[1].rank, -1);
});

test('unrecognized prerelease rules do not silently turn into recommended stable builds', () => {
  const choices = candidates([artifact('beta', '1.20.4', ['>=20.4.237-beta'])], target);
  assert.equal(choices[0].rank, 0);
});

test('for .129 prefer the .128 build over .71, then newest Bridge revision, never cross-MC', () => {
  const mc = '26.1.2', t = { ...target, mc_version: mc, loader_version: mc + '.129' };
  const at = (id, build, bridge_version) => ({ ...artifact(id, mc, [mc + '.' + build]), bridge_version });
  const choices = candidates([
    at('a-first', 71, '1.0.0'), at('b-older', 128, '0.1.9'), at('z-best', 128, '0.1.20'),
    artifact('other-MC', '26.2', [t.loader_version]), at('future', 131, '0.1.20'),
  ], t);
  assert.deepEqual(choices.map(c => c.artifact.artifact_id), ['z-best', 'b-older', 'a-first', 'future', 'other-MC']);
  assert.match(choices[0].reason, /26\.1\.2\.128/);
  assert.ok(choices[0].rank > 0 && choices.at(-1).rank < 0);
});

test('activity performs lightweight updates until a reconciliation boundary', () => {
  const run = { id: 'a', status: 'running' }, job = { id: 's', status: 'running' };
  const catalog = { runs: [run], sync_jobs: [job] };
  assert.ok(!needsCatalog(catalog, { run: { ...run, log_tail: 'more logs' }, sync_jobs: [job] }));
  assert.ok(needsCatalog(catalog, { run: { ...run, status: 'partial' }, sync_jobs: [job] }));
  assert.ok(needsCatalog(catalog, { run: { ...run, id: 'b' }, sync_jobs: [job] }));
  assert.ok(needsCatalog(catalog, { run, sync_jobs: [{ ...job, status: 'completed' }] }));
});

test('both lab mutations explicitly send the request header and JSON body', async t => {
  const fetch = t.mock.method(globalThis, 'fetch', async () => new Response(null, { status: 202 }));
  for (const [action, body] of [['sync', { mc_version: target.mc_version }], ['verify', { ...target, artifact_id: 'selected' }]]) {
    await submit(action, body);
    const [url, options] = fetch.mock.calls.at(-1).arguments;
    assert.equal(url, '/api/admin/bridge-validation/' + action);
    assert.equal(options.method, 'POST');
    assert.equal(new Headers(options.headers).get('X-MCS-Request'), '1');
    assert.deepEqual(JSON.parse(options.body), body);
  }
});
