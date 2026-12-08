import test from 'node:test';
import assert from 'node:assert/strict';
import { coords, projection } from '../src/components/workspace/world/geometry.ts';
import {
  decodeRegionCoverage,
  fitRegionsCamera,
  maskPath,
  regionExtent,
  visibleRegionBounds,
} from '../src/components/workspace/world/occupancy.ts';

test('negative block, chunk, region and header slot use floor division', () => {
  assert.deepEqual(coords({ x: -0.01, z: -0.01 }), {
    x: -1,
    z: -1,
    cx: -1,
    cz: -1,
    rx: -1,
    rz: -1,
    slot: 1023,
  });
  assert.equal(coords({ x: -512, z: -512 }).slot, 0);
  assert.equal(coords({ x: 16, z: 32 }).slot, 65);
});
test('squaremap addresses signed tiles at native zoom, with Z increasing down', () => {
  const g = projection({ x: 0, z: 0, zoom: 4 }, 4, 512, 512);
  assert.deepEqual(
    g.tiles.map(({ x, z }) => [x, z]),
    [
      [-1, -1],
      [0, -1],
      [-1, 0],
      [0, 0],
    ],
  );
  assert.deepEqual(g.world(255, 255), { x: -1, z: -1 });
  assert.deepEqual(g.pixel({ x: 256, z: 256 }), { x: 512, y: 512 });
  assert.deepEqual(g.tiles[0].pos, { x: -256, y: -256 });
});
test('below native zoom one tile covers several regions, and extra zoom reuses native tiles', () => {
  const low = projection({ x: 512, z: 512, zoom: 3 }, 4, 512, 512);
  assert.equal(low.native, 3);
  assert.equal(low.tiles.length, 1);
  assert.deepEqual(low.world(0, 0), { x: 0, z: 0 });
  const high = projection({ x: 128, z: 128, zoom: 6 }, 4, 512, 512);
  assert.equal(high.native, 4);
  assert.equal(high.size, 2048);
  assert.equal(high.tiles.length, 1);
  assert.deepEqual(high.world(256, 256), { x: 128, z: 128 });
});
test('occupancy uses little bit order per byte, and groups chunk runs on individual rows', () => {
  assert.equal(maskPath('00'.repeat(128)), '');
  assert.equal(maskPath('03' + '00'.repeat(126) + '80'), 'M0 0h32v16h-32zM496 496h16v16h-16z');
  assert.equal(maskPath('ff'.repeat(128)).split('M').length - 1, 32);
  assert.throws(() => maskPath('11'));
  assert.throws(() => maskPath('x'.repeat(256)));
});
test('visibleRegionBounds covers full viewport without central cap and fitRegionsCamera frames extent', () => {
  const b = visibleRegionBounds(-2048, -1024, 1024, 640, 1 / 16);
  assert.equal(b.active, true);
  assert.equal(b.minX, -4);
  assert.equal(b.minZ, -2);
  assert.equal(b.maxX, 27);
  assert.equal(b.maxZ, 17);
  assert.equal(visibleRegionBounds(0, 0, 0, 100, 1).active, false);

  const ext = regionExtent([
    [-2, -1],
    [1, 2],
  ]);
  assert.deepEqual(ext, { minRx: -2, maxRx: 1, minRz: -1, maxRz: 2, count: 2 });
  const cam = fitRegionsCamera(ext, 1024, 640, -3, 4, 6);
  assert.equal(cam.x, 0);
  assert.equal(cam.z, 512);
  assert.equal(cam.zoom, 2);
});
test('decodeRegionCoverage builds runs and OR-preserving mipmaps', () => {
  const cov = decodeRegionCoverage('03' + '00'.repeat(126) + '80', '04' + '00'.repeat(127));
  assert.equal(cov.presentCount, 3);
  assert.equal(cov.invalidCount, 1);
  assert.equal(cov.mips[0].present[0], 2);
  assert.equal(cov.mips[0].present[15 * 16 + 15], 1);
  assert.equal(cov.mips[0].invalid[1], 1);
  assert.equal(cov.mips[2].present[0], 2);
  assert.equal(cov.mips[2].present[15], 1);
  assert.equal(cov.mips[2].invalid[0], 1);
});
