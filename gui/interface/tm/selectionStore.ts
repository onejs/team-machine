import { useSyncExternalStore } from "react";

// row subscribers receive a boolean snapshot so a selection change repaints only the two affected rows.

export type SelectionStore = {
  /** imperatively set the selected id. no-op + no notify if unchanged. */
  setActiveId: (id: string) => void;
  /** read the selected id (for non-reactive callers). */
  getActiveId: () => string;
  /** subscribe to any change of the active id. */
  subscribe: (listener: () => void) => () => void;
};

export function createSelectionStore(initialId = ""): SelectionStore {
  let activeId = initialId;
  const listeners = new Set<() => void>();

  const getActiveId = () => activeId;

  const setActiveId = (id: string) => {
    const next = id ?? "";
    if (next === activeId) return;
    activeId = next;
    for (const listener of listeners) listener();
  };

  const subscribe = (listener: () => void) => {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  };

  return { setActiveId, getActiveId, subscribe };
}

// reactive read of the whole active id — used where a consumer genuinely needs the
// id (rare). prefer useIsSelected in list rows: it re-renders only on the two
// rows whose active state flips, not on every selection change.
export function useActiveSelectionId(store: SelectionStore): string {
  return useSyncExternalStore(store.subscribe, store.getActiveId, store.getActiveId);
}

// per-row reactive read: returns whether `id` is the active row. the snapshot is a
// boolean, so a row only re-renders when ITS own active state changes — the scrub's
// deselected row and newly-selected row, and nothing else.
export function useIsSelected(store: SelectionStore, id: string | undefined): boolean {
  return useSyncExternalStore(
    store.subscribe,
    () => store.getActiveId() === id,
    () => store.getActiveId() === id,
  );
}
