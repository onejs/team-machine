import { openSessionMention } from '~/interface/tm/openSessionMention'

export function notifyBrowser(title: string, message: string, origin?: string, sessionId?: string) {
  if (typeof Notification === 'undefined') return
  // the web Notification API has no subtitle slot, so the sender goes in the
  // body — an alert nobody can attribute is the thing being fixed here
  const body = origin ? `${message}\nfrom ${origin}` : message
  const show = () => {
    // one tag per session: every open tab raises the same alert, and the
    // browser keeps one of them
    const notification = new Notification(title, { body, tag: sessionId ? `tm-alert:${sessionId}` : undefined })
    if (!sessionId) return
    notification.onclick = () => {
      window.focus()
      openSessionMention(sessionId)
      notification.close()
    }
  }
  if (Notification.permission === 'granted') show()
  else if (Notification.permission === 'default' && typeof Notification.requestPermission === 'function') {
    void Notification.requestPermission().then((permission) => {
      if (permission === 'granted') show()
    })
  }
}
