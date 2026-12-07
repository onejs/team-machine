import { openSessionMention } from './openSessionMention'
import { sessionIdFromMentionHref } from './sessionMentions'

export function openMentionLink(href: string) {
  const sessionId = sessionIdFromMentionHref(href)
  if (sessionId) openSessionMention(sessionId)
  return sessionId !== null
}
