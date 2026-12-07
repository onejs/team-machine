import { One } from 'one'
import { useSyncExternalStore } from 'react'

const APP_STORE_BUNDLE_ID = 'dev.tamagui.agentbus'

// disabled until the App Store subscription metadata is ready for submission;
// while false, Support UI stays hidden and every perk stays open.
export const supportPurchasable = false

// non-App-Store iOS builds (dev, direct v3) unlock perks while keeping Support reachable.
const devBuild = (() => {
  if (One.platform !== 'ios') return false
  try {
    const id = One.AppInfo?.applicationId
    return typeof id === 'string' && id.length > 0 && id !== APP_STORE_BUNDLE_ID
  } catch {
    return false
  }
})()

// persisted so skins apply on the first frame; StoreKit confirms it on launch and on every transaction.
const SUPPORT_KEY = 'tm.support.v1'
const listeners = new Set<() => void>()

let supporterActive = (() => {
  try {
    return One.Storage.getItem(SUPPORT_KEY) === '1'
  } catch {
    return false
  }
})()

export function setSupporterActive(active: boolean) {
  if (active === supporterActive) return
  supporterActive = active
  try {
    One.Storage.setItem(SUPPORT_KEY, active ? '1' : '0')
  } catch {
    // storage may be unavailable before bootstrap
  }
  for (const listener of listeners) listener()
}

export function subscribeSupporter(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export const isSupporter = () => supporterActive
export const perksUnlocked = () => supporterActive || !supportPurchasable || devBuild

export const useIsSupporter = () => useSyncExternalStore(subscribeSupporter, isSupporter, isSupporter)
export const usePerksUnlocked = () => useSyncExternalStore(subscribeSupporter, perksUnlocked, perksUnlocked)
