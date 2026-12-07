import type { AlertButton } from './alert'

// an alert waiting for the app's AlertHost to present it in the shared Dialog
export type PendingAlert = {
  id: number
  title: string
  message?: string
  buttons: AlertButton[]
  cancelable: boolean
  onDismiss?: () => void
  input?: { secure: boolean; initialValue: string }
}

let nextId = 0
let queue: PendingAlert[] = []
const listeners = new Set<() => void>()

export function pushAlert(alert: Omit<PendingAlert, 'id'>) {
  queue = [...queue, { ...alert, id: ++nextId }]
  for (const listener of listeners) listener()
}

export function subscribeAlerts(listener: () => void) {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

export function currentAlert(): PendingAlert | undefined {
  return queue[0]
}

export function finishAlert(id: number) {
  queue = queue.filter((alert) => alert.id !== id)
  for (const listener of listeners) listener()
}
