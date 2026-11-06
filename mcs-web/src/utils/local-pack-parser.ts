import { Inflate } from 'fflate';

// Read only the central directory and the manifest, never inflate bundled mods or
// overrides. Limits apply before allocation/inflation (including ZIP bomb sizes).
const MAX_MANIFEST = 4 * 1024 * 1024;
const MAX_DIRECTORY = 16 * 1024 * 1024;
const MAX_ENTRIES = 100_000;
const utf8 = new TextDecoder('utf-8', { fatal: true });

type JsonObject = Record<string, unknown>;
export interface LocalModpackMetadata {
  name: string;
  version: string;
  mcVersion: string;
  loader: string;
  loaderVersion: string;
  modsCount: number;
  dependencies: Array<{
    name: string;
    project_id: string;
    dependency_type: string;
    file_id?: string;
    path?: string;
  }>;
  // Preserve every manifest file, including download URLs, hashes and env flags.
  files: JsonObject[];
}

function invalid(message: string): never {
  throw new Error(`无法导入整合包：${message}`);
}
function object(value: unknown, label: string): JsonObject {
  if (!value || typeof value !== 'object' || Array.isArray(value)) invalid(`${label} 必须是对象`);
  return value as JsonObject;
}
function text(value: unknown, label: string): string {
  if (typeof value !== 'string' || !value.trim()) invalid(`缺少有效的 ${label}`);
  return value.trim();
}
function exactVersion(value: unknown, label: string): string {
  const version = text(value, label);
  if (!/^[0-9A-Za-z][0-9A-Za-z._+\-]*$/.test(version)) invalid(`${label} 必须是明确版本，不能是版本范围`);
  return version;
}
function list(value: unknown, label: string): unknown[] {
  if (!Array.isArray(value) || value.length > MAX_ENTRIES) invalid(`${label} 无效或过大`);
  return value;
}
async function readBytes(file: File, offset: number, length: number): Promise<Uint8Array> {
  if (!Number.isSafeInteger(offset) || !Number.isSafeInteger(length) || offset < 0 || length < 0 || offset + length > file.size) {
    invalid('ZIP 数据越界或已截断');
  }
  const bytes = new Uint8Array(await file.slice(offset, offset + length).arrayBuffer());
  if (bytes.length !== length) invalid('ZIP 数据已截断');
  return bytes;
}
function view(bytes: Uint8Array): DataView {
  return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
}
function crc32(bytes: Uint8Array): number {
  let crc = 0xffffffff;
  for (const byte of bytes) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit++) crc = (crc >>> 1) ^ ((crc & 1) ? 0xedb88320 : 0);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

async function readManifest(file: File): Promise<{ kind: string; data: unknown }> {
  if (file.size < 22 || file.size > 2 * 1024 * 1024 * 1024) invalid('ZIP 大小无效（上限 2 GiB）');
  const tailOffset = Math.max(0, file.size - 65557);
  const tail = await readBytes(file, tailOffset, file.size - tailOffset);
  const end = view(tail);
  let eocd = -1;
  for (let i = tail.length - 22; i >= 0; i--) {
    if (end.getUint32(i, true) === 0x06054b50 && i + 22 + end.getUint16(i + 20, true) === tail.length) {
      eocd = i;
      break;
    }
  }
  if (eocd < 0) invalid('不是有效 ZIP，或 ZIP 已损坏');
  const count = end.getUint16(eocd + 10, true);
  const size = end.getUint32(eocd + 12, true);
  const offset = end.getUint32(eocd + 16, true);
  if (end.getUint16(eocd + 4, true) || end.getUint16(eocd + 6, true) ||
      end.getUint16(eocd + 8, true) !== count || count === 0xffff ||
      size === 0xffffffff || offset === 0xffffffff) invalid('暂不支持分卷或 ZIP64 压缩包');
  if (count > MAX_ENTRIES || size > MAX_DIRECTORY || offset + size !== tailOffset + eocd) invalid('ZIP 目录无效或过大');
  const directory = await readBytes(file, offset, size);
  const central = view(directory);
  let cursor = 0;
  let manifest: { kind: string; name: Uint8Array; flags: number; method: number; crc: number; compressed: number; expanded: number; offset: number } | undefined;
  for (let i = 0; i < count; i++) {
    if (cursor + 46 > size || central.getUint32(cursor, true) !== 0x02014b50) invalid('ZIP 目录损坏');
    const nameSize = central.getUint16(cursor + 28, true);
    const next = cursor + 46 + nameSize + central.getUint16(cursor + 30, true) + central.getUint16(cursor + 32, true);
    if (next > size) invalid('ZIP 目录已截断');
    const name = directory.subarray(cursor + 46, cursor + 46 + nameSize);
    // Standard formats require a root manifest. Do not guess from arbitrary JSON.
    const kind = new TextDecoder().decode(name);
    if (kind === 'manifest.json' || kind === 'modrinth.index.json') {
      if (manifest) invalid('存在多个整合包清单，无法确定格式');
      if (central.getUint16(cursor + 34, true)) invalid('不支持分卷 ZIP');
      manifest = {
        kind, name, flags: central.getUint16(cursor + 8, true), method: central.getUint16(cursor + 10, true),
        crc: central.getUint32(cursor + 16, true), compressed: central.getUint32(cursor + 20, true),
        expanded: central.getUint32(cursor + 24, true), offset: central.getUint32(cursor + 42, true),
      };
    }
    cursor = next;
  }
  if (cursor !== size) invalid('ZIP 目录长度不符');
  if (!manifest) invalid('缺少根目录 manifest.json 或 modrinth.index.json；不支持无清单的独立服务端 ZIP');
  const m = manifest;
  if (m.flags & (1 | 64) || ![0, 8].includes(m.method)) invalid('清单已加密或压缩方式不受支持');
  if (!m.expanded || m.expanded > MAX_MANIFEST || m.compressed > MAX_MANIFEST) invalid('清单过大（上限 4 MiB）');
  const local = view(await readBytes(file, m.offset, 30));
  if (local.getUint32(0, true) !== 0x04034b50 || local.getUint16(6, true) !== m.flags || local.getUint16(8, true) !== m.method) invalid('ZIP 本地文件头损坏');
  const nameSize = local.getUint16(26, true);
  const localName = await readBytes(file, m.offset + 30, nameSize);
  if (localName.length !== m.name.length || localName.some((b, i) => b !== m.name[i])) invalid('ZIP 清单名称不符');
  const dataOffset = m.offset + 30 + nameSize + local.getUint16(28, true);
  if (dataOffset + m.compressed > offset) invalid('ZIP 清单数据越界');
  const compressed = await readBytes(file, dataOffset, m.compressed);
  let bytes = compressed;
  if (m.method === 8) {
    bytes = new Uint8Array(m.expanded);
    let written = 0;
    // Feed small chunks so even a dishonest expanded-size field cannot cause
    // unbounded output allocation or CPU work inside the decompressor.
    const inflater = new Inflate((chunk) => {
      if (written + chunk.length > m.expanded) invalid('清单解压大小超过声明或限制');
      bytes.set(chunk, written);
      written += chunk.length;
    });
    if (!compressed.length) invalid('清单压缩数据为空');
    for (let i = 0; i < compressed.length; i += 1024) {
      inflater.push(compressed.subarray(i, i + 1024), i + 1024 >= compressed.length);
    }
    if (written !== m.expanded) invalid('清单解压大小与声明不符');
  }
  if (bytes.length !== m.expanded || crc32(bytes) !== m.crc) invalid('清单长度或 CRC 校验失败');
  return { kind: m.kind, data: JSON.parse(utf8.decode(bytes)) };
}

export async function parseLocalModpackZip(file: File): Promise<LocalModpackMetadata> {
  try {
    const { kind, data } = await readManifest(file);
    const manifest = object(data, '清单');
    const name = text(manifest.name, '整合包名称');
    const files = list(manifest.files, 'files').map((entry) => object(entry, '文件条目'));
    if (kind === 'manifest.json') {
      if (manifest.manifestType !== 'minecraftModpack' || manifest.manifestVersion !== 1) invalid('不是支持的 CurseForge 整合包清单');
      const minecraft = object(manifest.minecraft, 'minecraft');
      const loaders = list(minecraft.modLoaders, 'minecraft.modLoaders').map((entry) => object(entry, 'modLoader'));
      const primaries = loaders.filter((entry) => entry.primary === true);
      const selected = primaries.length === 1 ? primaries[0] : loaders.length === 1 ? loaders[0] : undefined;
      if (!selected || primaries.length > 1) invalid('无法确定主模组加载器');
      const id = text(selected.id, 'modLoader.id');
      const match = /^(neoforge|forge|fabric|quilt)(?:-loader)?-(.+)$/i.exec(id);
      if (!match) invalid(`不支持的模组加载器：${id}`);
      return {
        name, version: text(manifest.version, '整合包版本'), mcVersion: exactVersion(minecraft.version, 'Minecraft 版本'),
        loader: match[1].toLowerCase(), loaderVersion: exactVersion(match[2], '加载器版本'),
        modsCount: files.length, files,
        dependencies: files.map((entry) => {
          if (!Number.isSafeInteger(entry.projectID) || Number(entry.projectID) <= 0 ||
              !Number.isSafeInteger(entry.fileID) || Number(entry.fileID) <= 0 ||
              typeof entry.required !== 'boolean') invalid('CurseForge 文件条目无效');
          return { name: `CurseForge Mod #${entry.projectID}`, project_id: String(entry.projectID), file_id: String(entry.fileID), dependency_type: entry.required ? 'required' : 'optional' };
        }),
      };
    }
    if (manifest.formatVersion !== 1 || manifest.game !== 'minecraft') invalid('不是支持的 Minecraft mrpack 清单');
    const dependencies = object(manifest.dependencies, 'dependencies');
    const loaderKeys = ['forge', 'neoforge', 'fabric-loader', 'quilt-loader'].filter((key) => dependencies[key] !== undefined);
    if (loaderKeys.length !== 1) invalid('清单必须明确指定唯一模组加载器及其版本');
    const loaderKey = loaderKeys[0];
    const paths = new Set<string>();
    for (const entry of files) {
      const path = text(entry.path, '文件路径');
      if (path.includes('\\') || path.startsWith('/') || path.split('/').some((part) => !part || part === '.' || part === '..') || paths.has(path)) invalid('文件路径无效或重复');
      paths.add(path);
      const hashes = object(entry.hashes, '文件哈希');
      if (typeof hashes.sha1 !== 'string' || !/^[a-f\d]{40}$/i.test(hashes.sha1) || typeof hashes.sha512 !== 'string' || !/^[a-f\d]{128}$/i.test(hashes.sha512)) invalid('文件哈希无效');
      if (!Number.isSafeInteger(entry.fileSize) || Number(entry.fileSize) < 0) invalid('文件大小无效');
      const downloads = list(entry.downloads, 'downloads');
      if (!downloads.length || downloads.some((url) => typeof url !== 'string' || !/^https?:\/\//i.test(url))) invalid('文件下载地址无效');
    }
    const mods = files.filter((entry) => String(entry.path).startsWith('mods/'));
    return {
      name, version: text(manifest.versionId, '整合包版本'), mcVersion: exactVersion(dependencies.minecraft, 'Minecraft 版本'),
      loader: loaderKey.replace('-loader', ''), loaderVersion: exactVersion(dependencies[loaderKey], '加载器版本'),
      files, modsCount: mods.length,
      dependencies: mods.map((entry) => ({ name: String(entry.path).slice(5), path: String(entry.path), project_id: '', dependency_type: 'required' })),
    };
  } catch (error) {
    if (error instanceof Error && error.message.startsWith('无法导入整合包：')) throw error;
    invalid(`ZIP 或 JSON 清单损坏：${error instanceof Error ? error.message : '读取失败'}`);
  }
}
