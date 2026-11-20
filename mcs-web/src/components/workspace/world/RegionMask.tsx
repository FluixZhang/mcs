import { useEffect, useRef, useState } from 'react';
import { maskPath } from './occupancy';

// At most two readers and sixteen visible 8 KiB region headers. No scans while dragging.
const MAX_VISIBLE = 16,
  MAX_CACHE = 48,
  TTL = 60000;
type Cached = { present: string; invalid: string; time: number; failed?: boolean };
export function RegionMask({
  base,
  id,
  left,
  top,
  w,
  h,
  scale,
}: {
  base: string;
  id: string;
  left: number;
  top: number;
  w: number;
  h: number;
  scale: number;
}) {
  const minX = Math.floor(left / 512),
    minZ = Math.floor(top / 512),
    maxX = Math.ceil((left + w / scale) / 512) - 1,
    maxZ = Math.ceil((top + h / scale) / 512) - 1;
  const count = (maxX - minX + 1) * (maxZ - minZ + 1),
    active = count > 0 && count <= MAX_VISIBLE && w > 0 && h > 0;
  const cache = useRef(new Map<string, Cached>()),
    [, refresh] = useState(0),
    [epoch, setEpoch] = useState(0);
  useEffect(() => {
    if (!active) return;
    const controller = new AbortController(),
      queue: { rx: number; rz: number; key: string }[] = [];
    const entries = cache.current;
    for (let rz = minZ; rz <= maxZ; rz++)
      for (let rx = minX; rx <= maxX; rx++) {
        const key = `${rx}:${rz}`,
          prev = entries.get(key);
        if (!prev || Date.now() - prev.time >= TTL) queue.push({ rx, rz, key });
      }
    async function worker() {
      while (queue.length && !controller.signal.aborted) {
        const item = queue.shift()!;
        let data: Cached;
        try {
          const q = new URLSearchParams({ dimension: id, rx: String(item.rx), rz: String(item.rz) });
          const res = await fetch(`${base}/occupancy?${q}`, {
            credentials: 'same-origin',
            cache: 'no-store',
            signal: controller.signal,
            headers: { 'X-MCS-Request': '1' },
          });
          if (!res.ok) throw new Error();
          const raw = await res.json();
          data = { present: maskPath(raw.present), invalid: maskPath(raw.invalid), time: Date.now() };
        } catch {
          data = { present: '', invalid: '', time: Date.now(), failed: true };
        }
        if (controller.signal.aborted) return;
        entries.delete(item.key);
        entries.set(item.key, data);
        while (entries.size > MAX_CACHE) entries.delete(entries.keys().next().value!);
        refresh((v) => v + 1);
      }
    }
    const timer = setTimeout(() => {
        void worker();
        void worker();
      }, 160),
      expiry = setTimeout(() => setEpoch((e) => e + 1), TTL + 250);
    return () => {
      clearTimeout(timer);
      clearTimeout(expiry);
      controller.abort();
    };
  }, [base, id, minX, minZ, maxX, maxZ, active, epoch]);
  if (!active)
    return (
      <text x="8" y="42" fontSize="12" fill="#ffdd95">
        放大查看区块分布
      </text>
    );
  const paths = [];
  let failed = false;
  for (let rz = minZ; rz <= maxZ; rz++)
    for (let rx = minX; rx <= maxX; rx++) {
      const key = `${rx}:${rz}`,
        d = cache.current.get(key);
      if (!d) continue;
      failed ||= !!d.failed;
      paths.push(
        <g
          key={key}
          transform={`translate(${(rx * 512 - left) * scale} ${(rz * 512 - top) * scale}) scale(${scale})`}
        >
          <path d={d.present} fill="#58d778" fillOpacity=".32" />
          <path d={d.invalid} fill="#ff6767" fillOpacity=".55" />
        </g>,
      );
    }
  return (
    <>
      {paths}
      {failed && (
        <text x="8" y="42" fill="#ffc879" fontSize="12">
          部分区块分布不可读
        </text>
      )}
    </>
  );
}
