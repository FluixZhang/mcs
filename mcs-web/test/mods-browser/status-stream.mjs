import { EventEmitter, once } from 'node:events';

// Match doc/mods-status-stream.md: a frame invalidates reads; it is not task data.
export async function mockModStatus(page) {
  const clients = new Map(), revisions = new Map(), connections = [], withheld = new Set();
  const events = new EventEmitter();
  const initial = () => ({sync:0, tasks:0, batch:0, mutations:0, upgrade:0, inventory:0});
  const send = (id, ws) => ws.send(JSON.stringify({type:'mods_status', revisions:revisions.get(id)}));
  await page.routeWebSocket('**/api/instances/*/mods/status/stream', ws => {
    const id = decodeURIComponent(new URL(ws.url()).pathname.split('/')[3]);
    connections.push(id);
    if (!clients.has(id)) clients.set(id,new Set());
    if (!revisions.has(id)) revisions.set(id,initial());
    clients.get(id).add(ws);
    ws.onClose(() => clients.get(id).delete(ws));
    if (!withheld.has(id)) send(id,ws);
    events.emit('connected:'+id);
  });
  return {connections, clients,
    nextConnection: id => once(events,'connected:'+id,{signal:AbortSignal.timeout(5000)}),
    change(id,...keys) {
      if (!revisions.has(id)) revisions.set(id,initial());
      for (const key of keys) revisions.get(id)[key]++;
      for (const ws of clients.get(id) || []) send(id,ws);
    },
    resume(id) {
      withheld.delete(id);
      for (const ws of clients.get(id)) send(id,ws);
    },
    disconnect(id) {
      withheld.add(id);
      for (const ws of clients.get(id)) ws.close({code:1001,reason:'fixture disconnected'});
      clients.get(id).clear();
    },
  };
}
