import React, { useEffect, useRef, useState } from 'react';
import { ChevronDown, ChevronRight, AlertCircle, ArrowLeft, Ellipsis, RefreshCw, TriangleAlert } from 'lucide-react';
import type { LeaveGuard } from './FileManager';
import { WorkspaceDialog } from '../WorkspaceDialog';
import { deleteNbtChunk, filesRequest, failureMessage, outcomeWarning, saveNbtValue, FileFailure, type MutationOutcome, type NbtApiResponse, type NbtMetadata, type NbtNode, type NbtResponse, type RegionChunk } from './api';
import { formatMtime } from './FileVisuals';

import { DraftFields, NbtMenu, type MenuPoint } from './NbtActions';
import { NbtConfirmDialog } from './NbtConfirmDialog';
import { allowed, container, draftChanged, labels, rowKey, rowName, startDraft, validDraft, type Action, type Clipboard, type Draft, type Selection } from './nbtStructure';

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
  /** Opt-in; requires affirmative permission from the NBT read endpoint as well. */
  editBase?: string;
  onGuard?: (guard: LeaveGuard | null) => void;
  onSaved?: (outcome: MutationOutcome) => void;
  /** A location hint, never a snapshot or node id. Used only after a fresh region index read. */
  initialSlot?: number;
  onReload: (regionSlot?: number) => void;
  onFailure?: (reason: string) => void;
}

export const NbtPreview: React.FC<NbtPreviewProps> = props => (
  <NbtFile key={JSON.stringify([props.base, props.path, props.revision, props.chunk?.slot, props.chunk?.snapshot])} {...props} />
);

const NbtFile: React.FC<NbtPreviewProps> = props => {
  // Don't destroy a draft when stopping/starting changes the read endpoint. It
  // remains bound to its original scoped snapshot, and loses write permission.
  const [draftBase, setDraftBase] = useState<string | null>(null);
  const base = draftBase ?? props.editBase ?? props.base;
  return <NbtSession key={base} {...props} base={base} onDraftBase={setDraftBase} />;
};

const NbtSession: React.FC<NbtPreviewProps & { onDraftBase: (base: string | null) => void }> = ({
  base, path, revision, chunk, initialSlot, editBase, onGuard, onDraftBase, onSaved, onReload, onFailure,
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

  const [permitted, setPermitted] = useState(false);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [review, setReview] = useState<Draft | null>(null);
  const [saveError, setSaveError] = useState('');
  const [needsReload, setNeedsReload] = useState(false);
  const [discard, setDiscard] = useState<(() => void) | null>(null);
  const dirty = !!draft && draftChanged(draft);
  const dismiss = () => { setReview(null); setDraft(null); onDraftBase(null); };
  const guard: LeaveGuard = next => {
    if (busyRef.current) return false;
    if (dirty) setDiscard(() => next);
    else next();
    return true;
  };
  const guardRef = useRef(guard);
  guardRef.current = guard;
  const draftOpen = !!draft;
  useEffect(() => {
    if (!draftOpen) return;
    onGuard?.(next => guardRef.current(next));
    const beforeUnload = (event: BeforeUnloadEvent) => {
      if (dirty || busyRef.current) { event.preventDefault(); event.returnValue = ''; }
    };
    window.addEventListener('beforeunload', beforeUnload);
    return () => { onGuard?.(null); window.removeEventListener('beforeunload', beforeUnload); };
  }, [draftOpen, dirty, onGuard]);

  // Common response data
  const [kind, setKind] = useState<'nbt' | 'region' | null>(null);
  const [metadata, setMetadata] = useState<NbtMetadata | null>(null);
  const [fileSize, setFileSize] = useState<number>(0);
  const [snapshot, setSnapshot] = useState<string>('');

  // Region specific state
  const [regionSnapshot, setRegionSnapshot] = useState<string>('');
  const [regionMetadata, setRegionMetadata] = useState<NbtMetadata | null>(null);
  const [regionPermitted, setRegionPermitted] = useState(false);
  const [chunks, setChunks] = useState<RegionChunk[]>([]);
  const [activeChunkSlot, setActiveChunkSlot] = useState<number | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<RegionChunk | null>(null);
  const [deleteError, setDeleteError] = useState('');

  // NBT tree specific state
  const [rootNode, setRootNode] = useState<NbtNode | null>(null);
  const [branchMap, setBranchMap] = useState<Map<number, Branch>>(new Map());
  const [expanded, setExpanded] = useState<Set<number>>(new Set());

  const [selected, setSelected] = useState<Selection | null>(null);
  const [menu, setMenu] = useState<MenuPoint | null>(null);
  const [clip, setClip] = useState<Clipboard | null>(null);
  const current = selected ?? (rootNode ? { node: rootNode, ancestors: [] } : null);
  function resetSelection() { setSelected(null); setMenu(null); }
  function openMenu(s: Selection, anchor: HTMLElement, x?: number, y?: number) {
    if (busyRef.current || draft) return;
    const rect = anchor.getBoundingClientRect();
    anchor.focus({ preventScroll: true });
    setSelected(s);
    setMenu({ x: x ?? rect.left + 12, y: y ?? rect.bottom, anchor });
  }
  function closeMenu(restore?: boolean) {
    setMenu(null);
    if (restore && menu?.anchor.isConnected) menu.anchor.focus({ preventScroll: true });
  }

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
        const data = await filesRequest<NbtApiResponse>(base, `/nbt?${params}`, 'GET', undefined, controller.signal);
        if (!mountedRef.current || controller.signal.aborted || generationRef.current !== currentGen || staleRef.current) return;

        setPermitted(data.editable === true);
        setKind(data.kind);
        setSnapshot(data.snapshot);
        setFileSize(data.size);
        setMetadata(data.metadata);

        if (data.kind === 'region') {
          setRegionSnapshot(data.snapshot);
          setRegionMetadata(data.metadata);
          setRegionPermitted(data.editable === true);
          setChunks(data.chunks || []);
          setActiveChunkSlot(null);
        } else {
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
    if (selected?.ancestors.includes(nodeId)) resetSelection();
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
      const data = await filesRequest<NbtResponse>(base, `/nbt?${params}`, 'GET', undefined, controller.signal);
      if (!mountedRef.current || controller.signal.aborted || generationRef.current !== currentGen || staleRef.current) return;

      setPermitted(data.editable === true);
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
        const data = await filesRequest<NbtResponse>(base, `/nbt?${params}`, 'GET', undefined, controller.signal);
        if (!mountedRef.current || controller.signal.aborted || generationRef.current !== currentGen || staleRef.current) return;

        setPermitted(data.editable === true);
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

        if (selected?.ancestors.includes(nodeId)) resetSelection();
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
      const data = await filesRequest<NbtResponse>(base, `/nbt?${params}`, 'GET', undefined, controller.signal);
      if (!mountedRef.current || controller.signal.aborted || generationRef.current !== currentGen || staleRef.current) return;

      setPermitted(data.editable === true);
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

  const pendingSlot = useRef(initialSlot);
  useEffect(() => {
    const slot = pendingSlot.current;
    if (slot === undefined || kind !== 'region' || busy) return;
    pendingSlot.current = undefined;
    if (chunks.some(c => c.slot === slot && c.valid)) loadChunk(slot);
    else setError(`原区块 #${slot} 已不存在或无效，请重新选择区块。`);
  }, [kind, chunks, busy]);
  const reload = () => onReload(activeChunkSlot ?? undefined);

  const backToRegion = () => {
    if (busyRef.current) return;
    resetSelection(); setClip(null);
    setKind('region');
    setActiveChunkSlot(null);
    setRootNode(null);
    setBranchMap(new Map());
    setExpanded(new Set());
    setMetadata(regionMetadata);
    setSnapshot(regionSnapshot);
    setPermitted(regionPermitted);
  };

  const mayEdit = editBase === base && permitted && !needsReload && !!snapshot;
  const handleAction = (action: Action) => {
    if (!current || !mayEdit || busyRef.current || !allowed(action, current, clip, snapshot)) return;
    if (action === 'copy' || action === 'cut') {
      setClip({ snapshot, source: current, mode: action === 'copy' ? 'copy' : 'move' });
      return;
    }
    const next = startDraft(action, current, clip, snapshot);
    if (next) { onDraftBase(base); setDraft(next); setSaveError(''); }
  };
  // Paginated previews cannot validate sibling-name uniqueness. The backend
  // checks the complete compound, including the legal empty-string name.
  const canSubmit = !!draft && mayEdit && draft.snapshot === snapshot && validDraft(draft);
  useEffect(() => { if (!canSubmit) setReview(null); }, [canSubmit]);
  const saveValue = async () => {
    if (!canSubmit || !editBase || !draft || review !== draft || busyRef.current) return;
    setReview(null);
    busyRef.current = true;
    setBusy(true);
    setSaveError('');
    try {
      const outcome = await saveNbtValue(editBase, path, revision, snapshot, draft.payload);
      if (!mountedRef.current) return;
      setNeedsReload(true); setClip(null);
      if (outcome.requires_review) {
        setSaveError(outcomeWarning(outcome));
      } else {
        onSaved?.(outcome);
        if (outcome.audit_pending) setSaveError('修改已保存，但操作日志待核对。请重新读取。');
        else { onGuard?.(null); dismiss(); reload(); }
      }
    } catch (err) {
      if (!mountedRef.current) return;
      // Only a definite validation rejection permits retrying this snapshot.
      if (!(err instanceof FileFailure && [400, 413, 415, 422].includes(err.status))) setNeedsReload(true);
      setSaveError(failureMessage(err));
    } finally {
      busyRef.current = false;
      if (mountedRef.current) setBusy(false);
    }
  };

  const confirmDeleteSlot = async () => {
    if (!deleteTarget || !editBase || !mayEdit || !regionSnapshot || busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setDeleteError('');
    try {
      const outcome = await deleteNbtChunk(editBase, path, revision, regionSnapshot, deleteTarget.slot);
      if (!mountedRef.current) return;
      setNeedsReload(true);
      setClip(null);
      if (outcome.requires_review) {
        setDeleteError(outcomeWarning(outcome));
      } else {
        onSaved?.(outcome);
        if (outcome.audit_pending) {
          setDeleteError('槽位已删除，但操作日志待核对。请重新读取。');
        } else {
          setDeleteTarget(null);
          onReload(undefined);
        }
      }
    } catch (err) {
      if (!mountedRef.current) return;
      if (!(err instanceof FileFailure && [400, 413, 415, 422].includes(err.status))) setNeedsReload(true);
      setDeleteError(failureMessage(err));
    } finally {
      busyRef.current = false;
      if (mountedRef.current) setBusy(false);
    }
  };

  if (staleError) {
    return (
      <div className="nbt-preview-container" onContextMenu={e => e.preventDefault()}>
        <div className="nbt-stale-notice">
          <AlertCircle className="nbt-stale-icon" size={24} />
          <h4 className="font-pixel">快照已失效</h4>
          <p className="font-mono-code">{staleError}</p>
          <div className="nbt-stale-actions">
            <button
              type="button"
              className="file-button mc-btn mc-btn-green"
              onClick={reload}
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
      <div className="nbt-preview-container" onContextMenu={e => e.preventDefault()}>
        <p className="file-empty font-mono-code">正在解析 NBT 结构…</p>
      </div>
    );
  }

  const validChunksCount = chunks.filter(c => c.valid).length;
  const invalidChunksCount = chunks.length - validChunksCount;

  return (
    <div className="nbt-preview-container" onContextMenu={e => e.preventDefault()}>
      {needsReload && !draft && <p role="status">快照需重新核对。<button className="file-button mc-btn mc-btn-gray" onClick={reload}>重新读取</button></p>}
      {draft && (
        <WorkspaceDialog title={`${draft.action === 'set' ? '编辑' : labels[draft.action]} NBT · ${draft.label}`} compact danger={draft.action === 'remove' || draft.destructive}
          onClose={() => guard(dismiss)}
          footer={<>
            <button className="ui-btn mc-btn mc-btn-gray" disabled={busy} onClick={() => guard(dismiss)}>关闭</button>
            {needsReload
              ? <button className="ui-btn mc-btn mc-btn-green" disabled={busy} onClick={() => guard(() => { onGuard?.(null); dismiss(); reload(); })}>重新读取</button>
              : <button className={`ui-btn mc-btn ${draft.action === 'remove' || draft.destructive ? 'mc-btn-red' : 'mc-btn-green'}`} disabled={!canSubmit || busy} onClick={() => setReview(draft)}>
                {busy ? '保存中…' : draft.action === 'remove' ? '确认删除' : draft.action === 'replace' ? '确认替换' : '保存'}</button>}
          </>}>
          <DraftFields draft={draft} disabled={!mayEdit || busy} update={next => { setDraft(next); setSaveError(''); }} />
          {!mayEdit && !needsReload && <p className="file-hint">当前只读，无法保存。</p>}
          {saveError && <p className="file-warning" role="alert">{saveError}</p>}
          {review === draft && <NbtConfirmDialog draft={draft} path={path} slot={metadata?.chunk?.slot ?? chunk?.slot}
            source={clip ? rowName(clip.source) : undefined} world={path.startsWith('world/') || base.endsWith('/world')}
            canConfirm={canSubmit && !busy} onBack={() => setReview(null)} onConfirm={() => void saveValue()} />}
          {discard && <WorkspaceDialog compact danger title="放弃 NBT 草稿？" onClose={() => setDiscard(null)} footer={<>
            <button className="ui-btn mc-btn mc-btn-gray" onClick={() => setDiscard(null)}>继续编辑</button>
            <button className="ui-btn mc-btn mc-btn-red" onClick={() => { const next = discard; setDiscard(null); dismiss(); next(); }}>放弃修改</button>
          </>}><p>关闭后不会保留当前输入的值。</p></WorkspaceDialog>}
        </WorkspaceDialog>
      )}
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
              onClick={reload}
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
                <div className="nbt-chunk-actions">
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
                  {mayEdit && (
                    <button
                      type="button"
                      className="file-button mc-btn mc-btn-red nbt-chunk-btn"
                      disabled={busy}
                      onClick={() => {
                        setDeleteError('');
                        setDeleteTarget(chunk);
                      }}
                    >
                      删除槽位
                    </button>
                  )}
                </div>
              </div>
            ))}
            {chunks.length === 0 && (
              <p className="file-empty font-mono-code">该区域文件未包含任何分配槽位。</p>
            )}
          </div>
          {deleteTarget && (
            <WorkspaceDialog
              compact
              danger
              title={`删除区块槽位 · #${deleteTarget.slot}`}
              onClose={() => { if (!busy) { setDeleteTarget(null); setDeleteError(''); } }}
              footer={
                <>
                  <button
                    type="button"
                    className="ui-btn mc-btn mc-btn-gray"
                    disabled={busy}
                    onClick={() => { setDeleteTarget(null); setDeleteError(''); }}
                  >
                    取消
                  </button>
                  {needsReload ? (
                    <button
                      type="button"
                      className="ui-btn mc-btn mc-btn-green"
                      disabled={busy}
                      onClick={() => { setDeleteTarget(null); setDeleteError(''); onReload(undefined); }}
                    >
                      重新读取
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="ui-btn mc-btn mc-btn-red"
                      disabled={!mayEdit || busy}
                      onClick={() => void confirmDeleteSlot()}
                    >
                      {busy ? '删除中…' : '确认删除槽位'}
                    </button>
                  )}
                </>
              }
            >
              {(path.startsWith('world/') || base.endsWith('/world')) && (
                <p role="alert" className="file-warning mb-3 flex items-start gap-2">
                  <TriangleAlert size={16} className="mt-0.5 shrink-0" />
                  高危操作：将清空该区块在区域文件头部的索引（外置区块会同时删除对应 .mcc 文件），下次进入该区域时游戏会重新生成此区块。
                </p>
              )}
              <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-sm">
                <div className="contents"><dt>文件</dt><dd className="m-0 break-all font-mono-code">{path}</dd></div>
                <div className="contents"><dt>区块槽位</dt><dd className="m-0 font-mono-code">#{deleteTarget.slot} [{deleteTarget.x}, {deleteTarget.z}]</dd></div>
              </dl>
              {!mayEdit && !needsReload && <p className="file-hint">当前只读，无法删除。</p>}
              {deleteError && <p className="file-warning" role="alert">{deleteError}</p>}
            </WorkspaceDialog>
          )}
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

          {current && <div className="nbt-tree-toolbar nbt-actions-toolbar">
            <button type="button" className="file-button mc-btn mc-btn-gray" disabled={busy} aria-haspopup="menu" aria-expanded={!!menu}
              onClick={e => openMenu(current, e.currentTarget)}><Ellipsis size={14} />节点操作</button>
            <span className="nbt-selection-label" title={rowName(current)}>{rowName(current)} · {current.node.tag}</span>
            {clip?.snapshot === snapshot && <span role="status" className="nbt-clipboard-note">已{clip.mode === 'copy' ? '复制' : '剪切'}：{rowName(clip.source)}</span>}
          </div>}
          {menu && current && <NbtMenu point={menu} selected={current} clip={clip} snapshot={snapshot} editable={mayEdit && !busy}
            onClose={closeMenu} onAction={handleAction} />}
          <div className="nbt-tree-root" role="tree" aria-label="NBT 节点">
            <NbtNodeItem
              node={rootNode}
              depth={0}
              branchMap={branchMap}
              expanded={expanded}
              busy={busy}
              ancestors={[]}
              selectedKey={current ? rowKey(current) : ''}
              onSelect={setSelected}
              onMenu={openMenu}
              onToggle={toggleNode}
              onGoToOffset={goToOffset}
            />
          </div>
        </div>
      )}

      {/* Unified Bottom Metadata Bar - only displayed when valid metadata exists */}
      {metadata && (
        <div className="nbt-footer-bar font-mono-code" role="status">
          {kind === 'nbt' && <span className="nbt-footer-item">{mayEdit ? '可编辑' : '只读'}</span>}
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
  parent?: NbtNode;
  ordinal?: number;
  ancestors: number[];
  selectedKey: string;
  onSelect: (s: Selection) => void;
  onMenu: (s: Selection, anchor: HTMLElement, x?: number, y?: number) => void;
  onToggle: (node: NbtNode) => void;
  onGoToOffset: (nodeId: number, targetOffset: number) => void;
}

const NbtNodeItem: React.FC<NbtNodeItemProps> = ({
  node,
  depth,
  parent,
  ordinal, ancestors, selectedKey, onSelect, onMenu,
  branchMap,
  expanded,
  busy,
  onToggle,
  onGoToOffset,
}) => {
  const item = { node, parent, ordinal, ancestors };
  const active = rowKey(item) === selectedKey;
  const isVirtual = node.id === null;
  const isExpandable = !isVirtual && node.count > 0;
  const isExpanded = !isVirtual && node.id !== null && expanded.has(node.id);
  const branch = node.id !== null ? branchMap.get(node.id) : undefined;

  const isContainer = !isVirtual && container(node.tag);
  let valueDisplay = '';
  if (node.value !== null) {
    valueDisplay = node.value;
  } else if (isContainer) {
    valueDisplay = node.count === 0 ? '0 项' : `${node.count} 项`;
  }

  return (
    <div className="nbt-node-container">
      <div
        className={`nbt-node-row ${isExpanded ? 'is-expanded' : ''} ${active ? 'is-selected' : ''}`}
        role="treeitem" aria-label={`${rowName(item)} (${node.tag})`} aria-selected={active} aria-level={depth + 1}
        aria-expanded={isExpandable ? isExpanded : undefined} aria-haspopup="menu" tabIndex={active ? 0 : -1}
        onFocus={() => onSelect(item)} onClick={e => { onSelect(item); e.currentTarget.focus(); }}
        onContextMenu={e => { e.preventDefault(); onMenu(item, e.currentTarget, e.clientX, e.clientY); }}
        onKeyDown={e => {
          if (e.key === 'ContextMenu' || (e.key === 'F10' && e.shiftKey)) {
            e.preventDefault(); onMenu(item, e.currentTarget); return;
          }
          if (e.key === 'ArrowRight' && isExpandable && !isExpanded || e.key === 'ArrowLeft' && isExpanded) {
            e.preventDefault(); onToggle(node); return;
          }
          if (['ArrowUp','ArrowDown','Home','End'].includes(e.key)) {
            const rows = Array.from(e.currentTarget.closest('[role="tree"]')?.querySelectorAll<HTMLElement>('[role="treeitem"]') ?? []);
            const i = rows.indexOf(e.currentTarget);
            const next = e.key === 'Home' ? 0 : e.key === 'End' ? rows.length - 1 : i + (e.key === 'ArrowUp' ? -1 : 1);
            e.preventDefault(); rows[next]?.focus();
          }
        }}
        style={{ paddingLeft: `${depth * 18 + 6}px` }}
      >
        {isExpandable ? (
          <button
            type="button"
            className="nbt-chevron-btn" tabIndex={-1}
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
          {rowName(item)}{!parent && !node.name && ' (空名称)'}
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
              parent={node} ordinal={branch.offset + idx} ancestors={node.id === null ? ancestors : [...ancestors, node.id]}
              selectedKey={selectedKey} onSelect={onSelect} onMenu={onMenu}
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
