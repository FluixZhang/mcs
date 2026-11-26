import { memo, useEffect, useLayoutEffect, useState } from 'react';
import type { CSSProperties } from 'react';
import type { projection } from './geometry';

type MissingChange = (url: string, missing: boolean) => void;
export function tileUrl(base: string, native: number, x: number, z: number, epoch: number) {
  return `${base}/${native}/${x}/${z}${epoch ? `?refresh=${epoch}` : ''}`;
}

// An image error can mean an absent PNG, a read error or a decode failure.
// Neither it nor a loaded PNG says anything about individual chunk records.
function Tile({
  url,
  live,
  style,
  onMissing,
}: {
  url: string;
  live: boolean;
  style: CSSProperties;
  onMissing: MissingChange;
}) {
  const [state, setState] = useState<'loading' | 'missing' | 'ready' | 'unavailable'>('loading');
  const [src, setSrc] = useState<string>();
  useLayoutEffect(() => {
    if (state !== 'missing') return;
    onMissing(url, true);
    return () => onMissing(url, false);
  }, [url, state, onMissing]);
  const [attempt, retry] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    let objectUrl: string | undefined;
    async function load() {
      try {
        const res = await fetch(url, {
          signal: controller.signal,
          credentials: 'same-origin',
          cache: 'no-store',
        });
        if (controller.signal.aborted) return;
        if (res.status === 204 || res.status === 404) {
          setState('missing');
          return;
        }
        if (!res.ok || res.headers.get('content-type')?.split(';')[0] !== 'image/png') throw new Error();
        const blob = await res.blob();
        if (controller.signal.aborted) return;
        objectUrl = URL.createObjectURL(blob);
        setSrc(objectUrl);
      } catch {
        if (!controller.signal.aborted) setState('unavailable');
      }
    }
    void load();
    return () => {
      controller.abort();
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [url, attempt]);
  useEffect(() => {
    if (!live || (state !== 'unavailable' && state !== 'missing')) return;
    const timer = setInterval(() => {
      if (document.hidden) return;
      setState('loading');
      setSrc(undefined);
      retry((n) => n + 1);
    }, 25000);
    return () => clearInterval(timer);
  }, [url, live, state]);
  return (
    <div className="world-tile" data-kind={state} style={style}>
      {src && (
        <img
          src={src}
          draggable={false}
          alt=""
          hidden={state !== 'ready'}
          onLoad={() => setState('ready')}
          onError={() => setState('unavailable')}
        />
      )}
    </div>
  );
}

export const TileLayer = memo(function TileLayer({
  base,
  g,
  tileEpoch,
  live,
  coverage,
  onMissing,
}: {
  base: string;
  tileEpoch: number;
  live: boolean;
  coverage: boolean;
  onMissing: MissingChange;
  g: ReturnType<typeof projection>;
}) {
  return (
    <div className="world-tiles" data-coverage={coverage} aria-hidden="true">
      {g.tiles.map((t) => {
        const url = tileUrl(base, g.native, t.x, t.z, tileEpoch);
        return (
          <Tile
            key={url}
            url={url}
            live={live}
            onMissing={onMissing}
            style={{ width: g.size, height: g.size, left: t.pos.x, top: t.pos.y }}
          />
        );
      })}
    </div>
  );
});
