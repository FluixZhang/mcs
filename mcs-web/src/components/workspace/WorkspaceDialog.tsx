import React, { useEffect, useId, useRef } from 'react';
import { X } from 'lucide-react';

/** Native modal focus isolation, Escape and focus restoration, with the existing MC panel chrome. */
export const WorkspaceDialog: React.FC<{ title: string; wide?: boolean; fullscreen?: boolean; layout?: 'default' | 'detail'; onClose: () => void; children: React.ReactNode }> = ({ title, wide = false, fullscreen = false, layout = 'default', onClose, children }) => {
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  useEffect(() => {
    const node = dialog.current;
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    node?.showModal();
    return () => { node?.close(); if (previous?.isConnected) previous.focus(); };
  }, []);
  return <dialog ref={dialog} aria-labelledby={titleId} onCancel={event => { event.preventDefault(); event.stopPropagation(); onClose(); }} className={`mc-panel m-auto p-0 text-[#e8ece1] shadow-2xl backdrop:bg-black/80 ${fullscreen ? "h-[100dvh] max-h-[100dvh] w-screen max-w-none border-2 border-black bg-[#242823]" : "max-h-[calc(100dvh_-_2rem)] w-[calc(100%_-_2rem)]"} ${fullscreen ? '' : layout === 'detail' ? 'h-[calc(100dvh_-_2rem)] max-w-[1440px] border-4 border-black bg-[#242823]' : wide ? 'max-w-6xl' : 'max-w-3xl'}`}>
    <div className={`flex flex-col ${fullscreen ? 'h-full max-h-full' : 'max-h-[calc(100dvh_-_3rem)]'} ${layout === 'detail' ? 'h-full' : ''}`} >
      <header className="flex shrink-0 items-center justify-between gap-4 border-b-2 border-black bg-[#1a1e18] px-4 py-3 sm:px-6">
        <h2 id={titleId} className="min-w-0 break-words font-pixel text-xs leading-6 text-[#e5c158]">{title}</h2>
        <button type="button" aria-label={`关闭${title}`} onClick={onClose} className="mc-btn mc-btn-gray shrink-0 !p-2"><X size={18} /></button>
      </header>
      <div className={`mc-scrollbar min-h-0 overflow-y-auto ${layout === 'detail' ? 'flex-1' : 'p-4 sm:p-6'}`}>{children}</div>
    </div>
  </dialog>;
};
