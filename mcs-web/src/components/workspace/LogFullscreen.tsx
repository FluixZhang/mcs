import React, { useEffect, useState } from 'react';
import { Maximize2, Minimize2 } from 'lucide-react';

/** Expand the existing viewer: don't remount its viewport or restart its requests. */
export function LogFullscreen({ target }: { target: React.RefObject<HTMLDivElement | null> }) {
  const [active, setActive] = useState(false);
  const [error, setError] = useState('');
  useEffect(() => {
    const changed = () => setActive(!!target.current && document.fullscreenElement === target.current);
    document.addEventListener('fullscreenchange', changed);
    return () => document.removeEventListener('fullscreenchange', changed);
  }, [target]);
  const toggle = async () => {
    try {
      setError('');
      if (active) await document.exitFullscreen();
      else await target.current?.requestFullscreen();
    } catch { setError('当前浏览器无法进入全屏模式'); }
  };
  const label = active ? '退出全屏' : '全屏查看';
  return <><button type="button" className="mc-btn mc-btn-gray !px-2 !py-1" aria-label={label} title={label} onClick={toggle}>
    {active ? <Minimize2 size={13} /> : <Maximize2 size={13} />}
  </button>{error && <span role="alert" className="text-xs text-[#ffaaa0]">{error}</span>}</>;
}
