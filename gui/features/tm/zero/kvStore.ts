// Web kvStore: IndexedDB → instant load on reload (Zero rehydrates from
// the cached rows before the sync completes, so the sidebar is non-blank
// on the first paint of a returning session). Team Machine is single-tenant
// so we don't gate by userId — the 'team-machine' fixed userID always uses
// idb on web.

export function createKVStore(): 'idb' | 'mem' {
  if (typeof indexedDB === 'undefined') return 'mem'
  return 'idb'
}
