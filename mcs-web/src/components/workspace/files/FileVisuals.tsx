import React from 'react';
import {
  Folder,
  FileText,
  FileCode,
  ScrollText,
  FileArchive,
  Coffee,
  Binary,
  Lock,
  File,
  Search,
} from 'lucide-react';
import type { FileEntry } from './api';

export type FileVisualCategory =
  | 'directory'
  | 'config'
  | 'log'
  | 'java'
  | 'archive'
  | 'text'
  | 'binary'
  | 'restricted'
  | 'file';

export type LocalTypeFilter =
  | 'all'
  | 'directory'
  | 'config'
  | 'text'
  | 'log'
  | 'archive'
  | 'binary';

export interface FileVisualInfo {
  category: FileVisualCategory;
  label: string;
  badgeClass: string;
  iconColor: string;
  isRestricted: boolean;
  IconComponent: React.ComponentType<{ size?: number; className?: string }>;
}

export function getFileVisualInfo(entry: FileEntry): FileVisualInfo {
  // Capabilities can be unavailable because of size or lifecycle limits; only
  // the backend's restricted kind represents an inaccessible entry.
  const isRestricted = entry.kind === 'restricted';

  if (isRestricted) {
    return {
      category: 'restricted',
      label: '受限',
      badgeClass: 'file-type-badge badge-restricted',
      iconColor: '#ff7373',
      isRestricted: true,
      IconComponent: Lock,
    };
  }

  if (entry.kind === 'directory') {
    return {
      category: 'directory',
      label: '目录',
      badgeClass: 'file-type-badge badge-directory',
      iconColor: '#e5c158',
      isRestricted: false,
      IconComponent: Folder,
    };
  }

  const name = entry.name.toLowerCase();

  // Special recognition for server.properties (safe read-only core config)
  if (name === 'server.properties' || entry.path === 'server.properties') {
    return {
      category: 'config',
      label: '核心配置',
      badgeClass: 'file-type-badge badge-config',
      iconColor: '#5ce0e5',
      isRestricted: false,
      IconComponent: FileCode,
    };
  }

  // Config files
  if (
    name.endsWith('.json') ||
    name.endsWith('.toml') ||
    name.endsWith('.yaml') ||
    name.endsWith('.yml') ||
    name.endsWith('.properties') ||
    name.endsWith('.conf') ||
    name.endsWith('.cfg') ||
    name.endsWith('.ini') ||
    name.endsWith('.json5') ||
    name.startsWith('.env')
  ) {
    return {
      category: 'config',
      label: '配置',
      badgeClass: 'file-type-badge badge-config',
      iconColor: '#62cde0',
      isRestricted: false,
      IconComponent: FileCode,
    };
  }

  // Logs
  if (
    name.endsWith('.log') ||
    name.endsWith('.log.gz') ||
    name.endsWith('.txt.gz') ||
    name.endsWith('.out') ||
    name.endsWith('.err') ||
    name === 'latest.log' ||
    name === 'debug.log'
  ) {
    return {
      category: 'log',
      label: '日志',
      badgeClass: 'file-type-badge badge-log',
      iconColor: '#a9c48b',
      isRestricted: false,
      IconComponent: ScrollText,
    };
  }

  // Java / JAR
  if (name.endsWith('.jar') || name.endsWith('.jar.disabled') || name.endsWith('.class') || name.endsWith('.java')) {
    return {
      category: 'java',
      label: name.endsWith('.java') ? 'Java' : name.endsWith('.class') ? '字节码' : 'JAR',
      badgeClass: 'file-type-badge badge-java',
      iconColor: '#e5a557',
      isRestricted: false,
      IconComponent: Coffee,
    };
  }

  // Archives (not log archives)
  if (
    name.endsWith('.zip') ||
    name.endsWith('.tar') ||
    name.endsWith('.gz') ||
    name.endsWith('.tgz') ||
    name.endsWith('.7z') ||
    name.endsWith('.rar') ||
    name.endsWith('.bz2') ||
    name.endsWith('.xz')
  ) {
    return {
      category: 'archive',
      label: '归档',
      badgeClass: 'file-type-badge badge-archive',
      iconColor: '#c597ed',
      isRestricted: false,
      IconComponent: FileArchive,
    };
  }

  // Plain / script text
  if (
    name.endsWith('.txt') ||
    name.endsWith('.md') ||
    name.endsWith('.markdown') ||
    name.endsWith('.sh') ||
    name.endsWith('.bat') ||
    name.endsWith('.cmd') ||
    name.endsWith('.xml') ||
    name.endsWith('.csv') ||
    name.endsWith('.tsv') ||
    name.endsWith('.sample')
  ) {
    return {
      category: 'text',
      label: '文本',
      badgeClass: 'file-type-badge badge-text',
      iconColor: '#80e267',
      isRestricted: false,
      IconComponent: FileText,
    };
  }

  // Binary data / world saves / media
  if (
    name.endsWith('.dat') ||
    name.endsWith('.dat_old') ||
    name.endsWith('.mca') ||
    name.endsWith('.mcr') ||
    name.endsWith('.bin') ||
    name.endsWith('.nbt') ||
    name.endsWith('.so') ||
    name.endsWith('.dll') ||
    name.endsWith('.exe') ||
    name.endsWith('.dylib') ||
    name.endsWith('.png') ||
    name.endsWith('.jpg') ||
    name.endsWith('.jpeg') ||
    name.endsWith('.gif') ||
    name.endsWith('.ico') ||
    name.endsWith('.webp') ||
    name.endsWith('.ogg') ||
    name.endsWith('.mp3')
  ) {
    return {
      category: 'binary',
      label: '数据',
      badgeClass: 'file-type-badge badge-binary',
      iconColor: '#8bafe0',
      isRestricted: false,
      IconComponent: Binary,
    };
  }

  // Default file fallback
  return {
    category: 'file',
    label: '文件',
    badgeClass: 'file-type-badge badge-generic',
    iconColor: '#a5b29d',
    isRestricted: false,
    IconComponent: File,
  };
}

export function matchesLocalTypeFilter(entry: FileEntry, filter: LocalTypeFilter): boolean {
  if (filter === 'all') return true;
  const visual = getFileVisualInfo(entry);
  if (filter === 'directory') return visual.category === 'directory';
  if (filter === 'config') return visual.category === 'config';
  if (filter === 'text') return visual.category === 'text';
  if (filter === 'log') return visual.category === 'log';
  if (filter === 'archive') return visual.category === 'archive';
  if (filter === 'binary') return visual.category === 'binary' || visual.category === 'java';
  return true;
}

export function formatMtime(mtime?: number): string {
  if (!mtime || !Number.isFinite(mtime)) return '—';
  const d = new Date(mtime * 1000);
  const pad = (n: number) => (n < 10 ? `0${n}` : String(n));
  const year = d.getFullYear();
  const month = pad(d.getMonth() + 1);
  const day = pad(d.getDate());
  const hours = pad(d.getHours());
  const minutes = pad(d.getMinutes());
  return `${year}-${month}-${day} ${hours}:${minutes}`;
}

export interface BreadcrumbProps {
  path: string;
  onNavigate: (targetPath: string) => void;
  disabled?: boolean;
}

export function Breadcrumb({ path, onNavigate, disabled }: BreadcrumbProps) {
  const parts = path.split('/').filter(Boolean);
  return (
    <nav aria-label="目录路径导航" className="file-breadcrumb mc-scrollbar">
      <button
        type="button"
        className={`breadcrumb-item ${!path ? 'is-current' : ''}`}
        disabled={disabled}
        onClick={() => onNavigate('')}
        aria-current={!path ? 'location' : undefined}
        title="返回实例根目录"
      >
        <span className="breadcrumb-root-tag">实例</span>
      </button>
      {parts.map((part, index) => {
        const targetPath = parts.slice(0, index + 1).join('/');
        const isCurrent = index === parts.length - 1;
        return (
          <React.Fragment key={targetPath}>
            <span className="breadcrumb-separator" aria-hidden="true">
              /
            </span>
            <button
              type="button"
              className={`breadcrumb-item ${isCurrent ? 'is-current' : ''}`}
              disabled={disabled}
              onClick={() => onNavigate(targetPath)}
              aria-current={isCurrent ? 'location' : undefined}
              title={targetPath}
            >
              <span className="breadcrumb-text">{part}</span>
            </button>
          </React.Fragment>
        );
      })}
    </nav>
  );
}

export interface SearchHitItemProps {
  path: string;
  line?: number;
  snippet?: string;
  isSelected: boolean;
  disabled?: boolean;
  onClick: () => void;
}

export function SearchHitRow({
  path,
  line,
  snippet,
  isSelected,
  disabled,
  onClick,
}: SearchHitItemProps) {
  return (
    <button
      type="button"
      className={`file-entry search-hit-entry ${isSelected ? 'selected' : ''}`}
      disabled={disabled}
      onClick={onClick}
      title={`${path}${line ? ` (第 ${line} 行)` : ''}`}
    >
      <div className="file-entry-primary">
        <Search size={14} className="file-entry-icon search-hit-icon" />
        <span className="file-entry-name font-mono-code">{path}</span>
        <span className="file-type-badge badge-search-hit font-pixel">
          {line ? `行 ${line}` : '命中'}
        </span>
      </div>
      {snippet && (
        <div className="file-entry-meta">
          <span className="search-hit-snippet font-mono-code truncate">{snippet}</span>
        </div>
      )}
    </button>
  );
}
