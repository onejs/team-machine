import { useSafeAreaFrame, useSizeClass } from 'one'
import { useLayoutEffect, useSyncExternalStore } from 'react'
import { useCoverDisplay } from '../coverDisplay'

// the width of the open Duo's list column, which the dock sheet sits over. zero while it is
// hidden. the divider moves it every frame, so only the placement reads the width itself.
let column = 0
// whether the open Duo is showing its chat without the list. known before the column has a
// width, so the sheet stays put while the Duo unfolds
let hidden = false
const listeners = new Set<() => void>()
const emit = () => listeners.forEach((listener) => listener())
const write = (next: number) => {
  if (next === column) return
  column = next
  emit()
}
export const setDockColumnHidden = (next: boolean) => {
  if (next === hidden) return
  hidden = next
  emit()
}
const isShown = () => column > 0
const isHidden = () => hidden

export const dockSheetColumn = {
  width: () => column,
  subscribe: (listener: () => void) => {
    listeners.add(listener)
    return () => void listeners.delete(listener)
  },
}

export const useDockColumnHidden = () => useSyncExternalStore(dockSheetColumn.subscribe, isHidden)

// a folded Duo keeps its split view mounted with the open layout
export function useDockBesideChat() {
  const shown = useSyncExternalStore(dockSheetColumn.subscribe, isShown)
  const cover = useCoverDisplay()
  return useSizeClass().horizontal === 'regular' && !cover && shown
}

/** mounts in the list column under its own safe-area provider, which reads the column's live size */
export function DockSheetColumn({ shown }: { shown: boolean }) {
  const { width } = useSafeAreaFrame()
  useLayoutEffect(() => write(shown ? width : 0), [width, shown])
  useLayoutEffect(() => () => write(0), [])
  return null
}
