import { existsSync } from 'node:fs'
import { dirname, join } from 'node:path'

const projectRoot = join(import.meta.dirname, '..')

export default {
  reactNative: false,
  projectRoot,
  plugins: [
    {
      name: 'team-machine:desktop',
      resolve(source: string, importer: string, { platform }: { platform: string }) {
        if (!importer.startsWith(projectRoot + '/') || importer.includes('/node_modules/')) return
        if (source === 'tm-local-token') return { kind: 'file', path: join(import.meta.dirname, 'launchConnection.ts') }
        const base = source.startsWith('~/')
          ? join(projectRoot, source.slice(2))
          : source.startsWith('.')
            ? join(dirname(importer), source)
            : undefined
        if (!base) return
        for (const suffix of [`.${platform}.tsx`, `.${platform}.ts`, '.tsx', '.ts', '/index.tsx', '/index.ts']) {
          const path = base + suffix
          if (existsSync(path)) return { kind: 'file', path }
        }
      },
    },
  ],
}
