import React from 'react';

export type ProgressTone = 'running' | 'success' | 'warning' | 'danger' | 'purple';

interface ProgressBarProps {
  /** Current progress value. Omit (or pass undefined) for indeterminate progress. */
  value?: number;
  /** Maximum value (defaults to 100). Values <= 0 are treated as indeterminate. */
  max?: number;
  /** Semantic color & animation tone (defaults to 'running'). */
  tone?: ProgressTone;
  /** Compact height variant for inline/card meters. */
  size?: 'sm' | 'md';
  /** Accessible label for screen readers and tests (`role="progressbar"`). */
  label?: string;
  className?: string;
}

const TONE_CLASS: Record<ProgressTone, string> = {
  running: 'mc-progress-fill-running',
  success: 'mc-progress-fill-success',
  warning: 'mc-progress-fill-warning',
  danger: 'mc-progress-fill-danger',
  purple: 'mc-progress-fill-purple',
};

export const ProgressBar: React.FC<ProgressBarProps> = ({
  value,
  max = 100,
  tone = 'running',
  size = 'md',
  label,
  className = '',
}) => {
  const determinate =
    typeof value === 'number' &&
    Number.isFinite(value) &&
    typeof max === 'number' &&
    Number.isFinite(max) &&
    max > 0;
  const clampedValue = determinate ? Math.max(0, Math.min(max, value)) : undefined;
  const percent = determinate ? Math.max(0, Math.min(100, (clampedValue! / max) * 100)) : undefined;

  return (
    <div
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={determinate ? max : undefined}
      aria-valuenow={clampedValue}
      className={`mc-progress-bar w-full ${size === 'sm' ? 'mc-progress-bar-sm' : ''} ${className}`.trim()}
    >
      {determinate ? (
        <div
          className={TONE_CLASS[tone]}
          style={{ width: `${percent}%` }}
        />
      ) : (
        <div className={`${TONE_CLASS[tone]} mc-progress-fill-indeterminate`} />
      )}
    </div>
  );
};
