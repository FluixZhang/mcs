import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import {
  decodeRegionCoverage,
  regionExtent,
  type MipLevel,
  type RegionBounds,
  type RegionCoverage,
  type RegionExtent,
} from './occupancy';

const MAX_CACHE = 4096;
const BATCH_SIZE = 64;
const WORKERS = 3;
const TTL = 60_000;

export type RegionIndexSummary = {
  state: 'loading' | 'ready' | 'error';
  extent: RegionExtent | null;
  truncated: boolean;
};

type RegionSprites = {
  full: HTMLCanvasElement;
  mips: [HTMLCanvasElement, HTMLCanvasElement, HTMLCanvasElement];
};

type CachedRegion = {
  data?: RegionCoverage;
  sprites?: RegionSprites;
  failed?: boolean;
  time: number;
};

type BatchItem = {
  rx: number;
  rz: number;
  status: 'ok' | 'error';
  present?: string;
  invalid?: string;
};

function makeSpriteFromBytes(present: Uint8Array, invalid: Uint8Array): HTMLCanvasElement {
  const canvas = document.createElement('canvas');
  canvas.width = 32;
  canvas.height = 32;
  const ctx = canvas.getContext('2d')!;
  const img = ctx.createImageData(32, 32);
  const d = img.data;
  for (let z = 0; z < 32; z++) {
    for (let x = 0; x < 32; x++) {
      const slot = z * 32 + x;
      const mask = 1 << (slot & 7);
      const off = slot * 4;
      if ((invalid[slot >> 3] & mask) !== 0) {
        d[off] = 255;
        d[off + 1] = 80;
        d[off + 2] = 80;
        d[off + 3] = 216;
      } else if ((present[slot >> 3] & mask) !== 0) {
        const even = ((x + z) & 1) === 0;
        d[off] = even ? 86 : 75;
        d[off + 1] = even ? 140 : 125;
        d[off + 2] = even ? 92 : 81;
        d[off + 3] = 255;
      }
    }
  }
  ctx.putImageData(img, 0, 0);
  return canvas;
}

function makeSpriteFromMip(mip: MipLevel): HTMLCanvasElement {
  const canvas = document.createElement('canvas');
  canvas.width = mip.size;
  canvas.height = mip.size;
  const ctx = canvas.getContext('2d')!;
  const img = ctx.createImageData(mip.size, mip.size);
  const d = img.data;
  const maxChunks = (32 / mip.size) ** 2;
  for (let i = 0; i < mip.size * mip.size; i++) {
    const off = i * 4;
    if (mip.invalid[i]) {
      d[off] = 255;
      d[off + 1] = 80;
      d[off + 2] = 80;
      d[off + 3] = 224;
    } else if (mip.present[i] > 0) {
      const ratio = mip.present[i] / maxChunks;
      // Density-aware terrain green: even a single isolated chunk stays clearly visible.
      if (ratio >= 0.7) {
        d[off] = 86;
        d[off + 1] = 140;
        d[off + 2] = 92;
      } else if (ratio >= 0.3) {
        d[off] = 72;
        d[off + 1] = 120;
        d[off + 2] = 77;
      } else {
        d[off] = 58;
        d[off + 1] = 99;
        d[off + 2] = 63;
      }
      d[off + 3] = 255;
    }
  }
  ctx.putImageData(img, 0, 0);
  return canvas;
}

function buildSprites(coverage: RegionCoverage): RegionSprites {
  return {
    full: makeSpriteFromBytes(coverage.presentBytes, coverage.invalidBytes),
    mips: [
      makeSpriteFromMip(coverage.mips[0]),
      makeSpriteFromMip(coverage.mips[1]),
      makeSpriteFromMip(coverage.mips[2]),
    ],
  };
}

function createTerrainHatchPattern(ctx: CanvasRenderingContext2D): CanvasPattern | null {
  const tile = document.createElement('canvas');
  tile.width = 8;
  tile.height = 8;
  const t = tile.getContext('2d')!;
  t.fillStyle = 'rgba(189, 189, 189, 0.23)';
  t.fillRect(0, 0, 8, 8);
  t.strokeStyle = 'rgba(230, 230, 230, 0.78)';
  t.lineWidth = 2;
  t.beginPath();
  t.moveTo(-2, 2);
  t.lineTo(2, -2);
  t.moveTo(0, 8);
  t.lineTo(8, 0);
  t.moveTo(6, 10);
  t.lineTo(10, 6);
  t.stroke();
  return ctx.createPattern(tile, 'repeat');
}

function createUnknownPattern(ctx: CanvasRenderingContext2D): CanvasPattern | null {
  const tile = document.createElement('canvas');
  tile.width = 8;
  tile.height = 8;
  const t = tile.getContext('2d')!;
  t.fillStyle = 'rgba(64, 57, 74, 0.75)';
  t.fillRect(0, 0, 8, 8);
  t.fillStyle = '#bb9ed0';
  t.beginPath();
  t.arc(3, 3, 1.2, 0, Math.PI * 2);
  t.fill();
  return ctx.createPattern(tile, 'repeat');
}

export function RegionMask({
  base,
  id,
  left,
  top,
  w,
  h,
  bounds,
  hasMap,
  isTileAbsent,
  scale,
  onSummary,
}: {
  base: string;
  id: string;
  left: number;
  top: number;
  w: number;
  h: number;
  bounds: RegionBounds;
  hasMap: boolean;
  isTileAbsent: (rx: number, rz: number) => boolean;
  scale: number;
  onSummary?: (summary: RegionIndexSummary) => void;
}) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const patternsRef = useRef<{
    ctx: CanvasRenderingContext2D;
    terrain: CanvasPattern | null;
    unknown: CanvasPattern | null;
  } | null>(null);
  const cacheRef = useRef(new Map<string, CachedRegion>());
  const inFlightRef = useRef(new Set<string>());
  const indexMapRef = useRef(new Map<string, [number, number]>());
  const indexListRef = useRef<[number, number][]>([]);
  const lifecycleAbortRef = useRef<AbortController | null>(null);
  const initialLoadedRef = useRef(false);
  const onSummaryRef = useRef(onSummary);
  onSummaryRef.current = onSummary;

  const [indexState, setIndexState] = useState<'loading' | 'ready' | 'error'>('loading');
  const [epoch, setEpoch] = useState(0);
  const [version, setVersion] = useState(0);
  const [activeFetches, setActiveFetches] = useState(0);

  // Lifecycle AbortController: only aborts on unmount (or dimension/refresh remount).
  useEffect(() => {
    const controller = new AbortController();
    lifecycleAbortRef.current = controller;
    return () => {
      controller.abort();
      lifecycleAbortRef.current = null;
    };
  }, []);

  // Load region coordinate index for the dimension.
  useEffect(() => {
    const controller = new AbortController();
    async function loadIndex() {
      try {
        const q = new URLSearchParams({ dimension: id });
        const res = await fetch(`${base}/regions?${q}`, {
          credentials: 'same-origin',
          cache: 'no-store',
          signal: controller.signal,
          headers: { 'X-MCS-Request': '1' },
        });
        if (!res.ok) throw new Error();
        const raw = await res.json();
        if (!Array.isArray(raw?.regions)) throw new Error();
        const list: [number, number][] = [];
        const map = new Map<string, [number, number]>();
        for (const item of raw.regions) {
          if (
            Array.isArray(item) &&
            item.length === 2 &&
            Number.isInteger(item[0]) &&
            Number.isInteger(item[1])
          ) {
            const pair: [number, number] = [item[0], item[1]];
            const key = `${pair[0]}:${pair[1]}`;
            if (!map.has(key)) {
              map.set(key, pair);
              list.push(pair);
            }
          }
        }
        if (controller.signal.aborted) return;
        indexListRef.current = list;
        indexMapRef.current = map;
        setIndexState('ready');
        setVersion((v) => v + 1);
        onSummaryRef.current?.({
          state: 'ready',
          extent: regionExtent(list),
          truncated: Boolean(raw.truncated),
        });
      } catch {
        if (controller.signal.aborted) return;
        setIndexState('error');
        setVersion((v) => v + 1);
        onSummaryRef.current?.({ state: 'error', extent: null, truncated: false });
      }
    }
    if (!initialLoadedRef.current) {
      onSummaryRef.current?.({ state: 'loading', extent: null, truncated: false });
    }
    void loadIndex();
    const expiry = setTimeout(() => setEpoch((e) => e + 1), TTL + 250);
    return () => {
      clearTimeout(expiry);
      controller.abort();
    };
  }, [base, id, epoch]);

  // Batch-load occupancy headers for existing regions visible in (or adjacent to) the viewport.
  const { minX, minZ, maxX, maxZ, active } = bounds;
  useEffect(() => {
    if (indexState !== 'ready' || !active) return;
    const signal = lifecycleAbortRef.current?.signal;
    if (!signal || signal.aborted) return;

    const now = Date.now();
    const cache = cacheRef.current;
    const inFlight = inFlightRef.current;
    const padMinX = minX - 1;
    const padMaxX = maxX + 1;
    const padMinZ = minZ - 1;
    const padMaxZ = maxZ + 1;
    const needed: { rx: number; rz: number; key: string }[] = [];

    const gridArea = (padMaxX - padMinX + 1) * (padMaxZ - padMinZ + 1);
    if (gridArea <= indexListRef.current.length) {
      for (let rz = padMinZ; rz <= padMaxZ; rz++) {
        for (let rx = padMinX; rx <= padMaxX; rx++) {
          const key = `${rx}:${rz}`;
          if (!indexMapRef.current.has(key) || inFlight.has(key)) continue;
          const prev = cache.get(key);
          if (!prev || now - prev.time >= TTL) needed.push({ rx, rz, key });
        }
      }
    } else {
      for (const [rx, rz] of indexListRef.current) {
        if (rx < padMinX || rx > padMaxX || rz < padMinZ || rz > padMaxZ) continue;
        const key = `${rx}:${rz}`;
        if (inFlight.has(key)) continue;
        const prev = cache.get(key);
        if (!prev || now - prev.time >= TTL) needed.push({ rx, rz, key });
      }
    }

    if (!needed.length) {
      initialLoadedRef.current = true;
      return;
    }

    const centerRx = (minX + maxX) / 2;
    const centerRz = (minZ + maxZ) / 2;
    needed.sort(
      (a, b) =>
        (a.rx - centerRx) ** 2 +
        (a.rz - centerRz) ** 2 -
        ((b.rx - centerRx) ** 2 + (b.rz - centerRz) ** 2),
    );

    const delayMs = initialLoadedRef.current ? 40 : 0;
    const timer = setTimeout(() => {
      if (signal.aborted) return;
      initialLoadedRef.current = true;
      const batches: { rx: number; rz: number; key: string }[][] = [];
      let current: { rx: number; rz: number; key: string }[] = [];
      const ts = Date.now();
      for (const item of needed) {
        if (inFlight.has(item.key)) continue;
        const prev = cache.get(item.key);
        if (prev && ts - prev.time < TTL) continue;
        inFlight.add(item.key);
        current.push(item);
        if (current.length >= BATCH_SIZE) {
          batches.push(current);
          current = [];
        }
      }
      if (current.length) batches.push(current);
      if (!batches.length) return;

      async function fetchBatch(batch: { rx: number; rz: number; key: string }[]) {
        setActiveFetches((n) => n + 1);
        try {
          const coords = batch.map((b) => `${b.rx},${b.rz}`).join(';');
          const q = new URLSearchParams({ dimension: id, coords });
          const res = await fetch(`${base}/occupancy/batch?${q}`, {
            credentials: 'same-origin',
            cache: 'no-store',
            signal,
            headers: { 'X-MCS-Request': '1' },
          });
          if (!res.ok) throw new Error();
          const raw = await res.json();
          if (!Array.isArray(raw?.items)) throw new Error();
          if (signal!.aborted) return;
          const byKey = new Map<string, BatchItem>();
          for (const item of raw.items as BatchItem[]) {
            if (item && Number.isInteger(item.rx) && Number.isInteger(item.rz)) {
              byKey.set(`${item.rx}:${item.rz}`, item);
            }
          }
          const stamp = Date.now();
          for (const req of batch) {
            const item = byKey.get(req.key);
            let entry: CachedRegion;
            if (item?.status === 'ok' && typeof item.present === 'string' && typeof item.invalid === 'string') {
              try {
                const coverage = decodeRegionCoverage(item.present, item.invalid);
                entry = {
                  data: coverage,
                  sprites:
                    coverage.presentCount > 0 || coverage.invalidCount > 0
                      ? buildSprites(coverage)
                      : undefined,
                  time: stamp,
                };
              } catch {
                entry = { failed: true, time: stamp };
              }
            } else {
              entry = { failed: true, time: stamp };
            }
            cache.delete(req.key);
            cache.set(req.key, entry);
          }
          while (cache.size > MAX_CACHE) {
            cache.delete(cache.keys().next().value!);
          }
        } catch {
          if (signal!.aborted) return;
          const stamp = Date.now();
          for (const req of batch) {
            cache.delete(req.key);
            cache.set(req.key, { failed: true, time: stamp });
          }
        } finally {
          for (const req of batch) inFlight.delete(req.key);
          if (!signal!.aborted) {
            setActiveFetches((n) => Math.max(0, n - 1));
            setVersion((v) => v + 1);
          }
        }
      }

      const queue = [...batches];
      const workerCount = Math.min(WORKERS, queue.length);
      for (let i = 0; i < workerCount; i++) {
        void (async () => {
          while (queue.length && !signal.aborted) {
            const next = queue.shift();
            if (next) await fetchBatch(next);
          }
        })();
      }
    }, delayMs);

    return () => clearTimeout(timer);
  }, [base, id, indexState, active, minX, minZ, maxX, maxZ, epoch]);

  // Compute live visible state metrics for semantic data attributes.
  const now = Date.now();
  let visibleIndexed = 0;
  let visibleLoaded = 0;
  let visiblePresent = 0;
  let visibleFailed = 0;
  let visiblePending = false;
  if (indexState === 'ready' && active) {
    const cache = cacheRef.current;
    for (const [rx, rz] of indexListRef.current) {
      if (rx < minX || rx > maxX || rz < minZ || rz > maxZ) continue;
      visibleIndexed++;
      const entry = cache.get(`${rx}:${rz}`);
      if (!entry || now - entry.time >= TTL) {
        visiblePending = true;
      } else {
        visibleLoaded++;
        if (entry.failed) visibleFailed++;
        else if (entry.data && entry.data.presentCount > 0) visiblePresent++;
      }
    }
  }
  const loading = indexState === 'loading' || activeFetches > 0 || visiblePending;

  // Render visible chunk coverage onto HiDPI canvas.
  useLayoutEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas || !active || w <= 0 || h <= 0) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const pixelW = Math.max(1, Math.round(w * dpr));
    const pixelH = Math.max(1, Math.round(h * dpr));
    if (canvas.width !== pixelW || canvas.height !== pixelH) {
      canvas.width = pixelW;
      canvas.height = pixelH;
    }
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);

    if (!patternsRef.current || patternsRef.current.ctx !== ctx) {
      patternsRef.current = {
        ctx,
        terrain: createTerrainHatchPattern(ctx),
        unknown: createUnknownPattern(ctx),
      };
    }
    const { terrain: terrainPattern, unknown: unknownPattern } = patternsRef.current;

    if (indexState === 'error') {
      ctx.fillStyle = unknownPattern || '#40394a';
      ctx.fillRect(0, 0, w, h);
      return;
    }
    if (indexState !== 'ready') return;

    const regionPx = 512 * scale;
    const chunkPx = 16 * scale;
    const indexMap = indexMapRef.current;
    const indexList = indexListRef.current;
    const cache = cacheRef.current;

    // Pass 1: darken empty regions that still have a rendered squaremap tile underneath.
    if (hasMap) {
      ctx.fillStyle = 'rgba(23, 30, 25, 0.56)';
      for (let rz = minZ; rz <= maxZ; rz++) {
        for (let rx = minX; rx <= maxX; rx++) {
          if (indexMap.has(`${rx}:${rz}`) || isTileAbsent(rx, rz)) continue;
          const x0 = Math.round((rx * 512 - left) * scale);
          const y0 = Math.round((rz * 512 - top) * scale);
          const x1 = Math.round(((rx + 1) * 512 - left) * scale);
          const y1 = Math.round(((rz + 1) * 512 - top) * scale);
          ctx.fillRect(x0, y0, x1 - x0, y1 - y0);
        }
      }
    }

    // Pass 2: render every visible indexed region.
    const drawIndexedRegion = (rx: number, rz: number) => {
      const x0 = Math.round((rx * 512 - left) * scale);
      const y0 = Math.round((rz * 512 - top) * scale);
      const x1 = Math.round(((rx + 1) * 512 - left) * scale);
      const y1 = Math.round(((rz + 1) * 512 - top) * scale);
      const rw = Math.max(1, x1 - x0);
      const rh = Math.max(1, y1 - y0);
      const entry = cache.get(`${rx}:${rz}`);
      const absent = isTileAbsent(rx, rz);

      if (!entry) {
        // Calm placeholder silhouette while the batch request completes.
        ctx.fillStyle = absent ? 'rgba(85, 138, 91, 0.24)' : 'rgba(180, 195, 180, 0.14)';
        ctx.fillRect(x0, y0, rw, rh);
        if (absent && regionPx >= 8) {
          ctx.strokeStyle = 'rgba(126, 178, 132, 0.35)';
          ctx.lineWidth = 1;
          ctx.strokeRect(x0 + 0.5, y0 + 0.5, Math.max(0, rw - 1), Math.max(0, rh - 1));
        }
        return;
      }

      if (entry.failed || !entry.data) {
        ctx.fillStyle = unknownPattern || '#40394a';
        ctx.fillRect(x0, y0, rw, rh);
        return;
      }

      const cov = entry.data;
      if (absent) {
        // Disk-only / missing-tile rendering: crisp Minecraft terrain-green sprites with OR-mipmaps.
        if (!entry.sprites) return;
        ctx.imageSmoothingEnabled = false;
        const sprite =
          chunkPx >= 2
            ? entry.sprites.full
            : chunkPx >= 1
              ? entry.sprites.mips[0]
              : chunkPx >= 0.5
                ? entry.sprites.mips[1]
                : entry.sprites.mips[2];
        ctx.drawImage(sprite, x0, y0, rw, rh);
        return;
      }

      // Rendering over an active squaremap terrain tile.
      const baseLeft = (rx * 512 - left) * scale;
      const baseTop = (rz * 512 - top) * scale;

      if (cov.presentCount === 0 && cov.invalidCount === 0) {
        ctx.fillStyle = 'rgba(23, 30, 25, 0.56)';
        ctx.fillRect(x0, y0, rw, rh);
        return;
      }

      if (cov.emptyRuns.length > 0) {
        ctx.fillStyle = 'rgba(23, 30, 25, 0.56)';
        if (chunkPx >= 2) {
          for (const [cx, cz, len] of cov.emptyRuns) {
            const rx0 = Math.round(baseLeft + cx * chunkPx);
            const ry0 = Math.round(baseTop + cz * chunkPx);
            const rx1 = Math.round(baseLeft + (cx + len) * chunkPx);
            const ry1 = Math.round(baseTop + (cz + 1) * chunkPx);
            ctx.fillRect(rx0, ry0, Math.max(1, rx1 - rx0), Math.max(1, ry1 - ry0));
          }
        } else {
          const mip = chunkPx >= 1 ? cov.mips[0] : chunkPx >= 0.5 ? cov.mips[1] : cov.mips[2];
          const cellPx = regionPx / mip.size;
          for (let mz = 0; mz < mip.size; mz++) {
            for (let mx = 0; mx < mip.size; mx++) {
              const idx = mz * mip.size + mx;
              if (mip.present[idx] === 0 && mip.invalid[idx] === 0) {
                const rx0 = Math.round(baseLeft + mx * cellPx);
                const ry0 = Math.round(baseTop + mz * cellPx);
                const rx1 = Math.round(baseLeft + (mx + 1) * cellPx);
                const ry1 = Math.round(baseTop + (mz + 1) * cellPx);
                ctx.fillRect(rx0, ry0, Math.max(1, rx1 - rx0), Math.max(1, ry1 - ry0));
              }
            }
          }
        }
      }

      if (cov.presentCount > 0) {
        if (chunkPx >= 3 && terrainPattern) {
          ctx.fillStyle = terrainPattern;
          for (const [cx, cz, len] of cov.presentRuns) {
            const rx0 = Math.round(baseLeft + cx * chunkPx);
            const ry0 = Math.round(baseTop + cz * chunkPx);
            const rx1 = Math.round(baseLeft + (cx + len) * chunkPx);
            const ry1 = Math.round(baseTop + (cz + 1) * chunkPx);
            ctx.fillRect(rx0, ry0, Math.max(1, rx1 - rx0), Math.max(1, ry1 - ry0));
          }
        } else {
          ctx.fillStyle = 'rgba(210, 224, 210, 0.28)';
          const mip = chunkPx >= 1 ? cov.mips[0] : chunkPx >= 0.5 ? cov.mips[1] : cov.mips[2];
          const cellPx = regionPx / mip.size;
          for (let mz = 0; mz < mip.size; mz++) {
            for (let mx = 0; mx < mip.size; mx++) {
              if (mip.present[mz * mip.size + mx] > 0) {
                const rx0 = Math.round(baseLeft + mx * cellPx);
                const ry0 = Math.round(baseTop + mz * cellPx);
                const rx1 = Math.round(baseLeft + (mx + 1) * cellPx);
                const ry1 = Math.round(baseTop + (mz + 1) * cellPx);
                ctx.fillRect(rx0, ry0, Math.max(1, rx1 - rx0), Math.max(1, ry1 - ry0));
              }
            }
          }
        }
      }

      if (cov.invalidCount > 0) {
        ctx.fillStyle = 'rgba(255, 80, 80, 0.8)';
        if (chunkPx >= 2) {
          for (const [cx, cz, len] of cov.invalidRuns) {
            const rx0 = Math.round(baseLeft + cx * chunkPx);
            const ry0 = Math.round(baseTop + cz * chunkPx);
            const rx1 = Math.round(baseLeft + (cx + len) * chunkPx);
            const ry1 = Math.round(baseTop + (cz + 1) * chunkPx);
            ctx.fillRect(rx0, ry0, Math.max(1, rx1 - rx0), Math.max(1, ry1 - ry0));
          }
        } else {
          const mip = chunkPx >= 1 ? cov.mips[0] : chunkPx >= 0.5 ? cov.mips[1] : cov.mips[2];
          const cellPx = regionPx / mip.size;
          for (let mz = 0; mz < mip.size; mz++) {
            for (let mx = 0; mx < mip.size; mx++) {
              if (mip.invalid[mz * mip.size + mx]) {
                const rx0 = Math.round(baseLeft + mx * cellPx);
                const ry0 = Math.round(baseTop + mz * cellPx);
                const rx1 = Math.round(baseLeft + (mx + 1) * cellPx);
                const ry1 = Math.round(baseTop + (mz + 1) * cellPx);
                ctx.fillRect(rx0, ry0, Math.max(1, rx1 - rx0), Math.max(1, ry1 - ry0));
              }
            }
          }
        }
      }
    };

    const gridArea = (maxX - minX + 1) * (maxZ - minZ + 1);
    if (gridArea <= indexList.length) {
      for (let rz = minZ; rz <= maxZ; rz++) {
        for (let rx = minX; rx <= maxX; rx++) {
          if (indexMap.has(`${rx}:${rz}`)) drawIndexedRegion(rx, rz);
        }
      }
    } else {
      for (const [rx, rz] of indexList) {
        if (rx >= minX && rx <= maxX && rz >= minZ && rz <= maxZ) {
          drawIndexedRegion(rx, rz);
        }
      }
    }
  }, [active, w, h, left, top, scale, minX, minZ, maxX, maxZ, hasMap, isTileAbsent, indexState, version]);

  return (
    <>
      <canvas
        ref={canvasRef}
        className="world-disk-mask"
        aria-label="存档区块分布"
        data-index-state={indexState}
        data-loading={loading ? 'true' : 'false'}
        data-indexed-regions={visibleIndexed}
        data-loaded-regions={visibleLoaded}
        data-present-regions={visiblePresent}
        data-error-regions={visibleFailed}
      />
      {loading && (
        <span className="world-map-note world-disk-loading" role="status">
          区块分布读取中…
        </span>
      )}
    </>
  );
}
