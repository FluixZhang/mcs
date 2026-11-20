import { useState } from 'react';
import { File, X } from 'lucide-react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { formatBytes, NbtPreview } from '../files/NbtPreview';
import { formatMtime } from '../files/FileVisuals';
import { parentPath, type Directory, type FileEntry } from '../files/api';
import { useWorldRead } from './worldApi';
import { hasWorldNbt } from './worldFile';

function FileNbtDialog({ files, file, close }: { files: string; file: FileEntry; close: () => void }) {
  const directory = useWorldRead<Directory>(
    `${files}?${new URLSearchParams({ path: parentPath(file.path) })}`,
  );
  const current = directory.data?.entries.find((e) => e.path === file.path);
  return (
    <WorkspaceDialog wide title={`NBT · ${file.name}`} onClose={close}>
      {current && hasWorldNbt(current) ? (
        <NbtPreview base={files} path={current.path} revision={current.revision} onReload={directory.retry} />
      ) : (
        <p role="status">
          {directory.error || (directory.data ? '文件不可预览' : '读取中…')}{' '}
          {(directory.error || directory.data) && <button onClick={directory.retry}>重试</button>}
        </p>
      )}
    </WorkspaceDialog>
  );
}

export function WorldFileDetails({
  files,
  file,
  close,
}: {
  files: string;
  file: FileEntry;
  close: () => void;
}) {
  const [opened, setOpened] = useState(false);
  return (
    <section className="world-detail mc-panel-sub" aria-label="文件详情">
      <header>
        <File size={14} />
        <h3 className="font-pixel">文件详情</h3>
        <button className="mc-btn mc-btn-gray ml-auto" aria-label="关闭文件详情" onClick={close}>
          <X size={13} />
        </button>
      </header>
      <div className="world-detail-row">
        <code className="break-all" title={file.path}>
          {file.name}
        </code>
        <span>{formatBytes(file.size)}</span>
        {file.mtime ? <time>{formatMtime(file.mtime)}</time> : null}
        {hasWorldNbt(file) && (
          <button className="mc-btn mc-btn-gray" onClick={() => setOpened(true)}>
            查看 NBT
          </button>
        )}
      </div>
      {opened && <FileNbtDialog files={files} file={file} close={() => setOpened(false)} />}
    </section>
  );
}
