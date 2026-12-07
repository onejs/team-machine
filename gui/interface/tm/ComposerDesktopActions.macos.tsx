import { useEffect, useRef, useSyncExternalStore, type RefObject } from 'react'

type MacFileDropPhase = 'enter' | 'leave' | 'drop'
type DropHandler = (paths: string[]) => void

declare global {
  var __peachMacFileDrop: ((phase: MacFileDropPhase, windowId: string, paths: string[]) => boolean) | undefined
}

const handlers: Array<{ current: DropHandler }> = []
const hoverListeners = new Set<() => void>()
let hovering = false

function setHovering(next: boolean) {
  if (hovering === next) return
  hovering = next
  for (const listener of hoverListeners) listener()
}

function subscribeHover(listener: () => void) {
  hoverListeners.add(listener)
  return () => hoverListeners.delete(listener)
}

function getHoverSnapshot() {
  return hovering
}

function ensureHostBridge() {
  if (globalThis.__peachMacFileDrop) return
  globalThis.__peachMacFileDrop = (phase, _windowId, paths) => {
    const active = handlers.at(-1)
    if (!active) {
      setHovering(false)
      return false
    }
    if (phase === 'enter') {
      setHovering(true)
      return true
    }
    if (phase === 'leave') {
      setHovering(false)
      return true
    }
    setHovering(false)
    if (Array.isArray(paths) && paths.length > 0) {
      active.current(paths)
      return true
    }
    return false
  }
}

export function ComposerDesktopActions(_props: {
  draft: RefObject<string>
  onPick: () => void
  onAddPath: () => void
}) {
  return null
}

export function useMacFileDropHover() {
  return useSyncExternalStore(subscribeHover, getHoverSnapshot, getHoverSnapshot)
}

export function useComposerFileDrop(
  _input: RefObject<unknown>,
  onDrop: (paths: string[]) => void,
  enabled: boolean,
) {
  const callback = useRef(onDrop)
  callback.current = onDrop
  useEffect(() => {
    if (!enabled) return
    ensureHostBridge()
    handlers.push(callback)
    return () => {
      const idx = handlers.indexOf(callback)
      if (idx >= 0) handlers.splice(idx, 1)
      if (!handlers.length) setHovering(false)
    }
  }, [enabled])
}
