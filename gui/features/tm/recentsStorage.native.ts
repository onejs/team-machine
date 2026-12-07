import { One } from 'one'
import type { RecentsStorageKeys } from './recentsStorage'

export const recentsStorageIsAsync = true

export function readRecentsStorage({ nativeKey }: RecentsStorageKeys): Promise<string | null> {
  return One.SecureStore.getItem(nativeKey)
}

export function writeRecentsStorage({ nativeKey }: RecentsStorageKeys, value: string): Promise<void> {
  return One.SecureStore.setItem(nativeKey, value)
}
