import React, { useEffect, useId, useRef } from 'react';
import { X } from 'lucide-react';

/** Native modal focus isolation, Escape and focus restoration, with the unified MC panel chrome. */
export const WorkspaceDialog: React.FC<{
  title: string;
  wide?: boolean;
  fullscreen?: boolean;
  compact?: boolean;
  danger?: boolean;
  layout?: 'default' | 'detail';
  onClose: () => void;
  children: React.ReactNode;
  footer?: React.ReactNode;
}> = ({
  title,
  wide = false,
  fullscreen = false,
  compact = false,
  danger = false,
  layout = 'default',
  onClose,
  children,
  footer,
}) => {
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  useEffect(() => {
    const node = dialog.current;
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    node?.showModal();
    return () => {
      node?.close();
      if (previous?.isConnected) previous.focus();
    };
  }, []);

  const sizeClass = fullscreen
    ? 'mc-dialog-fullscreen'
    : layout === 'detail'
    ? 'mc-dialog-detail'
    : wide
    ? 'mc-dialog-wide'
    : compact
    ? 'mc-dialog-compact'
    : 'mc-dialog-default';

  return (
    <dialog
      ref={dialog}
      aria-labelledby={titleId}
      onCancel={(event) => {
        event.preventDefault();
        event.stopPropagation();
        onClose();
      }}
      className={`mc-dialog-surface ${sizeClass} m-auto p-0 text-[#e8ece1] backdrop:bg-black/80 backdrop:backdrop-blur-xs`}
    >
      <div
        className={`flex flex-col min-h-0 flex-1 overflow-hidden ${
          fullscreen ? 'h-full max-h-full' : layout === 'detail' ? 'h-full max-h-full' : 'max-h-[calc(100dvh_-_2rem)]'
        }`}
      >
        <header
          className={`mc-dialog-header ${danger ? 'mc-dialog-header-danger' : ''}`}
        >
          <h2
            id={titleId}
            className={`mc-dialog-title ${danger ? 'mc-dialog-title-danger' : ''}`}
          >
            {title}
          </h2>
          <button
            type="button"
            aria-label={`关闭${title}`}
            onClick={onClose}
            className="mc-btn mc-btn-gray shrink-0 !p-1.5"
          >
            <X size={16} />
          </button>
        </header>
        <div
          className={`mc-scrollbar min-h-0 flex-1 overflow-y-auto ${
            layout === 'detail' ? 'mc-dialog-body-no-padding' : 'mc-dialog-body'
          }`}
        >
          {children}
        </div>
        {footer && <footer className="mc-dialog-footer">{footer}</footer>}
      </div>
    </dialog>
  );
};
