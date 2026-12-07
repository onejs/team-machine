export type SessionCacheStorage = {
  readSync?: () => string | null
  readAsync?: () => Promise<string | null>
  write: (raw: string) => void | Promise<void>
  remove: () => Promise<void>
}
