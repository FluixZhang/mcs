import test from 'node:test';
import assert from 'node:assert/strict';
import {
  WORKSPACE_TAB_IDS,
  isWorkspaceTab,
  parseWorkspaceRoute,
  formatWorkspaceRoute,
  formatWorkspaceLocation,
  resolveInitialWorkspaceRoute,
} from '../src/utils/workspace-route.ts';

test('parseWorkspaceRoute parses root, admin, and instance tab routes', () => {
  assert.deepEqual(parseWorkspaceRoute('/'), { kind: 'root' });
  assert.deepEqual(parseWorkspaceRoute(''), { kind: 'root' });
  assert.deepEqual(parseWorkspaceRoute('/admin'), { kind: 'admin' });
  assert.deepEqual(parseWorkspaceRoute('/admin/'), { kind: 'admin' });
  assert.deepEqual(parseWorkspaceRoute('/instances/srv-1/mods'), {
    kind: 'instance',
    instanceId: 'srv-1',
    tab: 'mods',
  });
  assert.deepEqual(parseWorkspaceRoute('/instances/srv-1/'), {
    kind: 'instance',
    instanceId: 'srv-1',
    tab: 'home',
  });
  assert.deepEqual(parseWorkspaceRoute('/instances/srv-1'), {
    kind: 'instance',
    instanceId: 'srv-1',
    tab: 'home',
  });
});

test('parseWorkspaceRoute decodes encoded instance ids and handles invalid inputs safely', () => {
  assert.deepEqual(parseWorkspaceRoute('/instances/my%20server%2B1/files?foo=1#top'), {
    kind: 'instance',
    instanceId: 'my server+1',
    tab: 'files',
  });
  // Unknown tab falls back to instance home while preserving instance id
  assert.deepEqual(parseWorkspaceRoute('/instances/srv-2/not-a-tab'), {
    kind: 'instance',
    instanceId: 'srv-2',
    tab: 'home',
  });
  // Malformed URI encoding falls back to root
  assert.deepEqual(parseWorkspaceRoute('/instances/%E0%A4%A/mods'), { kind: 'root' });
  // Whitespace-only id or unrecognized paths fall back to root
  assert.deepEqual(parseWorkspaceRoute('/instances/%20%20/mods'), { kind: 'root' });
  assert.deepEqual(parseWorkspaceRoute('/unknown/path'), { kind: 'root' });
  assert.deepEqual(parseWorkspaceRoute('/admin/extra'), { kind: 'root' });
  assert.deepEqual(parseWorkspaceRoute('/instances/srv-1/mods/extra'), { kind: 'root' });
});

test('formatWorkspaceRoute and formatWorkspaceLocation round-trip all workspace tabs', () => {
  assert.equal(formatWorkspaceRoute({ kind: 'root' }), '/');
  assert.equal(formatWorkspaceRoute({ kind: 'admin' }), '/admin');
  assert.equal(formatWorkspaceRoute({ kind: 'instance', instanceId: '', tab: 'mods' }), '/');

  for (const tab of WORKSPACE_TAB_IDS) {
    assert.equal(isWorkspaceTab(tab), true);
    const formatted = formatWorkspaceRoute({ kind: 'instance', instanceId: 'prod server/1', tab });
    assert.equal(formatted, `/instances/prod%20server%2F1/${tab}`);
    assert.deepEqual(parseWorkspaceRoute(formatted), {
      kind: 'instance',
      instanceId: 'prod server/1',
      tab,
    });
  }

  assert.equal(
    formatWorkspaceLocation({ showAdmin: true, instanceId: 'srv-1', tab: 'mods' }),
    '/admin',
  );
  assert.equal(
    formatWorkspaceLocation({ showAdmin: false, instanceId: 'srv-1', tab: 'events' }),
    '/instances/srv-1/events',
  );
  assert.equal(
    formatWorkspaceLocation({ showAdmin: false, instanceId: '', tab: 'mods' }),
    '/',
  );
});

test('resolveInitialWorkspaceRoute prefers explicit URL over stored fallback', () => {
  assert.deepEqual(
    resolveInitialWorkspaceRoute('/instances/alpha/mods', {
      storedInstanceId: 'beta',
      storedTaskTab: 'backups',
    }),
    { showAdmin: false, instanceId: 'alpha', tab: 'mods', fromUrl: true },
  );

  assert.deepEqual(
    resolveInitialWorkspaceRoute('/admin', {
      storedInstanceId: 'beta',
      storedTaskTab: 'mods',
    }),
    { showAdmin: true, instanceId: 'beta', tab: 'mods', fromUrl: true },
  );

  assert.deepEqual(
    resolveInitialWorkspaceRoute('/', {
      storedInstanceId: 'beta',
      storedTaskTab: 'backups',
    }),
    { showAdmin: false, instanceId: 'beta', tab: 'backups', fromUrl: false },
  );

  assert.deepEqual(
    resolveInitialWorkspaceRoute('/', {
      storedInstanceId: 'beta',
      legacyBackupsFlag: '1',
    }),
    { showAdmin: false, instanceId: 'beta', tab: 'backups', fromUrl: false },
  );

  assert.deepEqual(resolveInitialWorkspaceRoute('/'), {
    showAdmin: false,
    instanceId: '',
    tab: 'home',
    fromUrl: false,
  });
});
