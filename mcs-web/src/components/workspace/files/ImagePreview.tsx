import { useEffect, useRef, useState } from 'react';
import { FileFailure } from './api';

export const imageCandidate = (path: string) => /\.(png|jpe?g|gif|webp)$/i.test(path) || path === '.mcs/pack-icon';

export function ImagePreview({ base, path, revision, onFailure }: { base: string; path: string; revision?: string; onFailure: (reason: string) => void }) {
  const [url, setUrl] = useState('');
  const [fit, setFit] = useState(true);
  const [size, setSize] = useState('');
  const currentUrl = useRef('');
  const canvas = useRef<HTMLDivElement>(null);
  useEffect(() => { canvas.current?.scrollTo(0, 0); }, [fit]);
  const fail = useRef(onFailure); fail.current = onFailure;
  useEffect(() => {
    const controller = new AbortController();
    let objectUrl = '';
    setUrl(''); setSize(''); setFit(true);
    void (async () => {
      try {
        const params: Record<string, string> = { path };
        if (revision) params.expected_revision = revision;
        const response = await fetch(`${base}/image?${new URLSearchParams(params)}`, {
          credentials: 'same-origin', cache: 'no-store', signal: controller.signal, headers: { 'X-MCS-Request': '1' },
        });
        if (!response.ok) throw new FileFailure(response.status);
        if (!['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(response.headers.get('content-type') || '')) throw new FileFailure(415);
        const blob = await response.blob();
        if (blob.size > 8 * 1024 * 1024) throw new FileFailure(413);
        if (controller.signal.aborted) return;
        objectUrl = URL.createObjectURL(blob); currentUrl.current = objectUrl; setUrl(objectUrl);
      } catch (error) {
        if (controller.signal.aborted) return;
        fail.current(error instanceof FileFailure
          ? error.status === 415 ? '图片格式、尺寸或帧数不支持预览，可查看文件信息。'
            : error.status === 413 ? '图片超过 8 MiB 预览限制，可查看文件信息。' : error.message
          : '图片读取失败，请重新选择文件重试。');
      }
    })();
    return () => { controller.abort(); currentUrl.current = ''; if (objectUrl) URL.revokeObjectURL(objectUrl); };
  }, [base, path, revision]);
  return <div className="file-image-preview">
    <div className="file-toolbar">
      <button type="button" className="file-button mc-btn mc-btn-gray" onClick={() => setFit(value => !value)}>{fit ? '原始尺寸' : '适应窗口'}</button>
      <span className="font-mono-code">{size || '正在读取图片…'}</span>
    </div>
    <div ref={canvas} className={`file-image-canvas mc-scrollbar ${fit ? 'is-fit' : ''}`}>
      {url && <img src={url} alt={path.split('/').pop() || '图片预览'} draggable={false}
        onLoad={event => { if (currentUrl.current === url) setSize(`${event.currentTarget.naturalWidth} × ${event.currentTarget.naturalHeight}`); }}
        onError={() => { if (currentUrl.current === url) fail.current('图片无法解码，可查看文件信息。'); }} />}
    </div>
  </div>;
}
