import { useCallback, useEffect, useRef, useState } from 'react';
import { fetchInstanceOperations, fetchOperationDetail, type Operation, type OperationDetail } from './operationsTypes';

const mutationKinds = new Set(['mod_enable', 'mod_disable', 'mod_delete', 'mod_impact_disable', 'mod_impact_delete', 'mod_disable_clients', 'mod_metadata_clear']);
const isMutation = (operation: Operation, instanceId: string) => operation.instance_id === instanceId && mutationKinds.has(operation.kind);

// ShortOperation publishes no target context before the audit event exists. Only
// use the operation's own structured event/result; never infer files from logs.
export function mutationFiles(detail?: OperationDetail): string[] {
  if (!detail) return [];
  const files = new Set<string>();
  const add = (value: unknown) => { if (typeof value === 'string' && value) files.add(value); };
  for (const event of detail.events) {
    if (event.details?.unified_operation_id !== detail.operation.id) continue;
    add(event.details.file);
    if (Array.isArray(event.details.files)) event.details.files.forEach(add);
  }
  for (const item of detail.operation.result?.item_results || []) {
    if (!item || typeof item !== 'object') continue;
    add((item as Record<string, unknown>).file);
    add((item as Record<string, unknown>).target);
  }
  return [...files];
}

export function useModMutationOperations(instanceId: string) {
  const [operations, setOperations] = useState<Operation[]>([]);
  const [details, setDetails] = useState<Record<string, OperationDetail>>({});
  const [checked, setChecked] = useState(false);
  const [error, setError] = useState('');
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [minimized, setMinimized] = useState(true);
  const [revision, setRevision] = useState(0);
  const [refresh, setRefresh] = useState(0);
  const selectedRef = useRef(selectedId);
  selectedRef.current = selectedId;
  const detailsRef = useRef(details);
  detailsRef.current = details;
  const epoch = useRef(0);
  const previousIds = useRef(new Set<string>());
  const [scope, setScope] = useState(instanceId);

  useEffect(() => {
    setScope(instanceId); previousIds.current = new Set();
    setOperations([]); setDetails({}); detailsRef.current = {};
    setSelectedId(null); selectedRef.current = null; setMinimized(true);
    setChecked(false); setError('');
  }, [instanceId]);

  useEffect(() => {
    const ticket = ++epoch.current;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    const valid = () => epoch.current === ticket && !controller.signal.aborted;
    const poll = async () => {
      try {
        const groups = await Promise.all((['running', 'blocked'] as const).map(async status => {
          const items: Operation[] = [];
          let before: number | undefined;
          const cursors = new Set<number>();
          do {
            const page = await fetchInstanceOperations(instanceId, { status, limit: 100, before }, controller.signal);
            items.push(...page.items.filter(item => isMutation(item, instanceId)));
            if (page.next_before === null || cursors.has(page.next_before)) break;
            cursors.add(page.next_before);
            before = page.next_before;
          } while (valid());
          return items;
        }));
        if (!valid()) return;
        const current = [...new Map(groups.flat().map(item => [item.id, item])).values()];
        const currentIds = new Set(current.map(item => item.id));
        if ([...previousIds.current].some(id => !currentIds.has(id))) setRevision(value => value + 1);
        previousIds.current = currentIds;
        setOperations(current);
        const ids = new Set(currentIds);
        if (selectedRef.current) ids.add(selectedRef.current);
        const loaded = await Promise.all([...ids].map(async id => {
          const cached = detailsRef.current[id];
          if (!currentIds.has(id) && cached?.operation.status === 'finished') return cached;
          return fetchOperationDetail(instanceId, id, controller.signal);
        }));
        if (!valid()) return;
        const next: Record<string, OperationDetail> = {};
        for (const detail of loaded) {
          if (isMutation(detail.operation, instanceId)) next[detail.operation.id] = detail;
        }
        setDetails(next); detailsRef.current = next;
        setChecked(true); setError('');
      } catch (cause) {
        if (valid()) setError(cause instanceof Error ? cause.message : '读取模组写操作状态失败');
      } finally {
        if (valid()) timer = setTimeout(poll, document.hidden ? 10000 : 2500);
      }
    };
    void poll();
    return () => { controller.abort(); clearTimeout(timer); };
  }, [instanceId, refresh]);

  const open = useCallback((id: string) => {
    selectedRef.current = id; setSelectedId(id); setMinimized(false);
    setRefresh(value => value + 1);
  }, []);
  const reload = useCallback(() => {
    if (selectedRef.current) {
      const next = { ...detailsRef.current };
      delete next[selectedRef.current];
      detailsRef.current = next;
      setDetails(next);
    }
    setRefresh(value => value + 1);
  }, []);
  return {
    operations: scope === instanceId ? operations : [],
    details: scope === instanceId ? details : {},
    checked: scope === instanceId && checked,
    error: scope === instanceId ? error : '',
    revision, selectedId: scope === instanceId ? selectedId : null, minimized,
    selected: scope === instanceId && selectedId ? details[selectedId] ?? null : null,
    open, reload,
    minimize: () => setMinimized(true),
    close: () => { selectedRef.current = null; setSelectedId(null); setMinimized(true); },
  };
}
