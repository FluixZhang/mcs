import { Minus } from 'lucide-react';

/** Hide a task without interrupting it. Keep the action visible even on narrow screens. */
export function TaskMinimizeButton({ onClick, label }: { onClick: () => void; label?: string }) {
  return <button type="button" className="ui-btn shrink-0 whitespace-nowrap" aria-label={label} onClick={onClick}>
    <Minus size={16} aria-hidden="true" />最小化
  </button>;
}
