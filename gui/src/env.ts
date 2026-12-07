import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { constants } from 'node:os'
import { readFileSync, writeFileSync, existsSync } from 'node:fs'

const explicitMode = process.env.TAKEOUT_ENV_MODE
const requestedMode = explicitMode || process.env.NODE_ENV || 'development'
const mode = requestedMode === 'test' ? 'development' : requestedMode
if (mode !== 'development' && mode !== 'production') {
  throw new Error(`invalid NODE_ENV: ${requestedMode}`)
}

const values: Record<string, string> = { NODE_ENV: mode }
for (const key of ['CLOUDFLARE_ACCOUNT_ID', 'CLOUDFLARE_API_TOKEN']) {
  const value = process.env[key] || ''
  if (!value && mode === 'production') {
    if (!process.env.ALLOW_MISSING_ENV) throw new Error(`expected env var ${key} to be set in production`)
    console.warn(` - expected env ${key} not set`)
  }
  values[key] = value
  if (!process.env.VITE_ENVIRONMENT && process.env[key] === undefined) process.env[key] = value
}
if (!process.env.VITE_ENVIRONMENT) process.env.NODE_ENV ??= mode

if (import.meta.main) {
  delete process.env.RUN
  if (!process.env.VITE_ENVIRONMENT && !process.env.PORT_OFFSET && mode === 'development') {
    const entries = Object.entries(values).map(([key, value]) => {
      const quoted = /^[# \t]|[ \t]$|\n/.test(value)
      return `${key}=${quoted ? `"${value}"` : value}`
    })
    const content = `# managed by src/env.ts!\n${entries.join('\n')}`
    if (!existsSync('.env.development') || readFileSync('.env.development', 'utf8') !== content) {
      writeFileSync('.env.development', content)
    }
  }
  const separator = process.argv.indexOf('--')
  const command = process.argv.slice(separator >= 0 ? separator + 1 : 2)
  if (command.length) {
    const child = spawn(command[0]!, command.slice(1), { env: process.env, stdio: 'inherit' })
    const [code, signal] = await once(child, 'exit') as [number | null, NodeJS.Signals | null]
    process.exitCode = code ?? 128 + constants.signals[signal!]
  }
}
