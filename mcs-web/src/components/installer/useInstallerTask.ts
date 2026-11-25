import { useCallback, useEffect, useState } from 'react';
import type { TaskKind, TaskRecord } from '../tasks/taskTypes';
import { normalizeJobPhase } from './ImportWorkflow';
import type { ImportSnapshot, InstallationSnapshot } from './ImportWorkflow';

type Snapshot = ImportSnapshot | InstallationSnapshot;
interface Recovery {
  id: string;
  feed: TaskRecord | undefined;
  snapshot?: Snapshot;
  notice: string;
  checking?: boolean;
  missing?: boolean;
}

/** The feed owns normal progress. If a job disappears (or never arrives),
 * reconcile once with its durable, read-only endpoint. A slow or failed read
 * must never override a newer WS frame, advance another wizard, or POST again. */
export function useInstallerTask(kind: TaskKind, id: string | null, feed: TaskRecord | undefined) {
  const [recovery, setRecovery] = useState<Recovery | null>(null);
  const [request, setRequest] = useState<{ id: string; feed?: TaskRecord } | null>(null);
  const retry = useCallback(() => { if (id) setRequest({ id, feed }); }, [id, feed]);
  const current = id && recovery?.id === id && recovery.feed === feed ? recovery : null;

  useEffect(() => {
    if (!id) return;
    const controller = new AbortController();
    let timeout: number | undefined;
    let disposed = false;
    const update = (value: Omit<Recovery, 'id' | 'feed'>) => {
      if (!disposed) setRecovery({ id, feed, ...value });
    };
    const check = async () => {
      update({ notice:'正在读取已提交的任务状态…', checking:true });
      timeout = window.setTimeout(() => controller.abort(), 10000);
      try {
        const url = `/api/${kind === 'import' ? 'imports' : 'installations'}/${encodeURIComponent(id)}`;
        const response = await fetch(url, { credentials:'same-origin', cache:'no-store', signal:controller.signal });
        if (response.status === 404) {
          update({ notice:`找不到任务 ${id}，它可能已过期或被移除。可重新读取；若已提交安装，请先核对实例列表，勿重复安装。`, missing:true });
          return;
        }
        if (!response.ok) throw Error();
        const snapshot: Snapshot = await response.json();
        if (snapshot?.id !== id || typeof snapshot.status !== 'string') throw Error();
        update({ snapshot, notice:'已读取已提交的任务状态。若进度不再更新，可重新读取。' });
      } catch {
        update({ notice:`暂时无法读取任务 ${id}。这不表示任务失败；请检查连接后重新读取。` });
      } finally { clearTimeout(timeout); }
    };
    let timer: number | undefined;
    if (request?.id === id && request.feed === feed) void check();
    else if (!feed) timer = window.setTimeout(check, 3500);
    else {
      const phase = normalizeJobPhase(feed.status);
      if (phase === 'analyzing' || phase === 'blocked') timer = window.setTimeout(() => {
        update({ notice:'较长时间未收到任务更新。可重新读取后端状态，无需重新提交任务。' });
      }, 30000);
    }
    return () => { disposed = true; clearTimeout(timer); clearTimeout(timeout); controller.abort(); };
  }, [id, kind, feed, request]);

  return { snapshot: current?.snapshot ?? feed as Snapshot | undefined, notice: current?.notice, missing: !!current?.missing, checking: !!current?.checking, retry };
}
