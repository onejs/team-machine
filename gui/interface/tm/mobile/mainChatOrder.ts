import { createContext, useSyncExternalStore } from 'react'
import { sectionedOverviewItems } from '../overviewGridNativeModel'
import type { OverviewListItem } from '../overviewGridNativeTypes'
import type { OverviewCard } from '../overviewModel'
import { createSelectionStore } from '../selectionStore'

export const mainChatReturnSelection = createSelectionStore()
export const MainChatReturnSelectionContext = createContext('')

// visible top-to-bottom session order published by the main overview list so a
// full-screen chat's right-edge swipe advances along the exact list the user saw.
let mainOrder: readonly string[] = []
const mainOrderListeners = new Set<() => void>()

export function subscribeMainChatOrder(listener: () => void) {
  mainOrderListeners.add(listener)
  return () => {
    mainOrderListeners.delete(listener)
  }
}

export function useMainChatOrder(): readonly string[] {
  return useSyncExternalStore(subscribeMainChatOrder, getMainChatOrder, getMainChatOrder)
}

export function sessionIdsFromOverviewItems(items: readonly OverviewListItem[]): string[] {
  const ids: string[] = []
  const seen = new Set<string>()
  for (const item of items) {
    if (!('card' in item)) continue
    const id = item.card.sessionId
    if (seen.has(id)) continue
    seen.add(id)
    ids.push(id)
  }
  return ids
}

export function setMainChatOrder(ids: readonly string[]) {
  if (ids.length === mainOrder.length && ids.every((id, index) => id === mainOrder[index])) return
  mainOrder = ids
  for (const listener of mainOrderListeners) listener()
}

// fast-path check against current mainOrder so 1-row updates never allocate
// a Set(N) + string[N] when the visible session sequence is unchanged.
export function publishMainChatOrderFromItems(items: readonly OverviewListItem[]) {
  let idx = 0
  let matched = true
  for (let i = 0; i < items.length; i++) {
    const item = items[i]!
    if (item.type !== 'card' && item.type !== 'child') continue
    if (idx < mainOrder.length && mainOrder[idx] === item.card.sessionId) {
      idx++
    } else {
      matched = false
      break
    }
  }
  if (matched && idx === mainOrder.length) return
  setMainChatOrder(sessionIdsFromOverviewItems(items))
}

export function getMainChatOrder(): readonly string[] {
  return mainOrder
}

export function resolveMainChatOrder(
  publishedOrder: readonly string[],
  fallbackCards: readonly OverviewCard[],
): readonly string[] {
  if (publishedOrder.length > 0) {
    if (fallbackCards.length === 0) return publishedOrder
    const live = new Set(fallbackCards.map((card) => card.sessionId))
    const filtered = publishedOrder.filter((id) => live.has(id))
    if (filtered.length > 0) return filtered
  }
  if (fallbackCards.length === 0) return []
  return sessionIdsFromOverviewItems(sectionedOverviewItems([...fallbackCards], []))
}

export function nextChatSessionId(
  currentId: string,
  publishedOrder: readonly string[],
  fallbackCards: readonly OverviewCard[],
): string | undefined {
  const order = resolveMainChatOrder(publishedOrder, fallbackCards)
  if (order.length === 0) return undefined
  const index = order.indexOf(currentId)
  if (index >= 0) return order[index + 1]
  return order.find((id) => id !== currentId)
}

export function adjacentChatSessionId(
  currentId: string,
  offset: number,
  order: readonly string[],
  fallbackId?: string,
): string | undefined {
  if (!offset || order.length === 0) return undefined
  if (currentId) {
    const index = order.indexOf(currentId)
    if (index >= 0) return order[index + offset]
  }
  if (fallbackId && fallbackId !== currentId) {
    const fallbackIndex = order.indexOf(fallbackId)
    if (fallbackIndex >= 0) {
      if (!currentId && offset < 0) return fallbackId
      return order[fallbackIndex + offset] ?? fallbackId
    }
  }
  return order.find((id) => id !== currentId)
}

// right-edge pull gesture contract for advancing to the next chat in place.
export const RIGHT_EDGE_SWIPE_ZONE = 40
export const RIGHT_EDGE_SWIPE_ACTIVATE_X = 12
export const RIGHT_EDGE_SWIPE_FAIL_Y = 14
export const RIGHT_EDGE_SWIPE_HORIZONTAL_RATIO = 1.35
export const RIGHT_EDGE_SWIPE_COMMIT_MAX = 112
export const RIGHT_EDGE_SWIPE_COMMIT_RATIO = 0.26
export const RIGHT_EDGE_SWIPE_FLICK_DX = 36
export const RIGHT_EDGE_SWIPE_FLICK_VELOCITY = -420

export function rightEdgeSwipeCommitThreshold(screenWidth: number): number {
  return Math.min(RIGHT_EDGE_SWIPE_COMMIT_MAX, Math.max(76, Math.round(screenWidth * RIGHT_EDGE_SWIPE_COMMIT_RATIO)))
}

export function rightEdgeSwipeShouldCommit({
  dx,
  velocityX,
  screenWidth,
}: {
  dx: number
  velocityX: number
  screenWidth: number
}): boolean {
  const threshold = rightEdgeSwipeCommitThreshold(screenWidth)
  if (dx <= -threshold) return true
  return dx <= -RIGHT_EDGE_SWIPE_FLICK_DX && velocityX <= RIGHT_EDGE_SWIPE_FLICK_VELOCITY
}
