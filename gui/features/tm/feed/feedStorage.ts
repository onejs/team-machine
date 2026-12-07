import { One } from 'one'

function storage(): Storage | null {
  try {
    return typeof window === 'undefined' ? null : window.localStorage
  } catch {
    return null
  }
}

export async function readFeedStorage(key: string): Promise<string | null> {
  if (process.env.ONE_PLATFORM === 'ios' || process.env.ONE_PLATFORM === 'android') {
    return One.SecureStore.getItem(key)
  }
  return storage()?.getItem(key) ?? null
}

export async function writeFeedStorage(key: string, value: string): Promise<void> {
  if (process.env.ONE_PLATFORM === 'ios' || process.env.ONE_PLATFORM === 'android') {
    return One.SecureStore.setItem(key, value)
  }
  storage()?.setItem(key, value)
}
