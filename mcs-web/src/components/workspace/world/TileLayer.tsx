import { memo, useEffect, useRef } from 'react';
import type { projection } from './geometry';

/** Missing individual PNGs are normal. Never infer chunk occupancy from tile availability. */
export const TileLayer = memo(function TileLayer({
  base,
  g,
  tileEpoch,
  live,
}: {
  base: string;
  tileEpoch: number;
  live: boolean;
  g: ReturnType<typeof projection>;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!live) return;
    // Only retry failed tiles that are still in view, not the entire tile pyramid.
    const timer = setInterval(() => {
      if (document.hidden) return;
      for (const img of ref.current?.querySelectorAll<HTMLImageElement>('img[hidden]') ?? []) {
        if (!img.complete) continue;
        const url = new URL(img.src);
        url.searchParams.set('retry', String(Date.now()));
        img.src = url.href;
      }
    }, 25000);
    return () => clearInterval(timer);
  }, [live]);
  return (
    <div ref={ref} className="world-tiles" aria-hidden="true">
      {g.tiles.map((t) => (
        <img
          key={`${g.native}:${t.x}:${t.z}`}
          src={`${base}/${g.native}/${t.x}/${t.z}${tileEpoch ? `?refresh=${tileEpoch}` : ''}`}
          draggable={false}
          alt=""
          onLoad={(e) => { e.currentTarget.hidden = false; }}
          onError={(e) => {
            e.currentTarget.hidden = true;
          }}
          style={{ width: g.size, height: g.size, left: t.pos.x, top: t.pos.y }}
        />
      ))}
    </div>
  );
});
