import { useSyncExternalStore } from 'react'

export type PendingReparent = {
  sourceId: string
  invalidTargetIds: ReadonlySet<string>
}

let selected: readonly string[] = []
let enabled = false
let pendingMention: readonly string[] = []
let mentionGeneration = 0
let pendingReparent: PendingReparent | null = null
let reparentGeneration = 0
const listeners = new Set<() => void>()

function emit() {
  listeners.forEach((listener) => listener())
}

function setSelected(next: readonly string[]) {
  selected = next
  emit()
}

export function selectMultipleSession(id: string) {
  if (pendingReparent) {
    pendingReparent = null
    reparentGeneration += 1
  }
  if (!selected.includes(id)) setSelected([...selected, id])
}

export function removeMultipleSession(id: string) {
  setSelected(selected.filter((item) => item !== id))
}

export function clearMultipleSessions() {
  if (!selected.length) return
  setSelected([])
}

export function getMultipleSessions() {
  return selected
}

export function setMultipleSelectionEnabled(value: boolean) {
  enabled = value
  if (!value) {
    cancelMultipleMention()
    cancelReparentSession()
    clearMultipleSessions()
  }
}

export function multipleSelectionEnabled() {
  return enabled
}

export function beginReparentSession(sourceId: string, invalidTargetIds: ReadonlySet<string>) {
  selected = []
  pendingReparent = { sourceId, invalidTargetIds }
  const generation = ++reparentGeneration
  emit()
  return () => {
    if (generation === reparentGeneration) cancelReparentSession()
  }
}

export function cancelReparentSession() {
  if (!pendingReparent) return
  pendingReparent = null
  reparentGeneration += 1
  emit()
}

export function getPendingReparent() {
  return pendingReparent
}

export function usePendingReparent() {
  return useSyncExternalStore(subscribe, getPendingReparent)
}

export function beginMultipleMention() {
  pendingMention = selected
  const generation = ++mentionGeneration
  clearMultipleSessions()
  return () => {
    if (generation === mentionGeneration) cancelMultipleMention()
  }
}

export function cancelMultipleMention() {
  pendingMention = []
  mentionGeneration += 1
}

export function takeMultipleMention() {
  const result = pendingMention
  cancelMultipleMention()
  return result
}

export function useMultipleSessions() {
  return useSyncExternalStore(subscribe, getMultipleSessions)
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

// a row reads only its own mark, so a selection change re-renders the rows it
// touches plus every row when select mode turns on or off.
export function useMultipleSelectionMark(id: string): 'off' | 'unchecked' | 'checked' {
  return useSyncExternalStore(subscribe, () => (!selected.length ? 'off' : selected.includes(id) ? 'checked' : 'unchecked'))
}
