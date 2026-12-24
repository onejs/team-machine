import { useSafeAreaFrame, useSizeClass } from 'one'
import { useLayoutEffect, useSyncExternalStore } from 'react'
import { useCoverDisplay } from '../coverDisplay'

// the open Duo's list column, which the dock sheet sits over. 0 while no column shows.
let width = 0
const listeners = new Set<() => void>()
const subscribe = (listener: () => void) => {
  listeners.add(listener)
  return () => void listeners.delete(listener)
}
const read = () => width
const write = (next: number) => {
  if (next === width) return
  width = next
  listeners.forEach((listener) => listener())
}

// a folded Duo keeps its split view mounted with the open width
export function useDockSheetColumn() {
  const column = useSyncExternalStore(subscribe, read)
  const cover = useCoverDisplay()
  return useSizeClass().horizontal === 'regular' && !cover ? column : 0
}

/** mounts in the list column under its own safe-area provider, which reads the column's live size */
export function DockSheetColumn({ shown }: { shown: boolean }) {
  const { width: columnWidth } = useSafeAreaFrame()
  useLayoutEffect(() => write(shown ? columnWidth : 0), [columnWidth, shown])
  useLayoutEffect(() => () => write(0), [])
  return null
}
