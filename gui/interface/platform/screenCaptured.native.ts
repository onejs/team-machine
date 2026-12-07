import { One } from 'one'
import { useSyncExternalStore } from 'react'

// alerts and auto-opened cards stay off a screen that is being recorded or mirrored.
let captured = false
const listeners = new Set<() => void>()

function publish(state: string) {
  const next = state === 'active'
  if (next === captured) return
  captured = next
  for (const listener of listeners) listener()
}

One.ScreenCapture.addStateListener(publish)
void One.ScreenCapture.getState().then(publish)

export function isScreenCaptured() {
  return captured
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function useScreenCaptured() {
  return useSyncExternalStore(subscribe, isScreenCaptured)
}
