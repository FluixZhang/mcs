import React, { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { HomePanel } from '../../src/components/workspace/HomePanel';
import { ServiceConfigPanel } from '../../src/components/workspace/ServiceConfigPanel';
import { TaskDrawer } from '../../src/components/tasks/TaskDrawer';
import { TransferDiffModal } from '../../src/components/workspace/files/TransferDiffModal';
import { WorkspaceDialog } from '../../src/components/workspace/WorkspaceDialog';
import type { TransferPreflightItem, TransferResolution } from '../../src/components/workspace/files/transferApi';
import '../../src/index.css';
import '../../src/workspace-shell.css';
import '../../src/components/workspace/files/files.css';
import '../../src/components/workspace/files/transfer.css';

const longName = '超长实例与任务名称'.repeat(30);
const destination = `config/${'deep-directory/'.repeat(20)}server.properties`;
const item: TransferPreflightItem = {
  source: { path: 'source.properties', kind: 'file', size: 12, mtime: 1700000000, revision: 'source' },
  target: { path: destination, kind: 'file', size: 12, mtime: 1700000000, revision: 'target' },
  destination,
  status: 'conflict',
};

function Fixture() {
  const view = new URLSearchParams(location.search).get('view');
  const [open, setOpen] = useState(false);
  const [resolution, setResolution] = useState<TransferResolution>('skip');
  if (view === 'resumable') return <main>
    <button onClick={() => setOpen(true)}>查看操作</button>
    <WorkspaceDialog title="操作进度" hidden={!open} minimizeOnly onMinimize={() => setOpen(false)} onClose={() => { throw new Error('unexpected close'); }}>
      <label>任务草稿<input /></label>
    </WorkspaceDialog>
  </main>;
  if (view === 'task') return <TaskDrawer isOpen onToggle={() => {}} mode="live"
    installerSession={null} onResumeInstaller={() => {}} tasks={[{
      id: 'fixture-task', kind: 'installation', status: 'succeeded', created: 1700000000,
      name: longName, logs: [{ seq: 1, stage: 'complete', level: 'info', message: 'fixture log' }],
    }]} />;
  if (view === 'transfer') return <main className="p-4">
    <button className="ui-btn" onClick={() => setOpen(true)}>打开差异</button>
    <output aria-label="所选策略">{resolution}</output>
    {open && <TransferDiffModal item={item} loading={false} original="old value" changed="new value"
      mode="move" resolution={resolution} metaNotice="仅设置策略，不执行文件传输"
      onSetResolution={(_, value) => setResolution(value)} onClose={() => setOpen(false)} formatMtime={() => 'fixture time'} />}
  </main>;
  if (view === 'service') return <ServiceConfigPanel instanceId="fixture" serverState="STOPPED" />;
  return <HomePanel instance={{ id: 'fixture', name: longName, state: 'STOPPED', loader: 'fabric', loader_version: '0.16.0', mc_version: '1.21' }}
    serverState="STOPPED" onBasicInfoSaved={() => {}} onStart={() => {}} onLifecycleAccepted={() => {}} showToast={() => {}} />;
}

createRoot(document.getElementById('root')!).render(<Fixture />);
