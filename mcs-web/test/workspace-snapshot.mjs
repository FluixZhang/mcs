// The workspace HTTP response and every stream frame have the same shape.
export function workspaceSnapshot(instances, requestedId = '', overrides = {}) {
  const ids = instances.map(row => (row.metadata ?? row).id);
  const idle = () => ({ running: 0, blocked: 0, cleanup_pending: 0 });
  return {
    instances,
    selected_instance_id: ids.includes(requestedId) ? requestedId : ids[0] ?? null,
    global_activity: idle(),
    instance_activity: idle(),
    recent_operations: [],
    lifecycle_operation: null,
    ...overrides,
  };
}
