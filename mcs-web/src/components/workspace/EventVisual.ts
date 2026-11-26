import { lifecycleEventLabels } from './lifecyclePresentation.ts';
import { AlertCircle, Clock, Cpu, FileSearch, FileText, Package, Play, PowerOff, RefreshCw, ScrollText, Trash2, type LucideIcon } from 'lucide-react';

export const EVENT_KIND_LABELS: Record<string, string> = {
  ...lifecycleEventLabels,
  patch_apply: '整合包 Patch',
  backup: '创建备份',
  rollback: '回滚存档',
  install: '安装',
  installation: '实例安装',
  register: '注册',
  instance_recover: '恢复实例状态',
  world_render_chunk: '渲染世界区块',
  start: '启动',
  started: '启动',
  stop: '停止',
  stopped: '停止',
  crash: '崩溃',
  spawn_failed: '启动失败',
  killed: '强制终止',
  recover: '恢复',
  bridge_install: '安装 Bridge',
  bridge_replace: '更新 Bridge',
  bridge_uninstall: '卸载 Bridge',
  mod_sync: '更新模组信息',
  mod_diagnose: '模组信息分析',
  mod_upgrade: '升级模组',
  mod_disable_clients: '停用客户端模组',
  mod_enable: '启用模组',
  mod_disable: '停用模组',
  mod_delete: '删除模组',
  mod_metadata_clear: '清除模组识别缓存',
  mod_add_metadata: '读取模组信息',
  mod_add_acquire: '下载模组文件',
  mod_add_required_scan: '安装前扫描',
  mod_add_scan_link: '关联检查日志',
  mod_add_prepare: '准备添加模组',
  mod_upload_inspect: '上传模组检验',
  mod_install: '安装模组',
  mod_install_success: '安装模组成功',
  mod_impact_disable: '联动停用模组',
  mod_impact_delete: '联动删除模组',
  mod_recovery_accept_intent: '请求确认恢复',
  mod_recovery_confirmed: '恢复状态已确认',
  mod_scan: '模组扫描',
  mod_refresh: '模组刷新',
  // 文件管理操作事件
  file_intent: '文件操作意向',
  file_result: '文件操作结果',
  file_edit: '编辑文件',
  file_create: '新建文件或目录',
  file_upload: '上传文件',
  file_delete: '删除文件或目录',
  file_move: '移动或重命名',
  file_copy: '复制文件',
  file_cut: '剪切移动',
  file_copy_batch: '批量复制文件',
  file_move_batch: '批量剪切移动',
  file_transfer: '文件传输',
  // 系统与配置文件事件
  jvm_config: 'JVM 配置更新',
  jvm_import: 'JVM 配置导入',
  properties_update: '配置文件更新',
  properties_raw: '原始配置编辑',
  java_runtime: 'Java 运行时配置',
};

export function eventKindLabel(kind: string): string {
  return EVENT_KIND_LABELS[kind] ?? kind;
}

/** Compact event icon scheme; raw event kinds remain unchanged. */
export function getEventVisual(kind: string): { Icon: LucideIcon; color: string } {
  if (kind.includes('crash') || kind.includes('fail') || kind === 'killed') return { Icon: AlertCircle, color: '#ff6b6b' };
  if (Object.hasOwn(lifecycleEventLabels, kind)) return { Icon: Clock, color: '#6cdbf0' };
  if (['start', 'started', 'mod_enable'].includes(kind)) return { Icon: Play, color: '#8fdf76' };
  if (['stop', 'stopped', 'mod_disable', 'mod_disable_clients', 'mod_impact', 'mod_impact_disable'].includes(kind)) return { Icon: PowerOff, color: '#e5c158' };
  if (kind === 'mod_upgrade') return { Icon: RefreshCw, color: '#6cdbf0' };
  if (kind === 'mod_diagnose' || kind === 'mod_add_required_scan') return { Icon: FileSearch, color: '#6cdbf0' };
  if (['recover', 'mod_sync', 'mod_scan', 'mod_refresh', 'mod_recovery_accept_intent', 'mod_recovery_confirmed'].includes(kind) || kind.startsWith('mod_recovery')) return { Icon: RefreshCw, color: '#8fdf76' };
  if (['mod_delete', 'mod_metadata_clear', 'mod_impact_delete', 'file_delete'].includes(kind)) return { Icon: Trash2, color: '#ff8888' };
  if (kind.startsWith('bridge_') || ['jvm_config', 'jvm_import', 'java_runtime'].includes(kind)) return { Icon: Cpu, color: '#cca2f7' };
  if (kind === 'patch_apply') return { Icon: Package, color: '#6cdbf0' };
  if (kind.startsWith('file_')) return { Icon: FileText, color: '#7dd3fc' };
  if (['install', 'register', 'mod_install', 'mod_upload', 'mod_additions', 'upload_inspect', 'community_prepare', 'mod_add_prepare', 'mod_upload_inspect', 'mod_install_success'].includes(kind) || kind.startsWith('mod_addition') || kind.startsWith('mod_install') || kind.startsWith('mod_add_')) return { Icon: Package, color: '#6cdbf0' };
  return { Icon: ScrollText, color: '#a4ad9f' };
}
