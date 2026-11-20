import { useId, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type PointerEvent } from 'react';

const DEFAULT_WIDTH = 420;
const MIN_WIDTH = 240;
const MAX_WIDTH = 600;
const PREVIEW_MIN_WIDTH = 320;
const HANDLE_WIDTH = 8;
const clamp = (width: number, min: number, max: number) => Math.min(max, Math.max(min, width));

type Drag = { pointerId: number; startX: number; startWidth: number; handle: HTMLDivElement };

export function useFileSidebarResize() {
  const workspaceRef = useRef<HTMLDivElement>(null);
  const sidebarId = useId();
  const [preferredWidth, setPreferredWidth] = useState(DEFAULT_WIDTH);
  const [bounds, setBounds] = useState({ min: MIN_WIDTH, max: MAX_WIDTH });
  const [mobile, setMobile] = useState(false);
  const [dragging, setDragging] = useState(false);
  const drag = useRef<Drag | null>(null);
  const width = clamp(preferredWidth, bounds.min, bounds.max);

  function endDrag() {
    const current = drag.current;
    drag.current = null;
    if (current?.handle.hasPointerCapture(current.pointerId)) current.handle.releasePointerCapture(current.pointerId);
    setDragging(false);
  }

  useLayoutEffect(() => {
    const workspace = workspaceRef.current;
    if (!workspace) return;
    // Keep this breakpoint aligned with files.css's single-pane mobile layout.
    const media = window.matchMedia('(max-width: 768px)');
    const measure = () => {
      endDrag();
      setMobile(media.matches);
      const max = Math.min(MAX_WIDTH, Math.max(0, workspace.clientWidth - PREVIEW_MIN_WIDTH - HANDLE_WIDTH));
      setBounds({ min: Math.min(MIN_WIDTH, max), max });
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(workspace);
    media.addEventListener('change', measure);
    window.addEventListener('blur', endDrag);
    return () => {
      observer.disconnect();
      media.removeEventListener('change', measure);
      window.removeEventListener('blur', endDrag);
      const current = drag.current;
      drag.current = null;
      if (current?.handle.hasPointerCapture(current.pointerId)) current.handle.releasePointerCapture(current.pointerId);
    };
  }, []);

  function onPointerDown(event: PointerEvent<HTMLDivElement>) {
    if (mobile || event.button !== 0 || !event.isPrimary || drag.current) return;
    event.preventDefault();
    event.currentTarget.focus();
    event.currentTarget.setPointerCapture(event.pointerId);
    drag.current = { pointerId: event.pointerId, startX: event.clientX, startWidth: width, handle: event.currentTarget };
    setDragging(true);
  }

  function onPointerMove(event: PointerEvent<HTMLDivElement>) {
    const current = drag.current;
    if (!current || current.pointerId !== event.pointerId) return;
    setPreferredWidth(clamp(current.startWidth + event.clientX - current.startX, bounds.min, bounds.max));
  }

  function onPointerEnd(event: PointerEvent<HTMLDivElement>) {
    if (drag.current?.pointerId === event.pointerId) endDrag();
  }

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (mobile) return;
    if (event.key === 'Escape' && drag.current) {
      event.preventDefault();
      setPreferredWidth(drag.current.startWidth);
      endDrag();
      return;
    }
    const step = event.shiftKey ? 50 : 10;
    let next: number;
    switch (event.key) {
      case 'ArrowLeft': next = width - step; break;
      case 'ArrowRight': next = width + step; break;
      case 'Home': next = bounds.min; break;
      case 'End': next = bounds.max; break;
      case 'Enter': next = DEFAULT_WIDTH; break;
      default: return;
    }
    event.preventDefault();
    endDrag();
    setPreferredWidth(clamp(next, bounds.min, bounds.max));
  }

  return {
    sidebarId,
    workspaceProps: {
      ref: workspaceRef,
      className: `file-workspace${dragging ? ' is-resizing' : ''}`,
      style: { '--file-sidebar-width': `${width}px` } as CSSProperties,
    },
    resizeHandle: (
      <div
        className="file-sidebar-resizer"
        role="separator"
        aria-label="调整文件浏览器宽度"
        aria-orientation="vertical"
        aria-controls={sidebarId}
        aria-valuemin={bounds.min}
        aria-valuemax={bounds.max}
        aria-valuenow={width}
        aria-valuetext={`${width} 像素`}
        tabIndex={mobile ? -1 : 0}
        title="拖动调整宽度；左右方向键微调，Shift 加速，Home/End 最小/最大，Enter 恢复默认"
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerEnd}
        onPointerCancel={onPointerEnd}
        onLostPointerCapture={onPointerEnd}
        onKeyDown={onKeyDown}
        onDoubleClick={() => { endDrag(); setPreferredWidth(DEFAULT_WIDTH); }}
      />
    ),
  };
}
