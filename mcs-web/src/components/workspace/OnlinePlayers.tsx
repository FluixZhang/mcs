import { useEffect, useState } from 'react';
import { Users } from 'lucide-react';

export interface MetricsPlayer {
  name?: string | null;
  uuid?: string | null;
  // Older bridges may omit latency entirely.
  latency_ms?: number | null;
}

const uuidPattern = /^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$/i;

function PlayerAvatar({ src, name }: { src?: string; name: string }) {
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!failed) return;
    const retry = window.setTimeout(() => setFailed(false), 5 * 60 * 1000);
    return () => window.clearTimeout(retry);
  }, [failed]);
  const frame = 'h-7 w-7 shrink-0 border border-black bg-[#26351f]';
  return src && !failed ? (
    <img className={`${frame} object-contain [image-rendering:pixelated]`} alt="" src={src} onError={() => setFailed(true)} />
  ) : (
    <span aria-hidden="true" className={`${frame} grid place-items-center text-[#a6d58a]`}>{Array.from(name)[0]}</span>
  );
}

export function OnlinePlayers({ instanceId, count, players, truncated }: {
  instanceId: string; count?: number | null; players?: MetricsPlayer[] | null; truncated?: boolean | null;
}) {
  const knownCount = typeof count === 'number' && Number.isSafeInteger(count) && count >= 0 ? count : null;
  const occurrences = new Map<string, number>();
  const entries = Array.isArray(players) ? players.flatMap(player => {
    const name = typeof player?.name === 'string' ? player.name.trim() : '';
    if (!name) return [];
    const uuid = typeof player.uuid === 'string' && uuidPattern.test(player.uuid) ? player.uuid.toLowerCase() : null;
    const identity = uuid ? `uuid:${uuid}` : `name:${name}`;
    const occurrence = occurrences.get(identity) ?? 0;
    occurrences.set(identity, occurrence + 1);
    const src = uuid
      ? `/api/instances/${encodeURIComponent(instanceId)}/players/${uuid}/avatar` : undefined;
    const ms = player.latency_ms;
    return [
      <li key={`${identity}:${occurrence}`} className="flex min-w-0 max-w-full items-center gap-2 border border-[#44513d] px-2 py-1">
        <PlayerAvatar key={src ?? 'fallback'} src={src} name={name} />
        <span className="break-all text-[#e2e8dd]">{name}</span>
        <span className="shrink-0 text-xs tabular-nums text-[#a4ad9f]">{typeof ms === 'number' && Number.isInteger(ms) && ms >= 0 ? `${ms} ms` : '延迟未知'}</span>
      </li>,
    ];
  }) : [];

  return (
    <div className="mc-stat-card mt-4">
      <div className="mb-1.5 flex items-center gap-2 text-sm font-semibold text-[#cdd6c6]">
        <Users size={12} className="text-[#8fdf76]" /> 在线玩家
        {truncated && <span className="text-xs normal-case text-[#e5c158]">（列表已截断）</span>}
      </div>
      {entries.length > 0 || knownCount !== 0 ? (
        <div className="flex flex-wrap items-center gap-2 text-sm">
          <span className="font-bold text-[#e5c158]">{knownCount === null ? '在线人数未知' : `在线 ${knownCount} 人`}</span>
          {entries.length ? <ul aria-label="在线玩家" className="flex max-w-full flex-wrap gap-2">{entries}</ul> : <span className="text-[#a4ad9f]">（玩家名单暂不可用）</span>}
        </div>
      ) : <div className="text-sm text-[#8e9988]">暂无在线玩家</div>}
    </div>
  );
}
