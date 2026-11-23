import { useCallback, useContext, useEffect, useRef, useState } from 'react';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { editorText, mixedNewlines, originalText, TextEditor } from '../files/TextEditor';
import {
  failureMessage,
  filesRequest,
  outcomeWarning,
  type MutationOutcome,
  type TextDocument,
} from '../files/api';
import type { LeaveGuard } from '../files/FileManager';
import { WorldGuardContext } from './WorldGuard';
import { useWorldRead } from './worldApi';

function TextBuffer({
  value,
  onChange,
  editable,
  onSave,
  info,
}: {
  value: string;
  onChange: (text: string) => void;
  editable: boolean;
  onSave: () => void;
  info: string;
}) {
  const [search, setSearch] = useState(false);
  return (
    <TextEditor
      value={value}
      onChange={onChange}
      editable={editable}
      onSave={onSave}
      info={info}
      searchOpen={search}
      onOpenSearch={() => setSearch(true)}
      onCloseSearch={() => setSearch(false)}
    />
  );
}

function EditDialog({
  base,
  doc,
  writable,
  close,
  saved,
}: {
  base: string;
  doc: TextDocument;
  writable: boolean;
  close: () => void;
  saved: (message: string) => void;
}) {
  const [value, setValue] = useState(() => editorText(doc));
  const [error, setError] = useState(''),
    [busy, setBusy] = useState(false),
    [leave, setLeave] = useState<(() => void) | null>(null);
  const submitting = useRef(false);
  const dirty = value !== editorText(doc);
  const register = useContext(WorldGuardContext);
  const guard = useCallback<LeaveGuard>(
    (next) => {
      if (submitting.current) return false;
      if (dirty) setLeave(() => next);
      else next();
      return true;
    },
    [dirty],
  );
  useEffect(() => {
    register?.(guard);
    return () => register?.(null);
  }, [guard, register]);
  useEffect(() => {
    const warn = (event: BeforeUnloadEvent) => {
      if (dirty || submitting.current) {
        event.preventDefault();
        event.returnValue = '';
      }
    };
    window.addEventListener('beforeunload', warn);
    return () => window.removeEventListener('beforeunload', warn);
  }, [dirty]);
  const cancel = () => guard(close);
  const save = async () => {
    if (submitting.current || !writable || !dirty || error) return;
    submitting.current = true;
    setBusy(true);
    try {
      const outcome = await filesRequest<MutationOutcome>(base, '/text', 'PUT', {
        path: doc.path,
        expected_revision: doc.revision,
        content: originalText(doc, value),
      });
      if (outcome.requires_review || !outcome.revision) setError(outcomeWarning(outcome));
      else saved(outcome.audit_pending ? '已保存 · 操作日志待核对' : '已保存');
    } catch (e) {
      setError(failureMessage(e));
    } finally {
      submitting.current = false;
      setBusy(false);
    }
  };
  return (
    <WorkspaceDialog
      wide
      title={`编辑 · ${doc.path}`}
      onClose={cancel}
      footer={
        <>
          <button type="button" className="ui-btn" disabled={busy} onClick={cancel}>
            取消
          </button>
          <button
            type="button"
            className="ui-btn"
            disabled={busy || !writable || !dirty || !!error}
            onClick={save}
          >
            {busy ? '保存中…' : '保存'}
          </button>
        </>
      }
    >
      <div className="world-text-dialog">
        <TextBuffer
          value={value}
          onChange={setValue}
          editable={writable && !busy && !error}
          onSave={save}
          info={doc.encoding}
        />
      </div>
      {!writable && <p role="status">当前只读，草稿已保留。</p>}
      {error && <p role="alert">{error}</p>}
      {leave && (
        <WorkspaceDialog
          compact
          title="放弃未保存的修改？"
          onClose={() => setLeave(null)}
          footer={
            <>
              <button className="ui-btn" onClick={() => setLeave(null)}>
                继续查看
              </button>
              <button
                className="ui-btn"
                onClick={() => {
                  setLeave(null);
                  leave();
                }}
              >
                放弃修改
              </button>
            </>
          }
        >
          <p>关闭后不会保留当前草稿。</p>
        </WorkspaceDialog>
      )}
    </WorkspaceDialog>
  );
}

export function WorldText({
  base,
  path,
  stopped,
  onSaved,
}: {
  base: string;
  path: string;
  stopped: boolean;
  onSaved: (message: string) => void;
}) {
  const [editing, setEditing] = useState<TextDocument | null>(null);
  const [epoch, setEpoch] = useState(0);
  const close = () => {
    setEditing(null);
    setEpoch((n) => n + 1);
  };
  return (
    <>
      <TextRead
        key={`${stopped}:${epoch}`}
        base={base}
        path={path}
        stopped={stopped}
        onEdit={(doc) => {
          onSaved('');
          setEditing(doc);
        }}
      />
      {editing && (
        <EditDialog
          writable={stopped}
          base={base}
          doc={editing}
          close={close}
          saved={(message) => {
            onSaved(message);
            close();
          }}
        />
      )}
    </>
  );
}

function TextRead({
  base,
  path,
  stopped,
  onEdit,
}: {
  base: string;
  path: string;
  stopped: boolean;
  onEdit: (doc: TextDocument) => void;
}) {
  const {
    data: doc,
    error,
    retry,
  } = useWorldRead<TextDocument>(`${base}/text?${new URLSearchParams({ path })}`);
  if (error)
    return (
      <p role="alert">
        {error} <button onClick={retry}>重试</button>
      </p>
    );
  if (!doc) return <p role="status">读取中…</p>;
  const editable =
    stopped && doc.editable && !doc.truncated && !!doc.revision && doc.path === path && !mixedNewlines(doc);
  return (
    <>
      {editable && (
        <div>
          <button className="ui-btn" onClick={() => onEdit(doc)}>
            编辑
          </button>
        </div>
      )}
      <TextBuffer
        value={editorText(doc)}
        onChange={() => {}}
        editable={false}
        onSave={() => {}}
        info={doc.encoding}
      />
    </>
  );
}
