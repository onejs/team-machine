import { One } from 'one'
import type { SessionCacheStorage } from './sessionCacheStorageTypes'

const file = () => new One.FileSystem.File(One.FileSystem.Paths.cache, 'agentbus-session-cache.json')

export const sessionCacheStorage: SessionCacheStorage = {
  async readAsync(): Promise<string | null> {
    const target = file()
    const info = await One.FileSystem.getInfo(target.uri)
    return info.exists ? await target.text() : null
  },
  write(raw: string): Promise<void> {
    return file().write(raw)
  },
  async remove(): Promise<void> {
    await One.FileSystem.delete(file().uri)
  },
}
