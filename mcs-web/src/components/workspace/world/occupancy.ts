export type RegionBounds = {
  minX: number;
  minZ: number;
  maxX: number;
  maxZ: number;
  active: boolean;
};

export type ChunkRun = [x: number, z: number, len: number];

export type MipLevel = {
  size: number;
  /** Non-zero count (0..cellArea) of present chunks in each cell. */
  present: Uint8Array;
  /** 1 if any chunk in the cell is invalid, else 0. */
  invalid: Uint8Array;
};

export type RegionCoverage = {
  presentBytes: Uint8Array;
  invalidBytes: Uint8Array;
  presentRuns: ChunkRun[];
  invalidRuns: ChunkRun[];
  emptyRuns: ChunkRun[];
  presentCount: number;
  invalidCount: number;
  mips: [MipLevel, MipLevel, MipLevel];
};

export type RegionExtent = {
  minRx: number;
  maxRx: number;
  minRz: number;
  maxRz: number;
  count: number;
};

export function visibleRegionBounds(
  left: number,
  top: number,
  w: number,
  h: number,
  scale: number,
): RegionBounds {
  if (w <= 0 || h <= 0 || !Number.isFinite(scale) || scale <= 0) {
    return { minX: 0, minZ: 0, maxX: -1, maxZ: -1, active: false };
  }
  const minX = Math.floor(left / 512);
  const minZ = Math.floor(top / 512);
  const maxX = Math.ceil((left + w / scale) / 512) - 1;
  const maxZ = Math.ceil((top + h / scale) / 512) - 1;
  return { minX, minZ, maxX, maxZ, active: true };
}

export function decodeBitmap(hex: string): Uint8Array {
  if (typeof hex !== 'string' || !/^[\da-f]{256}$/i.test(hex)) throw new Error('位图无效');
  const bytes = new Uint8Array(128);
  for (let i = 0; i < 128; i++) {
    bytes[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return bytes;
}

export function bitmapRuns(bytes: Uint8Array): ChunkRun[] {
  const out: ChunkRun[] = [];
  for (let z = 0; z < 32; z++) {
    let start = -1;
    for (let x = 0; x <= 32; x++) {
      const slot = z * 32 + x;
      const occupied = x < 32 && (bytes[slot >> 3] & (1 << (slot & 7))) !== 0;
      if (occupied && start === -1) start = x;
      if (!occupied && start !== -1) {
        out.push([start, z, x - start]);
        start = -1;
      }
    }
  }
  return out;
}

function emptyBitmapRuns(present: Uint8Array, invalid: Uint8Array): ChunkRun[] {
  const out: ChunkRun[] = [];
  for (let z = 0; z < 32; z++) {
    let start = -1;
    for (let x = 0; x <= 32; x++) {
      const slot = z * 32 + x;
      const mask = 1 << (slot & 7);
      const empty =
        x < 32 && (present[slot >> 3] & mask) === 0 && (invalid[slot >> 3] & mask) === 0;
      if (empty && start === -1) start = x;
      if (!empty && start !== -1) {
        out.push([start, z, x - start]);
        start = -1;
      }
    }
  }
  return out;
}

function buildMipLevel(present: Uint8Array, invalid: Uint8Array, size: number): MipLevel {
  const step = 32 / size;
  const p = new Uint8Array(size * size);
  const inv = new Uint8Array(size * size);
  for (let mz = 0; mz < size; mz++) {
    for (let mx = 0; mx < size; mx++) {
      let count = 0;
      let bad = 0;
      const z0 = mz * step;
      const x0 = mx * step;
      for (let dz = 0; dz < step; dz++) {
        const row = (z0 + dz) * 32;
        for (let dx = 0; dx < step; dx++) {
          const slot = row + x0 + dx;
          const bit = 1 << (slot & 7);
          if ((present[slot >> 3] & bit) !== 0) count++;
          if ((invalid[slot >> 3] & bit) !== 0) bad = 1;
        }
      }
      const idx = mz * size + mx;
      p[idx] = count;
      inv[idx] = bad;
    }
  }
  return { size, present: p, invalid: inv };
}

export function decodeRegionCoverage(presentHex: string, invalidHex: string): RegionCoverage {
  const presentBytes = decodeBitmap(presentHex);
  const invalidBytes = decodeBitmap(invalidHex);
  const presentRuns = bitmapRuns(presentBytes);
  const invalidRuns = bitmapRuns(invalidBytes);
  const emptyRuns = emptyBitmapRuns(presentBytes, invalidBytes);
  let presentCount = 0;
  for (const [, , len] of presentRuns) presentCount += len;
  let invalidCount = 0;
  for (const [, , len] of invalidRuns) invalidCount += len;
  const mips: [MipLevel, MipLevel, MipLevel] = [
    buildMipLevel(presentBytes, invalidBytes, 16),
    buildMipLevel(presentBytes, invalidBytes, 8),
    buildMipLevel(presentBytes, invalidBytes, 4),
  ];
  return {
    presentBytes,
    invalidBytes,
    presentRuns,
    invalidRuns,
    emptyRuns,
    presentCount,
    invalidCount,
    mips,
  };
}

/** Group consecutive occupied chunks on a row into one SVG path segment, in region-local block coordinates. */
export function maskPath(hex: string) {
  return bitmapRuns(decodeBitmap(hex))
    .map(([x, z, len]) => {
      const width = len * 16;
      return `M${x * 16} ${z * 16}h${width}v16h-${width}z`;
    })
    .join('');
}

export function regionExtent(regions: ReadonlyArray<readonly [number, number]>): RegionExtent | null {
  if (!regions.length) return null;
  let minRx = Infinity,
    maxRx = -Infinity,
    minRz = Infinity,
    maxRz = -Infinity;
  for (const [rx, rz] of regions) {
    if (rx < minRx) minRx = rx;
    if (rx > maxRx) maxRx = rx;
    if (rz < minRz) minRz = rz;
    if (rz > maxRz) maxRz = rz;
  }
  return { minRx, maxRx, minRz, maxRz, count: regions.length };
}

export function fitRegionsCamera(
  extent: RegionExtent,
  w: number,
  h: number,
  minZoom: number,
  maxZoom: number,
  ceiling: number,
) {
  const spanX = Math.max(1, extent.maxRx - extent.minRx + 1) * 512;
  const spanZ = Math.max(1, extent.maxRz - extent.minRz + 1) * 512;
  const centerX = ((extent.minRx + extent.maxRx + 1) / 2) * 512;
  const centerZ = ((extent.minRz + extent.maxRz + 1) / 2) * 512;
  const pad = 0.88;
  let zoom = minZoom;
  for (let z = ceiling; z >= minZoom; z--) {
    const scale = 2 ** (z - maxZoom);
    if (spanX * scale <= w * pad && spanZ * scale <= h * pad) {
      zoom = z;
      break;
    }
  }
  return { x: centerX, z: centerZ, zoom };
}
