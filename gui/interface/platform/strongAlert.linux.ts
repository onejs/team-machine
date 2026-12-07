import { One } from 'one'

export function sendStrongAlert(title: string, message: string, origin: string | undefined, _sessionId?: string) {
  void One.Notifications.schedule({
    content: { title, subtitle: origin, body: message },
    trigger: null,
  }).catch(console.error)
}
