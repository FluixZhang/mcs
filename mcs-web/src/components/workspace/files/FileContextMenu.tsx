import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { Lock } from 'lucide-react';

export type ContextMenuItem =
  | { type: 'separator'; key: string }
  | {
      type: 'action';
      key: string;
      label: string;
      shortcut?: string;
      icon?: ReactNode;
      disabled?: boolean;
      reason?: string | null;
      danger?: boolean;
      onSelect: () => void;
    };

export type FileContextMenuProps = {
  open: boolean;
  x: number;
  y: number;
  title: string;
  subtitle?: string | null;
  readonlyNotice?: string | null;
  items: ContextMenuItem[];
  portalContainer?: Element | null;
  onClose: (restoreFocus?: boolean) => void;
  onFeedback?: (message: string) => void;
  onPasteFallback?: () => void;
};

export function FileContextMenu({
  open,
  x,
  y,
  title,
  subtitle,
  readonlyNotice,
  items,
  portalContainer,
  onClose,
  onFeedback,
  onPasteFallback,
}: FileContextMenuProps) {
  const menuRef = useRef<HTMLDivElement>(null);
  const [coords, setCoords] = useState({ left: x, top: y });

  useLayoutEffect(() => {
    if (!open) return;
    const el = menuRef.current;
    if (!el) {
      setCoords({ left: x, top: y });
      return;
    }
    const rect = el.getBoundingClientRect();
    const margin = 8;
    const maxLeft = Math.max(margin, window.innerWidth - rect.width - margin);
    const maxTop = Math.max(margin, window.innerHeight - rect.height - margin);
    setCoords({
      left: Math.min(Math.max(margin, x), maxLeft),
      top: Math.min(Math.max(margin, y), maxTop),
    });
  }, [open, x, y, items.length, readonlyNotice]);

  useEffect(() => {
    if (!open) return;
    const menu = menuRef.current;
    menu?.focus({ preventScroll: true });
    const initialX = window.scrollX, initialY = window.scrollY;

    const handlePointerDown = (event: PointerEvent) => {
      if (menuRef.current && event.target instanceof Node && !menuRef.current.contains(event.target)) {
        onClose(false);
      }
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        onClose(true);
        return;
      }

      const mod = event.ctrlKey || event.metaKey;
      const lower = event.key.toLowerCase();

      if (mod && lower === 'c') {
        event.preventDefault();
        event.stopPropagation();
        const item = items.find(
          i => i.type === 'action' && (i.key === 'copy' || i.shortcut === 'Ctrl+C')
        ) as Extract<ContextMenuItem, { type: 'action' }> | undefined;
        onClose(true);
        if (item) {
          if (!item.disabled) {
            item.onSelect();
          } else if (item.reason && onFeedback) {
            onFeedback(item.reason);
          }
        }
        return;
      }

      if (mod && lower === 'x') {
        event.preventDefault();
        event.stopPropagation();
        const item = items.find(
          i => i.type === 'action' && (i.key === 'cut' || i.shortcut === 'Ctrl+X')
        ) as Extract<ContextMenuItem, { type: 'action' }> | undefined;
        onClose(true);
        if (item) {
          if (!item.disabled) {
            item.onSelect();
          } else if (item.reason && onFeedback) {
            onFeedback(item.reason);
          }
        }
        return;
      }

      if (mod && lower === 'v') {
        event.preventDefault();
        event.stopPropagation();
        const enabledPaste = items.find(
          i => i.type === 'action' && (i.key === 'paste-copy' || i.key === 'paste-move' || i.shortcut === 'Ctrl+V') && !i.disabled
        ) as Extract<ContextMenuItem, { type: 'action' }> | undefined;
        const anyPaste = items.find(
          i => i.type === 'action' && (i.key === 'paste-copy' || i.key === 'paste-move' || i.shortcut === 'Ctrl+V')
        ) as Extract<ContextMenuItem, { type: 'action' }> | undefined;

        onClose(true);
        if (enabledPaste) {
          enabledPaste.onSelect();
        } else if (anyPaste) {
          if (anyPaste.reason && onFeedback) {
            onFeedback(anyPaste.reason);
          }
        } else if (onPasteFallback) {
          onPasteFallback();
        }
        return;
      }

      if (event.key === 'F2') {
        const item = items.find(
          i => i.type === 'action' && (i.key === 'rename' || i.shortcut === 'F2')
        ) as Extract<ContextMenuItem, { type: 'action' }> | undefined;
        if (item) {
          event.preventDefault();
          event.stopPropagation();
          onClose(true);
          if (!item.disabled) {
            item.onSelect();
          } else if (item.reason && onFeedback) {
            onFeedback(item.reason);
          }
        }
        return;
      }

      if (event.key === 'Delete') {
        const item = items.find(
          i => i.type === 'action' && (i.key === 'delete' || i.shortcut === 'Del')
        ) as Extract<ContextMenuItem, { type: 'action' }> | undefined;
        if (item) {
          event.preventDefault();
          event.stopPropagation();
          onClose(true);
          if (!item.disabled) {
            item.onSelect();
          } else if (item.reason && onFeedback) {
            onFeedback(item.reason);
          }
        }
        return;
      }
    };
    const handleBlur = () => onClose(false);
    const handleScroll = (event: Event) => {
      // A pending scroll event from bringing the trigger into view can arrive
      // after the menu opens. Its anchor has not moved since measurement.
      if (event.target === document && window.scrollX === initialX && window.scrollY === initialY) return;
      if (menuRef.current && event.target instanceof Node && menuRef.current.contains(event.target)) {
        return;
      }
      onClose(false);
    };

    const dialogEl = portalContainer instanceof HTMLDialogElement ? portalContainer : null;
    const handleDialogCancel = (event: Event) => {
      event.preventDefault();
      event.stopPropagation();
      onClose(true);
    };

    window.addEventListener('pointerdown', handlePointerDown, true);
    window.addEventListener('keydown', handleKeyDown, true);
    window.addEventListener('blur', handleBlur);
    window.addEventListener('scroll', handleScroll, true);
    dialogEl?.addEventListener('cancel', handleDialogCancel, true);
    return () => {
      window.removeEventListener('pointerdown', handlePointerDown, true);
      window.removeEventListener('keydown', handleKeyDown, true);
      window.removeEventListener('blur', handleBlur);
      window.removeEventListener('scroll', handleScroll, true);
      dialogEl?.removeEventListener('cancel', handleDialogCancel, true);
    };
  }, [open, onClose, portalContainer]);

  if (!open || typeof document === 'undefined') return null;

  const handleMenuKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    const buttons = Array.from(
      menuRef.current?.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)') || [],
    );
    if (!buttons.length) return;
    const currentIndex = buttons.indexOf(document.activeElement as HTMLButtonElement);
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      const next = currentIndex < 0 ? 0 : (currentIndex + 1) % buttons.length;
      buttons[next].focus();
    } else if (event.key === 'ArrowUp') {
      event.preventDefault();
      const prev = currentIndex <= 0 ? buttons.length - 1 : currentIndex - 1;
      buttons[prev].focus();
    } else if (event.key === 'Home') {
      event.preventDefault();
      buttons[0].focus();
    } else if (event.key === 'End') {
      event.preventDefault();
      buttons[buttons.length - 1].focus();
    }
  };

  return createPortal(
    <div
      ref={menuRef}
      role="menu"
      tabIndex={-1}
      aria-label={`${title} 操作菜单`}
      className="file-context-menu"
      style={{ left: coords.left, top: coords.top }}
      onContextMenu={event => {
        event.preventDefault();
        event.stopPropagation();
      }}
      onKeyDown={handleMenuKeyDown}
    >
      <div className="file-context-menu-header">
        <div className="file-context-menu-title font-mono-code" title={title}>{title}</div>
        {subtitle && <div className="file-context-menu-subtitle font-mono-code" title={subtitle}>{subtitle}</div>}
        {readonlyNotice && (
          <div className="file-context-menu-ro" role="status">
            <Lock size={11} aria-hidden="true" />
            <span>只读：{readonlyNotice}</span>
          </div>
        )}
      </div>
      <div className="file-context-menu-items">
        {items.map(item => {
          if (item.type === 'separator') {
            return <div key={item.key} role="separator" className="file-context-menu-sep" />;
          }
          return (
            <button
              key={item.key}
              type="button"
              role="menuitem"
              className={`file-context-menu-item ${item.danger ? 'is-danger' : ''}`}
              disabled={item.disabled}
              title={item.reason || undefined}
              onClick={() => {
                if (item.disabled) return;
                onClose(true);
                item.onSelect();
              }}
            >
              <span className="file-context-menu-icon" aria-hidden="true">{item.icon}</span>
              <span className="file-context-menu-label">{item.label}</span>
              {item.shortcut ? (
                <span className="file-context-menu-shortcut font-mono-code">{item.shortcut}</span>
              ) : null}
            </button>
          );
        })}
      </div>
    </div>,
    portalContainer || document.body,
  );
}
