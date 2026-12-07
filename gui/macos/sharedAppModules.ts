import { existsSync } from 'node:fs'
import { dirname, join } from 'node:path'

export const guiRoot = join(import.meta.dirname, '..')

export const nativePersistenceImports = [
  '~/features/tm/localPersistence',
  '~/features/tm/sessionCacheStorage',
  '~/features/tm/zero/kvStore',
  '~/features/tm/zero/recoveryCallbacks',
  '~/features/tm/zero/resetLocalState',
]
const nativePersistenceBases = new Set(
  nativePersistenceImports.map((specifier) => join(guiRoot, specifier.slice(2))),
)
const suffixes = ['.macos.tsx', '.macos.ts', '.tsx', '.ts', '/index.tsx', '/index.ts']

export function resolveSharedMacAppModule(source: string, importer: string | undefined) {
  if (!importer?.startsWith(guiRoot + '/') || importer.includes('/node_modules/')) return
  const base = source.startsWith('~/')
    ? join(guiRoot, source.slice(2))
    : source.startsWith('.')
      ? join(dirname(importer), source)
      : undefined
  if (!base) return
  if (nativePersistenceBases.has(base)) return base + '.native.ts'
  for (const suffix of suffixes) {
    const candidate = base + suffix
    if (existsSync(candidate)) return candidate
  }
}
