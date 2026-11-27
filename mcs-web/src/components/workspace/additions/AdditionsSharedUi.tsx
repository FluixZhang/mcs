import React from 'react';
import { AlertTriangle, Package } from 'lucide-react';

export const safeIconSrc = (url?: string | null) => {
  if (!url) return undefined;
  if (/^\/api\/instances\/[A-Za-z0-9_-]+\/mod-assets\/[A-Za-z0-9._-]+$/.test(url)) return url;
  try {
    const parsed = new URL(url);
    if (['https:', 'http:'].includes(parsed.protocol)) return parsed.href;
  } catch {
    // invalid url
  }
  return undefined;
};

export const ModIconSmall: React.FC<{ url?: string | null }> = ({ url }) => {
  const src = safeIconSrc(url);
  return (
    <span aria-hidden="true" className="relative flex h-8 w-8 shrink-0 items-center justify-center overflow-hidden border border-black bg-[#151813] text-[#718465]">
      <Package size={16} />
      {src && (
        <img
          key={src}
          src={src}
          alt=""
          className="absolute inset-0 h-full w-full object-contain"
          onError={e => {
            e.currentTarget.style.display = 'none';
          }}
        />
      )}
    </span>
  );
};

interface UnknownLockAlertProps {
  unknownCancelLocked: boolean;
  actionLabel: string;
  onAction: () => void;
}

export const UnknownLockAlert: React.FC<UnknownLockAlertProps> = ({
  unknownCancelLocked,
  actionLabel,
  onAction,
}) => (
  <div
    role="alert"
    className="border-2 border-[#802f2f] bg-[#291414] p-3 text-[#f09c9c] flex flex-wrap items-center justify-between gap-3"
  >
    <div className="flex items-center gap-2">
      <AlertTriangle size={16} className="shrink-0 text-[#f7adad]" />
      <span>
        {unknownCancelLocked ? '取消请求' : '上一次操作'}的结果尚未确认。请先核实状态。
      </span>
    </div>
    <button
      type="button"
      onClick={onAction}
      className="mc-btn mc-btn-green !px-3 !py-1 text-xs font-bold shrink-0"
    >
      {actionLabel}
    </button>
  </div>
);

interface ActiveBatchAlertProps {
  message: string;
  onContinue: () => void;
}

export const ActiveBatchAlert: React.FC<ActiveBatchAlertProps> = ({ message, onContinue }) => (
  <div
    role="alert"
    className="border border-[#684333] bg-[#2b211a] p-3 text-xs text-[#edb49a] flex flex-wrap items-center justify-between gap-3"
  >
    <span>{message}</span>
    <button
      type="button"
      onClick={onContinue}
      className="mc-btn mc-btn-gray !px-3 !py-1 text-xs shrink-0"
    >
      继续添加
    </button>
  </div>
);
