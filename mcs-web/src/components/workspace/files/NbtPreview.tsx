import React, { useEffect, useRef, useState } from 'react';
import { ChevronDown, ChevronRight, AlertCircle, ArrowLeft, RefreshCw } from 'lucide-react';
import { FileFailure, type NbtApiResponse, type NbtMetadata, type NbtNode, type NbtResponse, type RegionChunk, type RegionResponse } from './api';
import { formatMtime } from './FileVisuals';

const MAX_BRANCHES = 64;
const MAX_TOTAL_NODES = 5000;
const PAGE_SIZE = 100;

export const formatBytes = (bytes?: number) => {
  if (bytes === undefined || !Number.isFinite(bytes)) return '—';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
};

interface Branch {
  children: NbtNode[];
  offset: number;
  total: number;
  loadError?: string;
  failedOffset?: number;
}

function countTotalNodes(branches: Map<number, Branch>): number {
  let count = 1; // root node
  for (const b of branches.values()) {
    count += b.children.length;
  }
  return count;
}

function collectDescendants(id: number, branches: Map<number, Branch>): Set<number> {
  const toDelete = new Set<number>();
  const stack: number[] = [];
  const branch = branches.get(id);
  if (branch) {
    for (const child of branch.children) {
      if (child.id !== null) {
        toDelete.add(child.id);
        stack.push(child.id);
      }
    }
  }
  while (stack.length > 0) {
    const cur = stack.pop()!;
    const curBranch = branches.get(cur);
    if (curBranch) {
      for (const child of curBranch.children) {
        if (child.id !== null && !toDelete.has(child.id)) {
          toDelete.add(child.id);
          stack.push(child.id);
        }
      }
    }
  }
  return toDelete;
}

export interface NbtPreviewProps {
  base: string;
  path: string;
  revision: string;
  /** Optional entry point from an already-read region index. */
  chunk?: { snapshot: string; slot: number };
  onReload: () => void;
  onFailure?: (reason: string) => void;
}

export const NbtPreview: React.FC<NbtPreviewProps> = ({
  base,
  path,
  revision,
  chunk,
  onReload,
  onFailure,
}) => {
  const mountedRef = useRef(true);
  const busyRef = useRef(false);
  const staleRef = useRef(false);
  const activeControllerRef = useRef<AbortController | null>(null);
  const generationRef = useRef(0);

  const [busy, setBusy] = useState(false);
  const [initialLoading, setInitialLoading] = useState(true);
  const [staleError, setStaleError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  // Common response data
  const [kind, setKind] = useState<'nbt' | 'region' | null>(null);
  const [metadata, setMetadata] = useState<NbtMetadata | null>(null);
  const [fileSize, setFileSize] = useState<number>(0);
  const [snapshot, setSnapshot] = useState<string>('');

  // Region specific state
  const [regionSnapshot, setRegionSnapshot] = useState<string>('');
  const [regionMetadata, setRegionMetadata] = useState<NbtMetadata | null>(null);
  const [chunks, setChunks] = useState<RegionChunk[]>([]);
  const [activeChunkSlot, setActiveChunkSlot] = useState<number | null>(null);

  // NBT tree specific state
  const [rootNode, setRootNode] = useState<NbtNode | null>(null);
  const [branchMap, setBranchMap] = useState<Map<number, Branch>>(new Map());
  const [expanded, setExpanded] = useState<Set<number>>(new Set());

  const runRequest = async (
    action: (controller: AbortController, gen: number) => Promise<void>,
    pageErrorHandler?: (error: Error) => void
  ) => {
    if (busyRef.current || staleRef.current || !mountedRef.current) return;
    busyRef.current = true;
    setBusy(true);

    const controller = new AbortController();
    activeControllerRef.current = controller;
    generationRef.current += 1;
    const currentGen = generationRef.current;

    try {
      await action(controller, currentGen);
    } catch (err: unknown) {
      if (mountedRef.current && !controller.signal.aborted && generationRef.current === currentGen) {
        if (err instanceof FileFailure) {
          if (err.status === 409 || err.status === 410) {
            staleRef.current = true;
            generationRef.current += 1;
            setKind(null);
            setRootNode(null);
            setBranchMap(new Map());
            setExpanded(new Set());
            setChunks([]);
            setMetadata(null);
            setRegionSnapshot('');
            setRegionMetadata(null);
            setSnapshot('');
            setActiveChunkSlot(null);
            setInitialLoading(false);
            const msg =
              err.status === 409
                ? '文件版本已变化，快照已失效，请重新读取最新元信息。'
                : 'NBT 快照已过期，请重新读取最新元信息。';
            setStaleError(msg);
            onFailure?.(msg);
            return;
          }
          if (pageErrorHandler && err instanceof Error) {
            pageErrorHandler(err);
          } else {
            const msg = err.message || 'NBT 请求失败';
            setError(msg);
            onFailure?.(msg);
          }
        } else {
          if (pageErrorHandler && err instanceof Error) {
            pageErrorHandler(err);
          } else {
            const msg = '网络连接中断或请求失败，请稍后重试';
            setError(msg);
            onFailure?.(msg);
          }
        }
      }
    } finally {
      if (activeControllerRef.current === controller) {
        activeControllerRef.current = null;
        busyRef.current = false;
        if (mountedRef.current) {
          setBusy(false);
        }
      }
    }
  };

  const loadInitial = () => {
    setInitialLoading(true);
    setError(null);
    setStaleError(null);

    void runRequest(async (controller, currentGen) => {
      try {
        const params = new URLSearchParams({ path, expected_revision: revision });
        if (chunk) {
          params.set('snapshot', chunk.snapshot);
          params.set('chunk', String(chunk.slot));
        }
        const res = await fetch(`${base}/nbt?${params}`, {
          credentials: 'same-origin',
          cache: 'no-store',
          signal: controller.signal,
          headers: { 'X-MCS-Request': '1' },
        });
        if (!mountedRef.current || controller.signal.aborted || generationRef.current !== currentGen || staleRef.current) return;
        if (!res.ok) {
          let msg: string | undefined;
          try {
            const body = await res.json();
            if (body && typeof body.message === 'string') msg = body.message;
          } catch {
            // ignore
          }
          throw new FileFailure(res.status, msg);
        }
        const data = (await res.json()) as NbtApiResponse;
        if (!mountedRef.current || controller.signal.aborted || generationRef.current !== currentGen || staleRef.current) return;

        setKind(data.kind);
        setSnapshot(data.snapshot);
        setFileSize(data.size);
        setMetadata(data.metadata);

        if (data.kind === 'region') {
          const regionRes = data as RegionResponse;
          setRegionSnapshot(regionRes.snapshot);
          setRegionMetadata(regionRes.metadata);
          setChunks(regionRes.chunks || []);
          setActiveChunkSlot(null);
        } else {
          const nbtRes = data as NbtResponse;
          setRootNode(nbtRes.page.node);
          const initialMap = new Map<number, Branch>();
          if (nbtRes.page.node.id !== null) {
            initialMap.set(nbtRes.page.node.id, {
              children: nbtRes.page.children,
              offset: nbtRes.page.offset,
              total: nbtRes.page.total,
            });
          }
          setBranchMap(initialMap);
          setExpanded(new Set(nbtRes.page.node.id !== null ? [nbtRes.page.node.id] : []));
        }
      } finally {
        if (mountedRef.current && generationRef.current === currentGen) {
          setInitialLoading(false);
        }
      }
    });
  };

  useEffect(() => {
    let disposed = false;
    mountedRef.current = true;
    queueMicrotask(() => {
      if (disposed) return;
      loadInitial();
    });
    return () => {
      disposed = true;
      mountedRef.current = false;
      activeControllerRef.current?.abort();
    };
  }, []);

  const collapseNode = (nodeId: number) => {
    if (busyRef.current) return;
    const toDelete = collectDescendants(nodeId, branchMap);
    toDelete.add(nodeId);

    const nextBranches = new Map(branchMap);
    const nextExpanded = new Set(expanded);
    for (const id of toDelete) {
      nextBranches.delete(id);
      nextExpanded.delete(id);
    }
    setBranchMap(nextBranches);
    setExpanded(nextExpanded);
  };

  const toggleNode = (node: NbtNode) => {
    if (busyRef.current || staleRef.current || node.id === null || node.count <= 0) return;
    const nodeId = node.id;

    if (expanded.has(nodeId)) {
      collapseNode(nodeId);
      return;
    }

    if (branchMap.has(nodeId)) {
      const nextExp = new Set(expanded);
      nextExp.add(nodeId);
      setExpanded(nextExp);
      return;
    }

    if (branchMap.size >= MAX_BRANCHES) {
      setError('已达最大分支展开上限（64 个分支），请折叠部分节点后重试');
      return;
    }

    void runRequest(async (controller, currentGen) => {
      const params = new URLSearchParams({
        path,
        expected_revision: revision,
        snapshot,
        node: String(nodeId),
        offset: '0',
        limit: '100',
      });
      const res = await fetch(`${base}/nbt?${params}`, {
        credentials: 'same-origin',
        cache: 'no-store',
        signal: controller.signal,
        headers: { 'X-MCS-Request': '1' },
      });
      if (!mountedRef.current || controller.signal.aborted || generationRef.current !== currentGen || staleRef.current) return;
      if (!res.ok) {
        let msg: string | undefined;
        try {
          const body = await res.json();
          if (body && typeof body.message === 'string') msg = body.message;
        } catch {
          // ignore
        }
        throw new FileFailure(res.status, msg);
      }
      const data = (await res.json()) as NbtResponse;
      if (!mountedRef.current || controller.signal.aborted || generationRef.current !== currentGen || staleRef.current) return;

      const newChildren = data.page.children;
      if (countTotalNodes(branchMap) + newChildren.length > MAX_TOTAL_NODES) {
        setError('已达前端节点缓存上限（5000 节点），请折叠其他节点后重试');
        return;
      }

      const nextMap = new Map(branchMap);
      nextMap.set(nodeId, {
        children: newChildren,
        offset: data.page.offset,
        total: data.page.total,
      });
      const nextExp = new Set(expanded);
      nextExp.add(nodeId);
      setBranchMap(nextMap);
      setExpanded(nextExp);
    });
  };

  const goToOffset = (nodeId: number, targetOffset: number) => {
    if (busyRef.current || staleRef.current) return;
    const existingBranch = branchMap.get(nodeId);
    if (!existingBranch) return;
    const isValidOffset =
      Number.isSafeInteger(targetOffset) &&
      targetOffset >= 0 &&
      targetOffset % PAGE_SIZE === 0 &&
      (existingBranch.total === 0 ? targetOffset === 0 : targetOffset < existingBranch.total);
    if (!isValidOffset) return;
    if (targetOffset === existingBranch.offset && !existingBranch.loadError) return;

    void runRequest(
      async (controller, currentGen) => {
        const params = new URLSearchParams({
          path,
          expected_revision: revision,
          snapshot,
          node: String(nodeId),
          offset: String(targetOffset),
          limit: '100',
        });
        const res = await fetch(`${base}/nbt?${params}`, {
          credentials: 'same-origin',
          cache: 'no-store',
          signal: controller.signal,
          headers: { 'X-MCS-Request': '1' },
        });
        if (!mountedRef.current || controller.signal.aborted || generationRef.current !== currentGen || staleRef.current) return;
        if (!res.ok) {
          let msg: string | undefined;
          try {
            const body = await res.json();
            if (body && typeof body.message === 'string') msg = body.message;
          } catch {
            // ignore
          }
          throw new FileFailure(res.status, msg);
        }
        const data = (await res.json()) as NbtResponse;
        if (!mountedRef.current || controller.signal.aborted || generationRef.current !== currentGen || staleRef.current) return;

        const newChildren = data.page.children;

        // 1. Prune all loaded descendants of nodeId from old page
        const descendants = collectDescendants(nodeId, branchMap);
        const nextMap = new Map(branchMap);
        const nextExp = new Set(expanded);
        for (const dId of descendants) {
          nextMap.delete(dId);
          nextExp.delete(dId);
        }

        // 2. Budget check after pruning: current count minus old page children + new page children
        const countAfterPrune = countTotalNodes(nextMap) - existingBranch.children.length;
        if (countAfterPrune + newChildren.length > MAX_TOTAL_NODES) {
          const rollbackMap = new Map(branchMap);
          rollbackMap.set(nodeId, {
            ...existingBranch,
            loadError: '超出前端节点缓存上限（5000 节点），请折叠其他分支后再试。',
            failedOffset: targetOffset,
          });
          setBranchMap(rollbackMap);
          return;
        }

        // 3. Update branch window to new page (bounded 100 items)
        nextMap.set(nodeId, {
          children: newChildren,
          offset: data.page.offset,
          total: data.page.total,
          loadError: undefined,
          failedOffset: undefined,
        });

        setBranchMap(nextMap);
        setExpanded(nextExp);
      },
      (err) => {
        // Retain current page data, record failed offset for explicit retry
        const currentBranch = branchMap.get(nodeId);
        if (currentBranch) {
          const nextMap = new Map(branchMap);
          nextMap.set(nodeId, {
            ...currentBranch,
            loadError: err.message || '加载页面失败，点击重试',
            failedOffset: targetOffset,
          });
          setBranchMap(nextMap);
        }
      }
    );
  };

  const loadChunk = (slot: number) => {
    if (busyRef.current || staleRef.current) return;
    setError(null);

    void runRequest(async (controller, currentGen) => {
      const params = new URLSearchParams({
        path,
        expected_revision: revision,
        snapshot: regionSnapshot,
        chunk: String(slot),
      });
      const res = await fetch(`${base}/nbt?${params}`, {
        credentials: 'same-origin',
        cache: 'no-store',
        signal: controller.signal,
        headers: { 'X-MCS-Request': '1' },
      });
      if (!mountedRef.current || controller.signal.aborted || generationRef.current !== currentGen || staleRef.current) return;
      if (!res.ok) {
        let msg: string | undefined;
        try {
          const body = await res.json();
          if (body && typeof body.message === 'string') msg = body.message;
        } catch {
          // ignore
        }
        throw new FileFailure(res.status, msg);
      }
      const data = (await res.json()) as NbtResponse;
      if (!mountedRef.current || controller.signal.aborted || generationRef.current !== currentGen || staleRef.current) return;

      setSnapshot(data.snapshot);
      setMetadata(data.metadata);
      setRootNode(data.page.node);
      const initialMap = new Map<number, Branch>();
      if (data.page.node.id !== null) {
        initialMap.set(data.page.node.id, {
          children: data.page.children,
          offset: data.page.offset,
          total: data.page.total,
        });
      }
      setBranchMap(initialMap);
      setExpanded(new Set(data.page.node.id !== null ? [data.page.node.id] : []));
      setActiveChunkSlot(slot);
      setKind('nbt');
    });
  };

  const backToRegion = () => {
    if (busyRef.current) return;
    setKind('region');
    setActiveChunkSlot(null);
    setRootNode(null);
    setBranchMap(new Map());
    setExpanded(new Set());
    setMetadata(regionMetadata);
    setSnapshot(regionSnapshot);
  };

  if (staleError) {
    return (
      <div className="nbt-preview-container">
        <div className="nbt-stale-notice">
          <AlertCircle className="nbt-stale-icon" size={24} />
          <h4 className="font-pixel">快照已失效</h4>
          <p className="font-mono-code">{staleError}</p>
          <div className="nbt-stale-actions">
            <button
              type="button"
              className="file-button mc-btn mc-btn-green"
              onClick={onReload}
            >
              <RefreshCw size={13} />
              重新读取最新元信息
            </button>
          </div>
        </div>
      </div>
    );
  }

  if (initialLoading) {
    return (
      <div className="nbt-preview-container">
        <p className="file-empty font-mono-code">正在解析 NBT 结构…</p>
      </div>
    );
  }

  const validChunksCount = chunks.filter(c => c.valid).length;
  const invalidChunksCount = chunks.length - validChunksCount;

  return (
    <div className="nbt-preview-container">
      {error && (
        <div className="nbt-error-bar">
          <span className="font-mono-code">{error}</span>
          <button
            type="button"
            className="file-button mc-btn mc-btn-gray"
            onClick={() => setError(null)}
          >
            ×
          </button>
        </div>
      )}

      {error && !kind && !rootNode && chunks.length === 0 && (
        <div className="nbt-stale-notice">
          <AlertCircle className="nbt-stale-icon" style={{ color: '#e06c75' }} size={24} />
          <h4 className="font-pixel">NBT 解析失败</h4>
          <p className="font-mono-code">{error}</p>
          <div className="nbt-stale-actions">
            <button
              type="button"
              className="file-button mc-btn mc-btn-green"
              onClick={onReload}
            >
              <RefreshCw size={13} />
              重新读取
            </button>
          </div>
        </div>
      )}

      {kind === 'region' && (
        <div className="nbt-region-view">
          <div className="nbt-region-summary font-mono-code">
            <span>占用槽位: {chunks.length} / 1024</span>
            <span className="nbt-summary-divider">·</span>
            <span>索引有效: {validChunksCount}</span>
            {invalidChunksCount > 0 && (
              <>
                <span className="nbt-summary-divider">·</span>
                <span className="nbt-invalid-count">异常槽位: {invalidChunksCount}</span>
              </>
            )}
            <span className="nbt-region-note">（注：索引有效表示区域头部分配正常，未验证内部 NBT 负载）</span>
          </div>

          <div className="nbt-region-grid mc-scrollbar">
            {chunks.map(chunk => (
              <div
                key={`chunk-${chunk.slot}`}
                className={`nbt-chunk-card ${chunk.valid ? 'is-valid' : 'is-invalid'}`}
              >
                <div className="nbt-chunk-header font-mono-code">
                  <span className="nbt-chunk-slot">#{chunk.slot}</span>
                  <span className="nbt-chunk-coords">[{chunk.x}, {chunk.z}]</span>
                </div>
                <div className="nbt-chunk-time font-mono-code">
                  {formatMtime(chunk.timestamp)}
                </div>
                {chunk.valid ? (
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray nbt-chunk-btn"
                    disabled={busy}
                    onClick={() => loadChunk(chunk.slot)}
                  >
                    查看数据
                  </button>
                ) : (
                  <div className="nbt-chunk-problem font-mono-code" title={chunk.problem || '异常槽位'}>
                    {chunk.problem || '异常槽位'}
                  </div>
                )}
              </div>
            ))}
            {chunks.length === 0 && (
              <p className="file-empty font-mono-code">该区域文件未包含任何分配槽位。</p>
            )}
          </div>
        </div>
      )}

      {kind === 'nbt' && rootNode && (
        <div className="nbt-tree-view mc-scrollbar">
          {activeChunkSlot !== null && (
            <div className="nbt-tree-toolbar">
              <button
                type="button"
                className="file-button mc-btn mc-btn-gray"
                disabled={busy}
                onClick={backToRegion}
              >
                <ArrowLeft size={13} />
                返回区域槽位列表
              </button>
              <span className="nbt-chunk-active-title font-pixel">
                区块 #{activeChunkSlot}
              </span>
            </div>
          )}

          <div className="nbt-tree-root">
            <NbtNodeItem
              node={rootNode}
              depth={0}
              branchMap={branchMap}
              expanded={expanded}
              busy={busy}
              onToggle={toggleNode}
              onGoToOffset={goToOffset}
            />
          </div>
        </div>
      )}

      {/* Unified Bottom Metadata Bar - only displayed when valid metadata exists */}
      {metadata && (
        <div className="nbt-footer-bar font-mono-code" role="status">
          <span className="nbt-footer-item">
            <strong>格式:</strong> {metadata.format}
          </span>
          {metadata.compression != null && (
            <span className="nbt-footer-item">
              <strong>压缩:</strong> {metadata.compression}
            </span>
          )}
          <span className="nbt-footer-item">
            <strong>大小:</strong> {metadata.decoded_bytes != null ? `${formatBytes(metadata.decoded_bytes)} (解压)` : formatBytes(fileSize)}
          </span>
          <span className="nbt-footer-item">
            <strong>DataVersion:</strong> {metadata.data_version != null ? String(metadata.data_version) : '无'}
          </span>
          {metadata.chunk && (
            <>
              <span className="nbt-footer-divider">|</span>
              <span className="nbt-footer-item">
                <strong>区块槽位:</strong> #{metadata.chunk.slot} [{metadata.chunk.x}, {metadata.chunk.z}]
              </span>
              <span className="nbt-footer-item">
                <strong>世界区块:</strong> {metadata.chunk.world_x != null && metadata.chunk.world_z != null ? `[${metadata.chunk.world_x}, ${metadata.chunk.world_z}]` : '未知'}
              </span>
              <span className="nbt-footer-item">
                <strong>存储:</strong> {metadata.chunk.external ? '外置 (.mcc)' : '内置'}
              </span>
              <span className="nbt-footer-item">
                <strong>时间戳:</strong> {formatMtime(metadata.chunk.timestamp)}
              </span>
            </>
          )}
        </div>
      )}
    </div>
  );
};

interface NbtNodeItemProps {
  node: NbtNode;
  depth: number;
  branchMap: Map<number, Branch>;
  expanded: Set<number>;
  busy: boolean;
  onToggle: (node: NbtNode) => void;
  onGoToOffset: (nodeId: number, targetOffset: number) => void;
}

const NbtNodeItem: React.FC<NbtNodeItemProps> = ({
  node,
  depth,
  branchMap,
  expanded,
  busy,
  onToggle,
  onGoToOffset,
}) => {
  const isVirtual = node.id === null;
  const isExpandable = !isVirtual && node.count > 0;
  const isExpanded = !isVirtual && node.id !== null && expanded.has(node.id);
  const branch = node.id !== null ? branchMap.get(node.id) : undefined;

  const isContainer = !isVirtual && ['Compound', 'List', 'ByteArray', 'IntArray', 'LongArray'].includes(node.tag);
  let valueDisplay = '';
  if (node.value !== null) {
    valueDisplay = node.value;
  } else if (isContainer) {
    valueDisplay = node.count === 0 ? '0 项' : `${node.count} 项`;
  }

  return (
    <div className="nbt-node-container">
      <div
        className={`nbt-node-row ${isExpanded ? 'is-expanded' : ''}`}
        style={{ paddingLeft: `${depth * 18 + 6}px` }}
      >
        {isExpandable ? (
          <button
            type="button"
            className="nbt-chevron-btn"
            disabled={busy}
            onClick={() => onToggle(node)}
            aria-expanded={isExpanded}
            aria-label={isExpanded ? '折叠' : '展开'}
          >
            {isExpanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
          </button>
        ) : (
          <span className="nbt-chevron-placeholder" />
        )}

        <span className={`nbt-tag-badge nbt-tag-${node.tag.toLowerCase()} font-mono-code`}>
          {node.tag}
        </span>

        <span className="nbt-node-name font-mono-code">
          {node.name || (depth === 0 ? '(根 Compound)' : '')}
        </span>
        {node.name_truncated && (
          <span className="nbt-truncated font-mono-code" title="名称过长，已截断">
            …(截断)
          </span>
        )}

        {node.name ? <span className="nbt-colon">:</span> : null}

        <span className="nbt-node-value font-mono-code">
          {valueDisplay}
        </span>
        {node.value_truncated && (
          <span className="nbt-truncated font-mono-code" title="数值过长，已截断">
            …(截断)
          </span>
        )}
      </div>

      {isExpanded && branch && (
        <div className="nbt-children-block" role="group">
          {branch.children.map((child, idx) => (
            <NbtNodeItem
              key={child.id !== null ? `nbt-${child.id}` : `arr-${node.id}-${idx}-${child.name}`}
              node={child}
              depth={depth + 1}
              branchMap={branchMap}
              expanded={expanded}
              busy={busy}
              onToggle={onToggle}
              onGoToOffset={onGoToOffset}
            />
          ))}

          {branch.total > PAGE_SIZE && (
            <div
              className="nbt-pagination-bar"
              style={{ paddingLeft: `${(depth + 1) * 18 + 6}px` }}
            >
              {branch.loadError && branch.failedOffset !== undefined && (
                <div className="nbt-page-error-wrap">
                  <span className="nbt-page-error font-mono-code">{branch.loadError}</span>
                  <button
                    type="button"
                    className="file-button mc-btn mc-btn-gray nbt-page-retry-btn"
                    disabled={busy}
                    onClick={() => onGoToOffset(node.id!, branch.failedOffset!)}
                  >
                    重试 (偏移 {branch.failedOffset})
                  </button>
                </div>
              )}

              <div className="nbt-page-controls">
                <button
                  type="button"
                  className="file-button mc-btn mc-btn-gray nbt-page-btn"
                  disabled={busy || branch.offset <= 0}
                  onClick={() => onGoToOffset(node.id!, Math.max(0, branch.offset - PAGE_SIZE))}
                  title="上一页"
                >
                  上一页
                </button>

                <span className="nbt-page-info font-mono-code">
                  {branch.offset + 1}–{branch.offset + branch.children.length} / 共 {branch.total} 项
                  {' '}(第 {Math.floor(branch.offset / PAGE_SIZE) + 1}/{Math.max(1, Math.ceil(branch.total / PAGE_SIZE))} 页)
                </span>

                <button
                  type="button"
                  className="file-button mc-btn mc-btn-gray nbt-page-btn"
                  disabled={busy || branch.offset + branch.children.length >= branch.total}
                  onClick={() => onGoToOffset(node.id!, branch.offset + PAGE_SIZE)}
                  title="下一页"
                >
                  下一页
                </button>

                <form
                  className="nbt-page-jump-form"
                  onSubmit={(e) => {
                    e.preventDefault();
                    const form = e.currentTarget;
                    const input = form.elements.namedItem('pageJump') as HTMLInputElement | null;
                    if (!input) return;
                    const val = input.valueAsNumber;
                    const totalPages = Math.max(1, Math.ceil(branch.total / PAGE_SIZE));
                    if (Number.isSafeInteger(val) && val >= 1 && val <= totalPages) {
                      const targetOffset = (val - 1) * PAGE_SIZE;
                      if (targetOffset !== branch.offset) {
                        onGoToOffset(node.id!, targetOffset);
                      }
                    }
                  }}
                >
                  <input
                    type="number"
                    name="pageJump"
                    min={1}
                    max={Math.max(1, Math.ceil(branch.total / PAGE_SIZE))}
                    placeholder={String(Math.floor(branch.offset / PAGE_SIZE) + 1)}
                    className="nbt-page-jump-input font-mono-code"
                    disabled={busy}
                    aria-label="跳转页码"
                  />
                  <button
                    type="submit"
                    className="file-button mc-btn mc-btn-gray nbt-page-jump-btn"
                    disabled={busy}
                  >
                    跳转
                  </button>
                </form>
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
};
