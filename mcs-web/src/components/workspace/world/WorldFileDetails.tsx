import { useContext, useState } from 'react';
import { ImagePreview } from '../files/ImagePreview';
import { formatMtime } from '../files/FileVisuals';
import { formatBytes, NbtPreview } from '../files/NbtPreview';
import { OpenWith } from '../files/OpenWith';
import { parentPath, type Directory, type FileEntry, type ViewerMode } from '../files/api';
import { useWorldRead } from './worldApi';
import { WorldGuardContext } from './WorldGuard';
import { WorldText } from './WorldText';

function FileContents({
  files,
  base,
  file,
  stopped,
  reload,
  onSaved,
  manual,
  setManual,
}: {
  files: string;
  base: string;
  file: FileEntry;
  stopped: boolean;
  reload: () => void;
  onSaved: (notice: string) => void;
  manual: ViewerMode | null;
  setManual: (mode: ViewerMode | null) => void;
}) {
  const register = useContext(WorldGuardContext);
  const [imageError, setImageError] = useState('');
  const [resumeSlot, setResumeSlot] = useState<number>();
  const [reloadSeq, setReloadSeq] = useState(0);
  const mode = manual ?? file.default_viewer ?? 'info';
  const option = file.viewers?.find((v) => v.id === mode);
  const available =
    option?.available ??
    (mode === 'text' ? file.capabilities.read : mode === 'image' && file.capabilities.preview_image);
  const select = (mode: ViewerMode | null) => {
    setImageError('');
    setResumeSlot(undefined);
    onSaved('');
    setManual(mode);
  };
  return (
    <>
      <OpenWith entry={file} currentMode={mode} onSelectMode={select} onResetDefault={() => select(null)} />
      {mode === 'info' ? (
        <div className="file-info">
          <dl>
            <dt>大小</dt>
            <dd>{formatBytes(file.size)}</dd>
            <dt>修改时间</dt>
            <dd>{formatMtime(file.mtime)}</dd>
          </dl>
        </div>
      ) : !available ? (
        <p role="status">此打开方式不可用</p>
      ) : mode === 'text' ? (
        <WorldText base={base} path={file.path} stopped={stopped} onSaved={onSaved} />
      ) : mode === 'image' ? (
        imageError ? (
          <p role="alert">
            {imageError} <button onClick={reload}>重试</button>
          </p>
        ) : (
          <ImagePreview base={files} path={file.path} revision={file.revision} onFailure={setImageError} />
        )
      ) : (
        <NbtPreview
          key={`${file.path}:${reloadSeq}`}
          base={files}
          path={file.path}
          revision={file.revision}
          onGuard={register}
          editBase={stopped ? base : undefined}
          initialSlot={resumeSlot}
          onReload={(slot) => {
            setResumeSlot(slot);
            setReloadSeq((n) => n + 1);
            reload();
          }}
          onSaved={(result) => onSaved(result.audit_pending ? '已保存 · 操作日志待核对' : '已保存')}
        />
      )}
    </>
  );
}

export function WorldFileDetails({
  files,
  base,
  file,
  stopped,
}: {
  files: string;
  base: string;
  file: FileEntry;
  stopped: boolean;
}) {
  const directory = useWorldRead<Directory>(
    `${files}?${new URLSearchParams({ path: parentPath(file.path) })}`,
  );
  const current = directory.data?.entries.find((e) => e.path === file.path && e.kind === 'file');
  const [manual, setManual] = useState<ViewerMode | null>(null);
  const [notice, setNotice] = useState('');
  return (
    <section className="world-main world-file-preview mc-panel-sub" aria-label="文件内容">
      <header className="world-file-header">
        <code>{file.path}</code>
        {!stopped && <small>只读 · 停服后可编辑</small>}
      </header>
      {notice && <p role="status">{notice}</p>}
      {directory.error ? (
        <p role="alert">
          {directory.error} <button onClick={directory.retry}>重试</button>
        </p>
      ) : !directory.data ? (
        <p role="status">读取中…</p>
      ) : !current ? (
        <p role="alert">文件已不存在</p>
      ) : (
        <FileContents
          manual={manual}
          setManual={setManual}
          files={files}
          base={base}
          file={current}
          stopped={stopped}
          reload={directory.retry}
          onSaved={setNotice}
        />
      )}
    </section>
  );
}
