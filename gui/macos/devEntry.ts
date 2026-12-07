import { mkdir } from 'node:fs/promises'
import { resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import config from './v3.config'

const [framework, cacheDir] = process.argv.slice(2)
await mkdir(cacheDir, { recursive: true })
const { generateMacOSApp } = await import(
  pathToFileURL(resolve(framework, 'packages/one-v3/src/build/iosApp.ts')).href
)
const { entry, routerRoot, options } = await generateMacOSApp(config.projectRoot, cacheDir, 'app', config.reactNative)
console.log(JSON.stringify({ entry, routerRoot, alias: options.alias }))
