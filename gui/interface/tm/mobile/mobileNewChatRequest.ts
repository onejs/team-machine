import { useSyncExternalStore } from 'react'

// a request to open the new chat sheet with a prompt, from a surface that does
// not own the sheet (an inbox thread, a task). no project picks the current
// chat's project.
export type MobileNewChatRequest = {
  projectId?: string
  prompt: string
  // names the launched chat and its slug, so a task's agent is findable by what it works on.
  title?: string
}

let pendingRequest: MobileNewChatRequest | undefined
const listeners = new Set<() => void>()

function publish(next: MobileNewChatRequest | undefined) {
  pendingRequest = next
  listeners.forEach((listener) => listener())
}

export function queueMobileNewChatRequest(request: MobileNewChatRequest) {
  publish(request)
}

export function getMobileNewChatRequest() {
  return pendingRequest
}

export function clearMobileNewChatRequest() {
  publish(undefined)
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function useMobileNewChatRequest() {
  return useSyncExternalStore(subscribe, getMobileNewChatRequest, getMobileNewChatRequest)
}
