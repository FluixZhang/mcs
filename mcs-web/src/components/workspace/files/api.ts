export type Capabilities = { browse?: boolean; read?: boolean; preview_image?: boolean; download?: boolean; editable?: boolean; create?: boolean; delete?: boolean; move?: boolean };
export type ViewerMode = 'text' | 'image' | 'nbt' | 'info';
export type ViewerOption = { id: 'text' | 'image' | 'nbt'; available: boolean; reason: string };
export type FileEntry = {
  path: string;
  name: string;
  kind: string;
  size?: number;
  mtime?: number;
  revision: string;
  capabilities: Capabilities;
  reason?: string;
  readonly_reason?: string | null;
  default_viewer?: ViewerMode;
  viewers?: ViewerOption[];
};
export type Directory = { path: string; revision: string; entries: FileEntry[]; incomplete: boolean; capabilities: Capabilities; reason?: string };
export type TextDocument = { path: string; content: string; revision: string; encoding: string; bom: boolean; newline: string; editable: boolean; reason?: string; truncated: boolean };
export type SearchHit = { path: string; kind: 'file' | 'directory'; line?: number; snippet?: string };
export type SearchResults = { hits: SearchHit[]; scanned: number; partial: boolean; stop_reason?: string };
export type SearchPayload = { query: string; mode: 'content'; include: string; include_logs: boolean };
export function buildSearchPayload(query: string, include: string, includeLogs: boolean): SearchPayload | null {
  const trimmedQuery = query.trim();
  const trimmedInclude = include.trim();
  if (!trimmedQuery && !trimmedInclude) return null;
  return {
    query: trimmedQuery ? query : '',
    mode: 'content',
    include: trimmedInclude,
    include_logs: includeLogs,
  };
}
export type SearchHitAction =
  | { type: 'directory'; path: string }
  | { type: 'file'; path: string; line: number; targetMode?: ViewerMode };
export function resolveSearchHitAction(hit: SearchHit): SearchHitAction {
  if (hit.kind === 'directory') {
    return { type: 'directory', path: hit.path };
  }
  const hasLine = typeof hit.line === 'number' && Number.isFinite(hit.line) && hit.line > 0;
  return {
    type: 'file',
    path: hit.path,
    line: hasLine ? Math.floor(hit.line!) : 1,
    targetMode: hasLine ? 'text' : undefined,
  };
}
export type MutationOutcome = { revision: string | null; operation_id?: string; committed: boolean; requires_review: boolean; audit_pending: boolean };
export type NbtTag =
  | 'Byte'
  | 'Short'
  | 'Int'
  | 'Long'
  | 'Float'
  | 'Double'
  | 'ByteArray'
  | 'String'
  | 'List'
  | 'Compound'
  | 'IntArray'
  | 'LongArray'
  | 'End';
export type NbtNode = {
  id: number | null;
  name: string;
  name_truncated?: boolean;
  tag: NbtTag;
  element_tag?: NbtTag | null;
  value: string | null;
  value_truncated?: boolean;
  count: number;
};
export type NbtPage = {
  node: NbtNode;
  children: NbtNode[];
  offset: number;
  total: number;
  next_offset: number | null;
};
export type RegionChunk = {
  slot: number;
  x: number;
  z: number;
  timestamp: number;
  valid: boolean;
  problem?: string;
};
export type ChunkMetadata = {
  slot: number;
  x: number;
  z: number;
  world_x?: number | null;
  world_z?: number | null;
  timestamp: number;
  external?: boolean;
};
export type NbtMetadata = {
  format: string;
  compression?: string | null;
  decoded_bytes?: number;
  data_version?: string | number | null;
  chunk?: ChunkMetadata;
};
export type NbtResponse = {
  kind: 'nbt';
  editable: boolean;
  snapshot: string;
  revision: string;
  size: number;
  mtime: number;
  metadata: NbtMetadata;
  page: NbtPage;
};
export type RegionResponse = {
  kind: 'region';
  editable: boolean;
  snapshot: string;
  revision: string;
  size: number;
  mtime: number;
  metadata: NbtMetadata;
  chunks: RegionChunk[];
};
export type NbtApiResponse = NbtResponse | RegionResponse;
// Values remain strings: converting Long through Number would corrupt 64-bit values.
export type NbtTarget = { node: number; index?: number; tag: NbtTag; value: string };
export function nbtTarget(node: NbtNode, parent?: { node: number; index: number }): NbtTarget | null {
  if (node.value === null || node.value_truncated || !['Byte','Short','Int','Long','Float','Double','String'].includes(node.tag)) return null;
  const address = node.id === null ? parent : { node: node.id };
  return address ? { ...address, tag: node.tag, value: node.value } : null;
}

export type NbtMutation = {
  op?: 'set' | 'rename' | 'remove' | 'insert' | 'replace' | 'copy' | 'move';
  node: number; index?: number; at?: number; name?: string; tag?: NbtTag; value?: string;
  source_node?: number; source_index?: number;
};
export function saveNbtValue(base: string, path: string, revision: string, snapshot: string, target: NbtMutation) {
  return filesRequest<MutationOutcome>(base, '/nbt', 'PUT', {
    path, expected_revision: revision, snapshot, ...target,
  });
}
export function deleteNbtChunk(base: string, path: string, revision: string, snapshot: string, chunk: number) {
  return filesRequest<MutationOutcome>(base, '/nbt', 'PUT', {
    path, expected_revision: revision, snapshot, op: 'delete_chunk', chunk,
  });
}
export function mutationOutcome(status: number, value: unknown): MutationOutcome {
  const body = value && typeof value === 'object' ? value as Record<string, unknown> : {};
  return {
    revision: typeof body.revision === 'string' ? body.revision : null,
    operation_id: typeof body.operation_id === 'string' ? body.operation_id : undefined,
    committed: status === 202 || body.committed === true,
    requires_review: status === 202 || body.requires_reload === true || body.durability_warning === true || body.committed === true || typeof body.revision !== 'string',
    audit_pending: body.audit_pending === true,
  };
}
export const outcomeWarning = (outcome: MutationOutcome) => (outcome.committed ? '已提交但持久化确认异常，请核对；请勿重复提交' : '提交响应缺少完整确认，结果待核对；请勿重复提交') + (outcome.audit_pending ? ' · 操作日志待核对' : '');
export class FileFailure extends Error {
  status: number;
  constructor(status: number, message?: string) {
    super(
      message ||
      ({
        401: '登录已失效，请重新登录',
        403: '此项受保护，请使用专用管理入口',
        404: '文件或目录已不存在，请刷新',
        408: '请求超时，请稍后重试',
        409: '文件、目录或实例状态已变化。内容已保留，请重新核对后操作',
        410: '快照已过期，请重新读取',
        413: '超过允许的大小或扫描限制',
        415: '不支持此文件类型或编码',
        428: '缺少版本信息，请刷新后重试',
        429: '当前操作繁忙，请稍后重试',
      } as Record<number, string>)[status] || '请求失败，请稍后重试'
    );
    this.status = status;
  }
}
export async function filesRequest<T>(base: string, route = '', method = 'GET', body?: unknown, signal?: AbortSignal): Promise<T> {
  const response = await fetch(base + route, {
    method,
    signal,
    credentials: 'same-origin',
    cache: 'no-store',
    headers: {
      'X-MCS-Request': '1',
      ...(body === undefined ? {} : { 'Content-Type': 'application/json' }),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!response.ok) {
    let customMessage: string | undefined;
    try {
      const errJson = await response.json();
      if (errJson && typeof errJson.message === 'string') customMessage = errJson.message;
    } catch {
      // ignore
    }
    throw new FileFailure(response.status, customMessage);
  }
  if (method !== 'GET' && ['/nbt', '/text', '/create', '/move', '/delete'].includes(route)) return mutationOutcome(response.status, await response.json().catch(() => null)) as T;
  return response.json();
}
export async function loadFileDirectory(base: string, path: string, signal: AbortSignal): Promise<Directory> {
  const directory = await filesRequest<Directory>(base, `?${new URLSearchParams({ path })}`, 'GET', undefined, signal);
  directory.entries.sort((a, b) => Number(b.kind === 'directory') - Number(a.kind === 'directory') || a.name.localeCompare(b.name, undefined, { numeric: true }));
  return directory;
}
export const parentPath = (path: string) => path.split('/').slice(0, -1).join('/');
export const joinPath = (parent: string, name: string) => parent ? `${parent}/${name}` : name;
export const validPath = (path: string) => !!path && !path.startsWith('/') && !path.includes('\\') && !/[\x00-\x1f\x7f]/.test(path) && path.split('/').every(part => !!part && part !== '.' && part !== '..');
export const failureMessage = (error: unknown) => error instanceof FileFailure ? error.message : '连接中断，操作结果尚不确定；请刷新核对，勿盲目重复提交';
export const reasonLabel = (reason?: string) => {
  if (!reason) return '此项不可操作';
  if (/只读/.test(reason)) return reason;
  if (/running|stopped|lifecycle|未停止|运行中/i.test(reason)) return '实例运行中，仅可查看';
  if (/binary|encoding|utf|text/i.test(reason)) return '不支持此文件的文本预览';
  if (/size|large|limit/i.test(reason)) return '文件超过读取限制';
  if (/symlink|hardlink|special|device/i.test(reason)) return '链接或特殊文件，不可访问';
  return '受保护或不支持，请使用专用入口';
};
export function uploadFile(base: string, path: string, revision: string, file: File, progress: (value: number) => void): Promise<MutationOutcome> {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open('POST', `${base}/upload?${new URLSearchParams({ path, expected_revision: revision })}`);
    xhr.withCredentials = true; xhr.setRequestHeader('X-MCS-Request', '1');
    xhr.upload.onprogress = event => { if (event.lengthComputable) progress(Math.round(event.loaded / event.total * 100)); };
    xhr.onload = () => {
      if (xhr.status < 200 || xhr.status >= 300) { reject(new FileFailure(xhr.status)); return; }
      let body: unknown = null;
      try { body = JSON.parse(xhr.responseText); } catch { /* Unconfirmed 2xx must not be called success. */ }
      resolve(mutationOutcome(xhr.status, body));
    };
    xhr.onerror = () => reject(new Error('network')); xhr.onabort = () => reject(new Error('aborted'));
    const body = new FormData(); body.append('file', file); xhr.send(body);
  });
}
