import { notifyBrowser } from './browserNotification'

export function sendStrongAlert(title: string, message: string, origin: string | undefined, sessionId?: string) {
  notifyBrowser(title, message, origin, sessionId)
}
