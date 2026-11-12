import { useEffect, useRef, useState } from 'react';
import type { TextDocument } from './api';

// Textareas normalize newlines: keep encoding metadata outside the editable buffer.
export function editorText(document: TextDocument) { return document.content.replace(/^\uFEFF/, '').replace(/\r\n/g, '\n'); }
export function originalText(document: TextDocument, value: string) {
  const crlf = document.newline.toLowerCase() === 'crlf' || document.content.includes('\r\n');
  return (document.bom || document.content.startsWith('\uFEFF') ? '\uFEFF' : '') + (crlf ? value.replace(/\n/g, '\r\n') : value);
}
export const mixedNewlines = (document: TextDocument) => /\r(?!\n)/.test(document.content) || (document.content.includes('\r\n') && /(^|[^\r])\n/.test(document.content));

export function TextEditor({ value, onChange, editable, line = 1, onSave }: { value: string; onChange: (value: string) => void; editable: boolean; line?: number; onSave: () => void }) {
  const textarea = useRef<HTMLTextAreaElement>(null);
  const gutter = useRef<HTMLDivElement>(null);
  const finder = useRef<HTMLInputElement>(null);
  const [find, setFind] = useState('');
  const [wrap, setWrap] = useState(false);
  const [position, setPosition] = useState(1);
  const [jump, setJump] = useState(String(line));
  const [findResult, setFindResult] = useState('');
  const locate = (target: number) => {
    const node = textarea.current; if (!node) return;
    const bounded = Math.max(1, Math.min(target, value.split('\n').length));
    const offset = value.split('\n').slice(0, bounded - 1).reduce((length, text) => length + text.length + 1, 0);
    node.focus(); node.setSelectionRange(offset, offset); node.scrollTop = (bounded - 1) * 20; setPosition(bounded);
  };
  useEffect(() => { locate(line); }, [line]);
  const search = () => {
    const node = textarea.current; if (!node || !find) return;
    const start = node.selectionEnd;
    let index = value.toLocaleLowerCase().indexOf(find.toLocaleLowerCase(), start);
    if (index < 0) index = value.toLocaleLowerCase().indexOf(find.toLocaleLowerCase());
    if (index < 0) { setFindResult('未找到'); return; }
    setFindResult(''); locate(value.slice(0, index).split('\n').length); node.setSelectionRange(index, index + find.length);
  };
  return <div className="file-editor">
    <div className="file-toolbar file-editor-toolbar">
      <div className="file-editor-find-wrap">
        <input ref={finder} className="file-editor-find-input font-mono-code" aria-label="编辑器内查找" placeholder="文本内查找… [回车]" value={find} onChange={event => setFind(event.target.value)} onKeyDown={event => { if (event.key === 'Enter') search(); }} />
        {findResult && <span className="file-find-result font-pixel">{findResult}</span>}
      </div>
      <button type="button" className="file-button mc-btn mc-btn-gray" onClick={search} disabled={!find}>下一个</button>
      <label>行 <input className="file-line-input font-mono-code" aria-label="跳转行号" type="number" min="1" value={jump} onChange={event => setJump(event.target.value)} onKeyDown={event => { if (event.key === 'Enter') locate(Number(jump) || 1); }} /></label>
      <button type="button" className="file-button mc-btn mc-btn-gray" onClick={() => locate(Number(jump) || 1)}>跳转</button>
      <label><input type="checkbox" checked={wrap} onChange={event => setWrap(event.target.checked)} /> 换行</label>
    </div>
    <div className="file-text-area">
      {!wrap && <div ref={gutter} className="file-line-numbers" aria-hidden="true">{Array.from({ length: value.split('\n').length }, (_, index) => index + 1).join('\n')}</div>}
      <textarea ref={textarea} aria-label={editable ? '编辑文件内容' : '只读文件内容'} spellCheck={false} autoCapitalize="off" autoCorrect="off" readOnly={!editable} wrap={wrap ? 'soft' : 'off'} value={value} onChange={event => onChange(event.target.value)} onSelect={event => setPosition(value.slice(0, event.currentTarget.selectionStart).split('\n').length)} onScroll={event => { if (gutter.current) gutter.current.scrollTop = event.currentTarget.scrollTop; }} onKeyDown={event => {
        if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') { event.preventDefault(); onSave(); }
        if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'f') { event.preventDefault(); finder.current?.focus(); }
      }} />
    </div>
    <div className="file-editor-status font-mono-code">
      <span>第 {position} 行 · 共 {value.split('\n').length} 行</span>
      <span>{editable ? '编辑模式 · Ctrl/Cmd+S 保存' : '只读预览模式'} · Ctrl/Cmd+F 查找</span>
    </div>
  </div>;
}

export function ChangeComparison({ original, changed }: { original: string; changed: string }) {
  const before = original.split('\n'); const after = changed.split('\n');
  let prefix = 0; while (prefix < before.length && prefix < after.length && before[prefix] === after[prefix]) prefix++;
  let suffix = 0; while (suffix < before.length - prefix && suffix < after.length - prefix && before[before.length - suffix - 1] === after[after.length - suffix - 1]) suffix++;
  const removed = before.slice(prefix, before.length - suffix); const added = after.slice(prefix, after.length - suffix);
  return <div className="file-diff"><p>首个变化在第 {prefix + 1} 行；以下显示变化区间（含区间内未改动的行）。</p><div className="file-diff-columns"><section><h3>保存前 · {removed.length} 行</h3><pre>{removed.slice(0, 2000).map(text => `− ${text}`).join('\n') || '（无）'}</pre></section><section><h3>当前编辑 · {added.length} 行</h3><pre>{added.slice(0, 2000).map(text => `+ ${text}`).join('\n') || '（无）'}</pre></section></div>{(removed.length > 2000 || added.length > 2000) && <p>比较预览最多显示各 2000 行；保存使用完整编辑内容。</p>}</div>;
}
