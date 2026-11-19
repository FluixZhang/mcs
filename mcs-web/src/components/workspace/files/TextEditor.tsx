import { useEffect, useRef, useState } from 'react';
import type { TextDocument } from './api';
import { GitDiffViewer } from './gitDiff.tsx';

// Textareas normalize newlines: keep encoding metadata outside the editable buffer.
export function editorText(document: TextDocument) { return document.content.replace(/^\uFEFF/, '').replace(/\r\n/g, '\n'); }
export function originalText(document: TextDocument, value: string) {
  const crlf = document.newline.toLowerCase() === 'crlf' || document.content.includes('\r\n');
  return (document.bom || document.content.startsWith('\uFEFF') ? '\uFEFF' : '') + (crlf ? value.replace(/\n/g, '\r\n') : value);
}
export const mixedNewlines = (document: TextDocument) => /\r(?!\n)/.test(document.content) || (document.content.includes('\r\n') && /(^|[^\r])\n/.test(document.content));

export function TextEditor({ value, onChange, editable, line = 1, onSave, searchOpen, onOpenSearch, onCloseSearch, info }: {
  value: string; onChange: (value: string) => void; editable: boolean; line?: number; onSave: () => void;
  searchOpen: boolean; onOpenSearch: () => void; onCloseSearch: () => void; info: string;
}) {
  const textarea = useRef<HTMLTextAreaElement>(null);
  const gutter = useRef<HTMLDivElement>(null);
  const finder = useRef<HTMLInputElement>(null);
  const wasSearching = useRef(false);
  const [find, setFind] = useState('');
  const [position, setPosition] = useState(1);
  const [findResult, setFindResult] = useState('');
  const lines = value.split('\n');
  const prevEditable = useRef(editable);
  useEffect(() => {
    if (editable && !prevEditable.current) {
      textarea.current?.focus();
    }
    prevEditable.current = editable;
  }, [editable]);
  useEffect(() => {
    const node = textarea.current; if (!node) return;
    const bounded = Math.max(1, Math.min(line, lines.length));
    const offset = lines.slice(0, bounded - 1).reduce((sum, text) => sum + text.length + 1, 0);
    if (document.activeElement === node) {
      node.focus();
    }
    node.setSelectionRange(offset, offset);
    node.scrollTop = (bounded - 1) * 20;
    setPosition(bounded);
  }, [line]);
  useEffect(() => {
    if (searchOpen) { finder.current?.focus(); finder.current?.select(); }
    else if (wasSearching.current) textarea.current?.focus();
    wasSearching.current = searchOpen;
  }, [searchOpen]);
  const search = () => {
    const node = textarea.current; if (!node || !find) return;
    const haystack = value.toLocaleLowerCase(), needle = find.toLocaleLowerCase();
    let index = haystack.indexOf(needle, node.selectionEnd);
    if (index < 0) index = haystack.indexOf(needle);
    if (index < 0) { setFindResult('未找到'); return; }
    setFindResult('');
    const target = value.slice(0, index).split('\n').length;
    node.focus(); node.setSelectionRange(index, index + find.length); node.scrollTop = (target - 1) * 20; setPosition(target);
  };
  return <div className="file-editor" onKeyDown={event => {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'f') { event.preventDefault(); onOpenSearch(); finder.current?.focus(); }
    if (event.key === 'Escape' && searchOpen) { event.preventDefault(); event.stopPropagation(); onCloseSearch(); }
  }}>
    {searchOpen && <div className="file-toolbar file-editor-toolbar">
      <div className="file-editor-find-wrap">
        <input ref={finder} className="file-editor-find-input font-mono-code" aria-label="编辑器内查找" placeholder="查找文本… [回车]" value={find}
          onChange={event => { setFind(event.target.value); setFindResult(''); }} onKeyDown={event => { if (event.key === 'Enter') { event.preventDefault(); search(); } }} />
        {findResult && <span className="file-find-result">{findResult}</span>}
      </div>
      <button type="button" className="file-button mc-btn mc-btn-gray" onClick={search} disabled={!find}>下一个</button>
      <button type="button" className="file-button mc-btn mc-btn-gray" onClick={onCloseSearch} aria-label="关闭查找" title="关闭查找 (Esc)">×</button>
    </div>}
    <div className="file-text-area">
      <div ref={gutter} className="file-line-numbers" aria-hidden="true">{lines.map((_, index) => index + 1).join('\n')}</div>
      <textarea ref={textarea} aria-label={editable ? '编辑文件内容' : '只读文件内容'} spellCheck={false} autoCapitalize="off" autoCorrect="off" readOnly={!editable} wrap="off" value={value}
        onChange={event => onChange(event.target.value)} onSelect={event => setPosition(value.slice(0, event.currentTarget.selectionStart).split('\n').length)}
        onScroll={event => { if (gutter.current) gutter.current.scrollTop = event.currentTarget.scrollTop; }}
        onKeyDown={event => { if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') { event.preventDefault(); onSave(); } }} />
    </div>
    <div className="file-editor-status font-mono-code">
      <span>第 {position} 行 · 共 {lines.length} 行 · {editable ? '编辑中' : '只读预览'}</span>
      <span>{info}</span>
    </div>
  </div>;
}

export function ChangeComparison({
  original,
  changed,
  originalTitle = '保存前',
  changedTitle = '当前编辑',
}: {
  original: string;
  changed: string;
  originalTitle?: string;
  changedTitle?: string;
}) {
  return (
    <div className="file-diff-editor-view">
      <GitDiffViewer
        original={original}
        changed={changed}
        originalTitle={originalTitle}
        changedTitle={changedTitle}
      />
    </div>
  );
}
