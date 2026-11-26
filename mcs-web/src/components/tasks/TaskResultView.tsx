import React from 'react';
import type { InstallationInstance, InstallationResult, ImportResource, ImportResult, TaskRecord } from './taskTypes';

/** Structured progress the backend streams alongside `progress` (0..100). */
export interface ProgressDetail {
  current?: number;
  total?: number;
  unit?: string;
  label?: string;
}

/** Bytes are shown in MB/KB as requested. */
function formatBytes(bytes: number): string {
  const KB = 1024;
  const MB = KB * 1024;
  if (bytes >= MB) return `${(bytes / MB).toFixed(1)} MB`;
  return `${(bytes / KB).toFixed(1)} KB`;
}

/**
 * Formats a `progress_detail` payload as a short `current/total unit` string:
 * bytes as MB/KB, entries as counts. Returns `null` when the payload is absent
 * so callers can fall back to the plain `progress` bar.
 */
export function formatProgressDetail(detail?: ProgressDetail | null): string | null {
  if (!detail || typeof detail !== 'object') return null;
  const current =
    typeof detail.current === 'number' && Number.isFinite(detail.current) ? detail.current : null;
  if (current === null) return null;
  const total =
    typeof detail.total === 'number' && Number.isFinite(detail.total) ? detail.total : null;
  const unit = (detail.unit ?? '').toLowerCase();
  if (unit === 'bytes') {
    const currentText = formatBytes(current);
    return total !== null && total > 0 ? `${currentText}/${formatBytes(total)}` : currentText;
  }
  if (unit === 'entries') {
    return total !== null && total > 0 ? `${current}/${total} 项` : `${current} 项`;
  }
  if (total !== null && total > 0) return `${current}/${total}${unit ? ` ${unit}` : ''}`;
  return `${current}${unit ? ` ${unit}` : ''}`;
}

/** A single labelled key/value row. Renders nothing when the value is absent. */
const Field: React.FC<{ label: string; value?: React.ReactNode }> = ({ label, value }) => {
  if (value === null || value === undefined || value === '') return null;
  return (
    <div className="flex items-start justify-between gap-3 py-1 border-b border-[#2a3124] last:border-b-0">
      <span className="shrink-0 text-[#8e9988]">{label}</span>
      <span className="min-w-0 break-words text-right text-[#dfe7d6]">{value}</span>
    </div>
  );
};

const hasOwn = (value: unknown, key: string): boolean =>
  !!value && typeof value === 'object' && Object.prototype.hasOwnProperty.call(value, key);

/** Unwraps the `metadata` nesting the production API may add around an instance. */
function unwrapInstance(instance?: InstallationInstance): InstallationInstance | null {
  if (!instance || typeof instance !== 'object') return null;
  return instance.metadata && typeof instance.metadata === 'object' ? instance.metadata : instance;
}

function resourceRows(resource?: ImportResource | null): React.ReactNode {
  if (!resource || typeof resource !== 'object') return null;
  const selected = resource.selected;
  const installed = resource.installed;
  const rows: React.ReactNode[] = [];
  if (resource.role) rows.push(<Field key="role" label="资源角色" value={resource.role} />);
  if (resource.server_pack !== undefined) {
    rows.push(<Field key="server_pack" label="服务端包" value={resource.server_pack ? '是' : '否'} />);
  }
  if (resource.metadata_source) rows.push(<Field key="source" label="元数据来源" value={resource.metadata_source} />);
  if (resource.selection_reason) rows.push(<Field key="reason" label="选取原因" value={resource.selection_reason} />);
  if (selected?.filename) rows.push(<Field key="selected" label="选用文件" value={selected.filename} />);
  if (installed?.filename) rows.push(<Field key="installed" label="已安装文件" value={installed.filename} />);
  if (installed?.sha1) rows.push(<Field key="sha1" label="SHA1" value={<span className="font-mono-code text-[11px]">{installed.sha1}</span>} />);
  if (rows.length === 0) return null;
  return (
    <div className="mt-2 border border-[#2a3124] bg-[#151913] p-2">
      <div className="mb-1 text-[10px] font-pixel text-[#e5c158]">资源文件</div>
      {rows}
    </div>
  );
}

/** `kind: "import"` analysis result. */
export const ImportResultView: React.FC<{ result: ImportResult }> = ({ result }) => {
  if (!result || typeof result !== 'object') return <EmptyResult />;
  return (
    <div className="text-[11px] font-mono-code">
      <Field label="名称" value={result.name} />
      <Field label="建议实例 ID" value={result.suggested_id} />
      <Field label="整合包版本" value={result.pack_version} />
      <Field label="归档版本" value={result.archive_version} />
      <Field label="Minecraft" value={result.mc_version} />
      <Field
        label="加载器"
        value={result.loader ? `${result.loader}${result.loader_version ? ` ${result.loader_version}` : ''}` : undefined}
      />
      <Field label="Java 主版本" value={result.java_major} />
      <Field label="格式" value={result.format} />
      <Field label="模组数量" value={result.mod_count} />
      {Array.isArray(result.warnings) && result.warnings.length > 0 && (
        <Field label="警告" value={result.warnings.join('；')} />
      )}
      {resourceRows(result.resource)}
    </div>
  );
};

/** `kind: "installation"` result — surfaces the durable instance only. */
export const InstallationResultView: React.FC<{ result: InstallationResult }> = ({ result }) => {
  const instance = unwrapInstance(result?.instance);
  if (!instance) return <EmptyResult />;
  return (
    <div className="text-[11px] font-mono-code">
      <Field label="实例 ID" value={instance.id} />
      <Field label="实例名称" value={instance.name} />
      <Field label="Minecraft" value={instance.mc_version} />
      <Field label="加载器" value={instance.loader || undefined} />
      <Field label="状态" value={instance.state} />
    </div>
  );
};

/** Readable key/value fallback for result shapes the UI does not know yet. */
export const KeyValueResultView: React.FC<{ value: unknown }> = ({ value }) => {
  if (value === null || value === undefined) return <EmptyResult />;
  if (typeof value !== 'object') {
    return <div className="text-[11px] font-mono-code text-[#dfe7d6]">{String(value)}</div>;
  }
  const entries = Object.entries(value as Record<string, unknown>);
  if (entries.length === 0) return <EmptyResult />;
  return (
    <div className="text-[11px] font-mono-code">
      {entries.map(([key, entry]) => (
        <Field key={key} label={key} value={formatUnknown(entry)} />
      ))}
    </div>
  );
};

function formatUnknown(value: unknown): React.ReactNode {
  if (value === null || value === undefined) return undefined;
  if (typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean') {
    return String(value);
  }
  if (Array.isArray(value)) {
    if (value.length === 0) return undefined;
    return value.map((item) => (typeof item === 'object' ? JSON.stringify(item) : String(item))).join('、');
  }
  return <span className="break-all">{JSON.stringify(value)}</span>;
}

const EmptyResult: React.FC = () => (
  <div className="text-[11px] italic text-[#717d6b]">该任务暂未返回结果数据。</div>
);

/** `kind: "server_metadata_sync"` result. */
export const ServerMetadataSyncResultView: React.FC<{ result: Record<string, unknown> }> = ({ result }) => {
  if (!result || typeof result !== 'object') return <EmptyResult />;
  const generation = typeof result.generation === 'number' ? `Generation #${result.generation}` : undefined;
  const notModified = result.prism_not_modified === true;
  const entriesRead = typeof result.entries_read === 'number' ? result.entries_read.toLocaleString('zh-CN') : undefined;
  const bytesRead = typeof result.bytes_read === 'number' && result.bytes_read > 0 ? formatBytes(result.bytes_read) : undefined;
  const supplemental = typeof result.supplemental_fetched === 'number' ? String(result.supplemental_fetched) : undefined;
  return (
    <div className="text-[11px] font-mono-code">
      <Field label="目录代次" value={generation} />
      <Field label="同步结果" value={notModified ? 'Prism 上游无变化（304 复核）' : '已下载并发布新目录'} />
      <Field label="运行编号" value={typeof result.run_id === 'string' ? result.run_id : undefined} />
      <Field label="读取条目" value={entriesRead} />
      <Field label="读取字节" value={bytesRead} />
      <Field label="补充资料请求" value={supplemental} />
    </div>
  );
};

const BridgeTaskResultView: React.FC<{ kind: string; result: Record<string, unknown> }> = ({ kind, result }) => {
  if (!result || typeof result !== 'object') return <EmptyResult />;
  if (kind === 'bridge_validation_sync') {
    const completed = typeof result.mc_versions_completed === 'number' ? result.mc_versions_completed : undefined;
    const total = typeof result.mc_versions_total === 'number' ? result.mc_versions_total : undefined;
    return (
      <div className="text-[11px] font-mono-code">
        <Field label="同步范围" value={result.scope === 'all' ? '全部受支持 MC' : String(result.mc_version ?? '—')} />
        <Field label="完成进度" value={completed !== undefined && total !== undefined ? `${completed} / ${total}` : undefined} />
      </div>
    );
  }
  if (kind === 'bridge_auto_match') {
    return (
      <div className="text-[11px] font-mono-code">
        <Field label="已处理" value={typeof result.processed === 'number' && typeof result.total === 'number' ? `${result.processed} / ${result.total}` : undefined} />
        <Field label="精确匹配" value={typeof result.matched === 'number' ? result.matched : undefined} />
        <Field label="乐观匹配" value={typeof result.optimistic_matched === 'number' && result.optimistic_matched > 0 ? result.optimistic_matched : undefined} />
        <Field label="跳过" value={typeof result.skipped === 'number' ? result.skipped : undefined} />
        <Field label="摘要" value={typeof result.summary === 'string' ? result.summary : undefined} />
      </div>
    );
  }
  if (kind === 'bridge_verify_run') {
    const passed = typeof result.passed_checks === 'number' ? result.passed_checks : undefined;
    const total = typeof result.total_checks === 'number' ? result.total_checks : undefined;
    return (
      <div className="text-[11px] font-mono-code">
        <Field label="工件" value={typeof result.file === 'string' ? result.file : typeof result.artifact_id === 'string' ? result.artifact_id : undefined} />
        <Field label="能力检查" value={passed !== undefined && total !== undefined ? `${passed} / ${total} 通过` : undefined} />
        <Field label="耗时" value={typeof result.elapsed_ms === 'number' ? `${(result.elapsed_ms / 1000).toFixed(1)}s` : undefined} />
        <Field label="摘要" value={typeof result.summary === 'string' ? result.summary : undefined} />
      </div>
    );
  }
  if (kind === 'bridge_lab_cleanup') {
    return (
      <div className="text-[11px] font-mono-code">
        <Field label="移除 Seed" value={typeof result.removed_seeds === 'number' ? result.removed_seeds : undefined} />
        <Field label="移除工作目录" value={typeof result.removed_work_dirs === 'number' ? result.removed_work_dirs : undefined} />
        <Field label="移除运行时" value={typeof result.removed_runtimes === 'number' ? result.removed_runtimes : undefined} />
        <Field label="释放空间" value={typeof result.freed_bytes === 'number' ? formatBytes(result.freed_bytes) : undefined} />
      </div>
    );
  }
  if (kind === 'foundation_cache_clear') {
    return (
      <div className="text-[11px] font-mono-code">
        <Field label="移除对象" value={typeof result.removed_objects === 'number' ? result.removed_objects : undefined} />
        <Field label="释放空间" value={typeof result.removed_bytes === 'number' ? formatBytes(result.removed_bytes) : undefined} />
      </div>
    );
  }
  if (kind === 'data_area_clean') {
    return (
      <div className="text-[11px] font-mono-code">
        <Field label="数据区域" value={typeof result.area === 'string' ? result.area : undefined} />
        <Field label="移除条目" value={typeof result.removed_entries === 'number' ? result.removed_entries : undefined} />
        <Field label="释放空间" value={typeof result.freed_bytes === 'number' ? formatBytes(result.freed_bytes) : undefined} />
        <Field label="失败条目" value={typeof result.failed_entries === 'number' && result.failed_entries > 0 ? result.failed_entries : undefined} />
      </div>
    );
  }
  return <KeyValueResultView value={result} />;
};

/** Chooses the renderer by task kind; unknown kinds use the key/value list. */
export const TaskResultView: React.FC<{ task: TaskRecord }> = ({ task }) => {
  const kind = (task.kind ?? '').toLowerCase();
  const result = task.result;
  if (kind === 'import') return <ImportResultView result={(result ?? {}) as ImportResult} />;
  if (kind === 'installation') return <InstallationResultView result={(result ?? {}) as InstallationResult} />;
  if (kind === 'server_metadata_sync') {
    return <ServerMetadataSyncResultView result={(result ?? {}) as Record<string, unknown>} />;
  }
  if (
    kind === 'bridge_validation_sync' ||
    kind === 'bridge_auto_match' ||
    kind === 'bridge_verify_run' ||
    kind === 'bridge_lab_cleanup' ||
    kind === 'foundation_cache_clear' ||
    kind === 'data_area_clean'
  ) {
    return <BridgeTaskResultView kind={kind} result={(result ?? {}) as Record<string, unknown>} />;
  }
  if (hasOwn(result, 'instance')) return <InstallationResultView result={result as InstallationResult} />;
  return <KeyValueResultView value={result} />;
};
