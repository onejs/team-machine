import { useCallback, useMemo, useSyncExternalStore } from 'react'

// a media query re-renders only when the width crosses minWidth, not on every resize step.
export function useWorkspaceWide(minWidth: number) {
  const query = useMemo(() => window.matchMedia(`(min-width: ${minWidth}px)`), [minWidth])
  const subscribe = useCallback((change: () => void) => {
    query.addEventListener('change', change)
    return () => query.removeEventListener('change', change)
  }, [query])
  return useSyncExternalStore(subscribe, () => query.matches)
}
