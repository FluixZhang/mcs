import test from 'node:test';
import assert from 'node:assert/strict';
import { groupBridgeArtifacts } from '../src/components/workspace/bridgeArtifactList.ts';

const artifact = (id, version, ...specs) => ({ artifact_id: id, bridge_version: version, mc_versions: specs });
const artifacts = [
  artifact('legacy', '0.1.11', '>=1.18 <1.20'),
  artifact('exact', '0.1.9', '1.20.0'),
  artifact('range', '0.1.10', '1.7.10', '>=1.20 <1.20.6'),
  artifact('future', '0.1.100', '>=26.1'),
];

test('partitions exact and ranged MC matches, newest bridge first within each group', () => {
  const { current, other } = groupBridgeArtifacts(artifacts, '1.20');
  assert.deepEqual(current.map(a => a.artifact_id), ['range', 'exact']);
  assert.deepEqual(other.map(a => a.artifact_id), ['future', 'legacy']);
});

test('unknown or unsupported MC leaves all builds available in the other group', () => {
  for (const mc of ['', 'snapshot', '1.20.6']) {
    const { current, other } = groupBridgeArtifacts(artifacts, mc);
    assert.equal(current.length, 0);
    assert.equal(other.length, artifacts.length);
  }
});
