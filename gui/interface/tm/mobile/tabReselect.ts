// a press on the tab already selected. ios scrolls the tab's first scroll view to
// its top and gives up when that one scrolls sideways, so each list listens here.
const listeners = new Map<string, Set<() => void>>()

export function reselectTab(tab: string) {
  for (const listener of listeners.get(tab) ?? []) listener()
}

export function onTabReselect(tab: string, listener: () => void) {
  const set = listeners.get(tab) ?? new Set()
  listeners.set(tab, set)
  set.add(listener)
  return () => {
    set.delete(listener)
  }
}
