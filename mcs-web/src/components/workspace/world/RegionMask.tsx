import { useEffect, useId, useRef, useState } from 'react';
import { maskPath, type regionWindow } from './occupancy';

// At most two readers and sixteen visible 8 KiB region headers. No scans while dragging.
const MAX_CACHE = 48,
  TTL = 60000;
type Cached = { present: string; invalid: string; time: number; failed?: boolean };
export function RegionMask({
  base,
  id,
  left,
  top,
  w,
  h,
  regions,
  isTileAbsent,
  scale,
}: {
  base: string;
  id: string;
  left: number;
  top: number;
  w: number;
  h: number;
  regions: ReturnType<typeof regionWindow>;
  isTileAbsent: (rx: number, rz: number) => boolean;
  scale: number;
}) {
  const hatch = useId();
  const { minX, minZ, maxX, maxZ } = regions;
  const cache = useRef(new Map<string, Cached>()),
    [, refresh] = useState(0),
    [epoch, setEpoch] = useState(0);
  useEffect(() => {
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
  }, [base, id, minX, minZ, maxX, maxZ, epoch]);
  const paths = [];
  let failed = false,
    loading = false;
  for (let rz = minZ; rz <= maxZ; rz++)
    for (let rx = minX; rx <= maxX; rx++) {
      const key = `${rx}:${rz}`,
        d = cache.current.get(key);
      const fresh = !!d && Date.now() - d.time < TTL;
      loading ||= !fresh;
      failed ||= fresh && !!d.failed;
      paths.push(
        <g
          key={key}
          transform={`translate(${(rx * 512 - left) * scale} ${(rz * 512 - top) * scale}) scale(${scale})`}
        >
          {fresh && !d.failed ? (
            <>
              {/* Shade only empty slots. Over a missing/transparent tile this fill is
                  the map background itself, so an empty slot stays plain. */}
              <path
                d={`M0 0h512v512H0z${d.present}${d.invalid}`}
                fillRule="evenodd"
                fill="#171e19"
                fillOpacity=".56"
              />
              <path
                d={d.present}
                data-kind="present"
                fill={`url(#${hatch}-${isTileAbsent(rx, rz) ? 'absent' : 'terrain'})`}
              />
              <path d={d.invalid} data-kind="invalid" fill="#ff5050" fillOpacity=".8" />
            </>
          ) : (
            <rect width="512" height="512" fill={`url(#${hatch}-unknown)`} />
          )}
        </g>,
      );
    }
  return (
    <>
      <defs>
        {['terrain', 'absent', 'unknown'].map((kind) => (
          <pattern
            key={kind}
            id={`${hatch}-${kind}`}
            width="8"
            height="8"
            patternUnits="userSpaceOnUse"
            patternTransform={`scale(${1 / scale})`}
          >
            {kind === 'unknown' ? (
              <>
                <rect width="8" height="8" fill="#40394a" fillOpacity=".75" />
                <circle cx="3" cy="3" r="1.2" fill="#bb9ed0" />
              </>
            ) : (
              <>
                <rect
                  width="8"
                  height="8"
                  fill={kind === 'absent' ? '#737373' : '#bdbdbd'}
                  fillOpacity={kind === 'absent' ? 1 : 0.23}
                />
                <path
                  d="M-2 2l4 -4M0 8l8 -8M6 10l4 -4"
                  stroke={kind === 'absent' ? '#aaa' : '#e6e6e6'}
                  strokeOpacity={kind === 'absent' ? 1 : 0.78}
                  strokeWidth="2"
                />
              </>
            )}
          </pattern>
        ))}
        <pattern id={`${hatch}-screen-unknown`} href={`#${hatch}-unknown`} patternTransform="scale(1)" />
      </defs>
      {regions.limited && (
        <path
          data-kind="unchecked"
          fill={`url(#${hatch}-screen-unknown)`}
          fillRule="evenodd"
          d={`M0 0H${w}V${h}H0z M${Math.max(0, (minX * 512 - left) * scale)} ${Math.max(0, (minZ * 512 - top) * scale)}H${Math.min(w, ((maxX + 1) * 512 - left) * scale)}V${Math.min(h, ((maxZ + 1) * 512 - top) * scale)}H${Math.max(0, (minX * 512 - left) * scale)}z`}
        />
      )}
      {paths}
      {loading && (
        <text x="8" y="60" fill="#e8ece1" fontSize="12">
          区块分布读取中…
        </text>
      )}
      {failed && (
        <text x="8" y="42" fill="#ffc879" fontSize="12">
          部分区块分布不可读
        </text>
      )}
    </>
  );
}
