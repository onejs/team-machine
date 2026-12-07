export type RecentsStorageKeys = {
  webKey: string
  nativeKey: string
}

function storage(): Storage | null {
  try {
    return typeof window === 'undefined' ? null : window.localStorage
  } catch {
    return null
  }
}

export const recentsStorageIsAsync: boolean = false

export function readRecentsStorage({ webKey }: RecentsStorageKeys): string | null | Promise<string | null> {
  return storage()?.getItem(webKey) ?? null
}

export function writeRecentsStorage({ webKey }: RecentsStorageKeys, value: string): void | Promise<void> {
  storage()?.setItem(webKey, value)
}
