import { type Href, router } from 'one'

// a shell job opens as its own terminal screen; the chat's back returns to the chat
export function openSessionTerminal(sessionId: string) {
  router.push(`/session/${encodeURIComponent(sessionId)}/terminal` as Href)
}
