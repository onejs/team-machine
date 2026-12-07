import type { ShareItem } from '../tm/types'

export function useCachedShareItems(liveItems: ShareItem[], _sessionId?: string): ShareItem[] {
  return liveItems
}
