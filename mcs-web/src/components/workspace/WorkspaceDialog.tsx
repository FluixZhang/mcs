import React, { createContext, useContext, useEffect, useId, useRef, useState } from 'react';
import { X } from 'lucide-react';
import { TaskMinimizeButton } from '../ui/TaskMinimizeButton';

// Native dialogs occupy the top layer in showModal() order. Restore an outer
// wizard before its nested detail dialogs, even when React runs child effects first.
const ParentDialogPresented = createContext(true);

/** Suspend modal presentation for a background workspace without pausing its work. */
export function DialogVisibility({ visible, children }: { visible: boolean; children: React.ReactNode }) {
  const allowed = useContext(ParentDialogPresented);
  return <ParentDialogPresented.Provider value={allowed && visible}>{children}</ParentDialogPresented.Provider>;
}
/** Native modal focus isolation, Escape and focus restoration, with the unified MC panel chrome. */
export const WorkspaceDialog: React.FC<{
  title: string;
  wide?: boolean;
  fullscreen?: boolean;
  /** Preferred dimensions; viewport limits still apply. Fullscreen takes precedence. */
  width?: React.CSSProperties['width'];
  height?: React.CSSProperties['height'];
  compact?: boolean;
  danger?: boolean;
  layout?: 'default' | 'detail';
  onClose: () => void;
  /** Hide the native modal without unmounting in-flight work or its state. */
  hidden?: boolean;
  onMinimize?: () => void;
  minimizeOnly?: boolean;
  children: React.ReactNode;
  headerActions?: React.ReactNode;
  footer?: React.ReactNode;
}> = ({
  title,
  wide = false,
  fullscreen = false,
  width,
  height,
  compact = false,
  danger = false,
  layout = 'default',
  onClose,
  hidden = false,
  onMinimize,
  minimizeOnly = false,
  children,
  headerActions,
  footer,
}) => {
  const dialog = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  const parentPresented = useContext(ParentDialogPresented);
  const visible = parentPresented && !hidden;
  const [presented, setPresented] = useState(false);
  useEffect(() => {
    if (!visible) { setPresented(false); return; }
    const node = dialog.current;
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    node?.showModal();
    setPresented(true);
    return () => {
      node?.close();
      if (previous?.isConnected) previous.focus();
    };
  }, [visible]);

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
        if (minimizeOnly && onMinimize) onMinimize();
        else onClose();
      }}
      style={fullscreen ? undefined : { maxWidth: width, height }}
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
          <div className="flex shrink-0 items-center gap-2">
            {headerActions}
            {onMinimize && <TaskMinimizeButton label={`最小化${title}`} onClick={onMinimize} />}
            {!(minimizeOnly && onMinimize) && <button type="button" className="ui-btn ui-btn-icon" title={`关闭${title}`} aria-label={`关闭${title}`} onClick={onClose}><X size={16} /></button>}
          </div>
        </header>
        <div
          className={`mc-scrollbar min-h-0 flex-1 overflow-y-auto ${
            layout === 'detail' ? 'mc-dialog-body-no-padding' : 'mc-dialog-body'
          }`}
        >
          <ParentDialogPresented.Provider value={presented && visible}>{children}</ParentDialogPresented.Provider>
        </div>
        {(footer || !(minimizeOnly && onMinimize)) && <footer className="mc-dialog-footer">{footer || <button type="button" className="ui-btn" onClick={onClose}>关闭</button>}</footer>}
      </div>
    </dialog>
  );
};
