import { type Href, router } from 'one'
import type { MobileChatOpenOptions } from './mobileChatOpenIntent'

// Shared task and inbox screens render on web too. Native resolution selects
// openMobileChat.ios.ts and hands the request to Overview; web keeps its
// existing explanatory /session/:id route instead of being dumped at root.
export async function openMobileChat(
  sessionId: string,
  _options?: MobileChatOpenOptions
) {
  const normalizedSessionId = sessionId.trim()
  if (!normalizedSessionId) return false
  try {
    await router.push(`/session/${encodeURIComponent(normalizedSessionId)}` as Href)
    return true
  } catch {
    return false
  }
}

export function clearMobileChatSelection() {}
