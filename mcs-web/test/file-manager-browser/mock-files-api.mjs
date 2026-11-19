const READ_ONLY_ROOTS = {
  '.mcs': '平台元数据、安装记录、操作审计与编辑器备份由平台托管，仅可只读查看。',
  libraries: '运行库由安装/修复流程托管，仅可只读查看。',
  mods: '模组目录由模组管理托管，请使用模组管理功能操作。',
  world: '存档目录需使用专用备份/恢复流程，仅可只读查看。',
  'server.properties': '根目录 server.properties 请前往「服务配置」页面修改，level-name 固定为 world。',
};

export function readonlyReasonFor(relPath) {
  if (!relPath) return null;
  return READ_ONLY_ROOTS[relPath.split('/')[0]] ?? null;
}

export function makeEntry(relPath, kind = 'file', overrides = {}) {
  const name = relPath.split('/').pop() || '';
  const roReason = overrides.readonly_reason !== undefined ? overrides.readonly_reason : readonlyReasonFor(relPath);
  const stopped = overrides.stopped ?? true;
  const write = stopped && !roReason;
  const isDir = kind === 'directory';
  const binary = Boolean(overrides.binary);

  return {
    path: relPath,
    name,
    kind,
    size: isDir ? 0 : (overrides.size ?? 128),
    mtime: overrides.mtime ?? 1730000000,
    revision: overrides.revision ?? `rev-${relPath || 'root'}`,
    readonly_reason: roReason,
    reason: roReason || (stopped ? '' : '实例未停止，仅可查看'),
    default_viewer: isDir ? 'info' : binary ? 'info' : 'text',
    viewers: isDir
      ? [
          { id: 'text', available: false, reason: '目录不支持文本预览' },
          { id: 'image', available: false, reason: '目录不支持图片预览' },
          { id: 'nbt', available: false, reason: '目录不支持 NBT 预览' },
        ]
      : [
          { id: 'text', available: !binary, reason: binary ? '不支持二进制文本' : '' },
          { id: 'image', available: false, reason: '非图片格式' },
          { id: 'nbt', available: false, reason: '非 NBT 文件' },
        ],
    capabilities: {
      browse: isDir,
      read: !isDir && !binary,
      preview_image: false,
      download: !isDir,
      editable: write && !isDir && !binary,
      create: write && isDir,
      delete: write,
      move: write,
      ...overrides.capabilities,
    },
  };
}

export function createDefaultFixtureData(stopped = true) {
  const e = (p, k = 'file', o = {}) => makeEntry(p, k, { stopped, ...o });

  const directories = {
    '': {
      revision: 'dir-root',
      entries: [
        e('.mcs', 'directory'),
        e('libraries', 'directory'),
        e('mods', 'directory'),
        e('world', 'directory'),
        e('config', 'directory'),
        e('data', 'directory'),
        e('logs', 'directory'),
        e('server.properties', 'file', { size: 42 }),
        e('notes.txt', 'file', { size: 20 }),
        e('root.json', 'file', { size: 18 }),
      ],
    },
    '.mcs': { revision: 'dir-mcs', entries: [e('.mcs/meta.json', 'file', { size: 13 })] },
    libraries: { revision: 'dir-lib', entries: [e('libraries/guava.jar', 'file', { binary: true, size: 1024 })] },
    mods: { revision: 'dir-mods', entries: [e('mods/sodium.jar', 'file', { binary: true, size: 2048 })] },
    world: { revision: 'dir-world', entries: [e('world/notes.txt', 'file', { size: 22 })] },
    config: {
      revision: 'dir-config',
      entries: [
        e('config/nested', 'directory'),
        e('config/app.toml', 'file', { size: 30 }),
      ],
    },
    'config/nested': {
      revision: 'dir-nested',
      entries: [
        e('config/nested/deep.toml', 'file', { size: 28 }),
        e('config/nested/existing.txt', 'file', { size: 19, mtime: 1730000100 }),
      ],
    },
    data: {
      revision: 'dir-data',
      entries: [
        e('data/alpha.txt', 'file', { size: 14 }),
        e('data/beta.txt', 'file', { size: 13 }),
        e('data/existing.txt', 'file', { size: 19, mtime: 1730000200 }),
      ],
    },
    logs: { revision: 'dir-logs', entries: [e('logs/latest.log', 'file', { size: 29 })] },
  };

  const texts = {
    'notes.txt': { content: 'Root editable notes\n', revision: 'rev-notes.txt' },
    'root.json': { content: '{"needle":"root"}\n', revision: 'rev-root.json' },
    'server.properties': { content: 'motd=Test Server\nlevel-name=world\n', revision: 'rev-server.properties' },
    'world/notes.txt': { content: 'World protected notes\n', revision: 'rev-world/notes.txt' },
    'config/app.toml': { content: 'title = "demo"\n', revision: 'rev-config/app.toml' },
    'config/nested/deep.toml': { content: 'depth = 2\nneedle = "deep"\n', revision: 'rev-config/nested/deep.toml' },
    'config/nested/existing.txt': { content: 'old target content\n', revision: 'rev-config/nested/existing.txt' },
    'data/alpha.txt': { content: 'alpha content\n', revision: 'rev-data/alpha.txt' },
    'data/beta.txt': { content: 'beta content\n', revision: 'rev-data/beta.txt' },
    'data/existing.txt': { content: 'new source content\n', revision: 'rev-data/existing.txt' },
    'logs/latest.log': { content: '[INFO] Needle in latest log\n', revision: 'rev-logs/latest.log' },
  };

  return { directories, texts };
}

function json(status, body) {
  return {
    status,
    headers: {
      'content-type': 'application/json; charset=utf-8',
      'cache-control': 'no-store',
      'x-content-type-options': 'nosniff',
    },
    body: JSON.stringify(body),
  };
}

export function createScriptedFilesApi(options = {}) {
  const stopped = options.stopped ?? true;
  const defaults = createDefaultFixtureData(stopped);
  const directories = options.directories ?? defaults.directories;
  const texts = options.texts ?? defaults.texts;
  const requests = [];

  function handleRequest({ method, pathname, searchParams, bodyText, headers }) {
    const match = pathname.match(/^\/api\/instances\/([^/]+)\/files(\/.*)?$/);
    if (!match) return null;
    const subroute = match[2] || '';
    const body = bodyText && headers?.['content-type']?.includes('application/json')
      ? JSON.parse(bodyText)
      : null;
    const query = Object.fromEntries(searchParams.entries());
    const ctx = { method, subroute, query, body, directories, texts };
    requests.push({ method, subroute, query, body });

    if (options.responder) {
      const custom = options.responder(ctx);
      if (custom) return json(custom.status ?? 200, custom.body);
    }

    if (method === 'GET' && subroute === '') {
      const dirPath = query.path || '';
      const dir = directories[dirPath];
      if (!dir) return json(404, { error: 'file_404', message: '目录不存在' });
      const roReason = readonlyReasonFor(dirPath);
      const canCreate = stopped && !roReason;
      return json(200, {
        path: dirPath,
        revision: dir.revision,
        entries: dir.entries,
        incomplete: false,
        capabilities: dirPath === ''
          ? { browse: true, create: stopped, delete: false, move: false }
          : { browse: true, create: canCreate, delete: canCreate, move: canCreate },
        reason: roReason || (stopped ? '' : '实例未停止，仅可查看'),
      });
    }

    if (method === 'GET' && subroute === '/text') {
      const doc = texts[query.path || ''];
      if (!doc) return json(404, { error: 'file_404', message: '文件不存在' });
      const roReason = readonlyReasonFor(query.path || '');
      const editable = doc.editable ?? (stopped && !roReason);
      return json(200, {
        path: query.path,
        content: doc.content,
        revision: doc.revision,
        encoding: 'utf-8',
        bom: false,
        newline: 'lf',
        editable,
        reason: roReason || (editable ? '' : '实例未停止，仅可查看'),
        truncated: false,
      });
    }

    if (method === 'PUT' && subroute === '/text') {
      const doc = texts[body?.path || ''];
      if (!doc) return json(404, { error: 'file_404', message: '文件不存在' });
      doc.content = String(body?.content ?? '');
      doc.revision = `${doc.revision}-saved`;
      return json(200, { revision: doc.revision, operation_id: 'op-save-1', audit_pending: false });
    }

    if (method === 'POST' && subroute === '/search') {
      return json(200, { hits: [], scanned: 0, partial: false, stop_reason: '' });
    }

    if (method === 'POST' && subroute === '/transfer/preflight') {
      return json(200, { token: 'preflight-default', items: [] });
    }

    if (method === 'POST' && subroute === '/transfer') {
      return json(200, { completed: 0, skipped: 0, failed: 0, requires_reload: false, audit_pending: false });
    }

    return json(404, { error: 'file_404', message: `未预设脚本化响应: ${method} ${subroute}` });
  }

  return {
    handleRequest,
    directories,
    texts,
    getRequests: () => requests.slice(),
    clearRequests: () => { requests.length = 0; },
  };
}
