import { ChevronDown, ChevronRight, RefreshCw, Search, X } from 'lucide-react';
import { resolveSearchHitAction, type SearchResults, type ViewerMode } from './api';
import { SearchHitRow } from './FileVisuals';

type FileSearchPanelProps = {
  query: string;
  include: string;
  includeOpen: boolean;
  includeLogs: boolean;
  results: SearchResults | null;
  searching: boolean;
  busy: boolean;
  selectedPath?: string;
  page: number;
  onQueryChange: (value: string) => void;
  onIncludeChange: (value: string) => void;
  onToggleIncludeOpen: () => void;
  onIncludeLogsChange: (checked: boolean) => void;
  onSearch: () => void;
  onCancelToExplorer: () => void;
  onPageChange: (page: number) => void;
  onOpenDirectory: (path: string) => void;
  onOpenFile: (path: string, line?: number, targetMode?: ViewerMode) => void;
};

export function FileSearchPanel({
  query,
  include,
  includeOpen,
  includeLogs,
  results,
  searching,
  busy,
  selectedPath,
  page,
  onQueryChange,
  onIncludeChange,
  onToggleIncludeOpen,
  onIncludeLogsChange,
  onSearch,
  onCancelToExplorer,
  onPageChange,
  onOpenDirectory,
  onOpenFile,
}: FileSearchPanelProps) {
  const hasSearchInput = !!query.trim() || !!include.trim();
  const rowCount = results?.hits.length || 0;
  const lastPage = Math.max(0, Math.ceil(rowCount / 100) - 1);
  const visiblePage = Math.min(page, lastPage);

  return (
    <>
      {/* Recursive Search Panel */}
      <div className="file-search-panel">
        <div className="file-search-bar">
          <div className="file-search-input-group">
            <Search size={13} className="file-search-icon" />
            <input
              aria-label="搜索文件内容"
              className="file-search-input font-mono-code"
              placeholder="搜索文件内容或路径… [回车]"
              value={query}
              onChange={event => onQueryChange(event.target.value)}
              onKeyDown={event => {
                if (event.key === 'Enter') onSearch();
              }}
            />
            {query && (
              <button
                type="button"
                className="file-search-clear-btn"
                onClick={() => onQueryChange('')}
                aria-label="清除搜索输入"
                title="清除"
              >
                <X size={12} />
              </button>
            )}
          </div>

          <div className="file-search-options">
            <button
              type="button"
              className={`file-button mc-btn mc-btn-gray file-search-include-toggle ${include.trim() ? 'has-value' : ''}`}
              aria-expanded={includeOpen}
              onClick={onToggleIncludeOpen}
            >
              {includeOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
              <span>路径筛选 (include)</span>
              {include.trim() && <span className="file-search-include-dot" aria-label="已设置路径筛选">●</span>}
            </button>

            <label className="file-search-checkbox font-mono-code" title="勾选包含 logs/ 与 crash-reports/ 目录的文本内容">
              <input
                type="checkbox"
                checked={includeLogs}
                onChange={event => onIncludeLogsChange(event.target.checked)}
              />
              <span>含日志</span>
            </label>

            <button
              type="button"
              className="file-button mc-btn mc-btn-cyan file-search-submit"
              disabled={!hasSearchInput || busy || searching}
              title={searching ? '正在检索文件' : busy ? '当前有操作进行中' : !hasSearchInput ? '请输入搜索关键词或路径筛选条件' : '开始搜索'}
              onClick={onSearch}
            >
              <Search size={12} />
              <span>{searching ? '检索中…' : '搜索'}</span>
            </button>

            {(searching || results) && (
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray file-search-cancel"
                onClick={onCancelToExplorer}
              >
                <span>{searching ? '取消搜索' : '返回目录'}</span>
              </button>
            )}
          </div>

          {includeOpen && (
            <div className="file-search-include-box">
              <div className="file-search-input-group">
                <input
                  aria-label="路径筛选 include"
                  className="file-search-input font-mono-code"
                  placeholder="如 config/**/*.toml, *.json（逗号分隔）"
                  value={include}
                  onChange={event => onIncludeChange(event.target.value)}
                  onKeyDown={event => {
                    if (event.key === 'Enter') onSearch();
                  }}
                />
                {include && (
                  <button
                    type="button"
                    className="file-search-clear-btn"
                    onClick={() => onIncludeChange('')}
                    aria-label="清除 include 筛选"
                    title="清除"
                  >
                    <X size={12} />
                  </button>
                )}
              </div>
              <p className="file-search-include-hint font-mono-code">
                {query.trim()
                  ? '非空关键词：按文本内容检索，并用 include 限定路径。'
                  : '关键词留空：按 include 检索匹配的实例文件与目录。'}
              </p>
            </div>
          )}
        </div>

        {searching && (
          <div className="file-search-status is-searching" role="status">
            <div className="flex items-center gap-2">
              <RefreshCw size={12} className="spin" />
              <span className="font-mono-code">正在检索文件…</span>
            </div>
          </div>
        )}

        {results && !searching && (
          <div
            className={`file-search-status ${results.partial ? 'is-partial' : 'is-complete'}`}
            role="status"
          >
            <span className="file-search-status-text font-mono-code">
              搜索结果：已扫描 <strong>{results.scanned}</strong> 项，命中 <strong>{results.hits.length}</strong> 条
              {results.partial && (
                <span className="partial-badge font-pixel"> · 达到上限，结果已截断</span>
              )}
            </span>
            <button
              type="button"
              className="file-search-exit-link font-pixel"
              onClick={onCancelToExplorer}
            >
              [返回目录]
            </button>
          </div>
        )}
      </div>

      <div className="file-entries mc-scrollbar" aria-busy={searching}>
        {!results && !searching && (
          <p className="file-hint">输入关键词按内容搜索，或展开 include 筛选路径检索文件与目录。内容搜索不包含受保护配置。</p>
        )}
        {searching && <p className="file-hint">搜索中…</p>}
        {results?.hits.slice(visiblePage * 100, (visiblePage + 1) * 100).map((hit, index) => (
          <SearchHitRow
            key={`${hit.kind || 'file'}:${hit.path}:${hit.line ?? 0}:${index}`}
            path={hit.path}
            kind={hit.kind}
            line={hit.line}
            snippet={hit.snippet}
            isSelected={selectedPath === hit.path}
            disabled={busy}
            onClick={() => {
              const action = resolveSearchHitAction(hit);
              if (action.type === 'directory') onOpenDirectory(action.path);
              else onOpenFile(action.path, action.line, action.targetMode);
            }}
          />
        ))}
        {results && !results.hits.length && (
          <p className="file-hint">{results.partial ? '当前已扫描范围没有匹配项' : '没有搜索匹配项'}</p>
        )}
      </div>

      {/* Pagination Toolbar */}
      {rowCount > 0 && (
        <div className="file-pagination">
          <span className="file-pagination-info font-mono-code">
            已{results ? '返回' : '加载'} {rowCount} 项 · 第 {visiblePage * 100 + 1}–{Math.min((visiblePage + 1) * 100, rowCount)} 条
          </span>
          <div className="file-pagination-actions">
            <button
              type="button"
              className="file-button mc-btn mc-btn-gray"
              disabled={visiblePage === 0 || busy}
              onClick={() => onPageChange(visiblePage - 1)}
            >
              上一页
            </button>
            <span className="file-pagination-page font-pixel">
              {visiblePage + 1}/{lastPage + 1}
            </span>
            <button
              type="button"
              className="file-button mc-btn mc-btn-gray"
              disabled={visiblePage === lastPage || busy}
              onClick={() => onPageChange(visiblePage + 1)}
            >
              下一页
            </button>
          </div>
        </div>
      )}
    </>
  );
}
