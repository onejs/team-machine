// Resolves the production Worker route pattern for cloud:deploy.
//
// The shipped server/wrangler.cloud.toml carries a documentation placeholder
// pattern, never the production route: owner routing lives in configuration,
// so the deploy command resolves the real pattern here and substitutes it
// into a generated config. Refuses loudly when nothing usable is configured —
// a placeholder must never reach Wrangler (no zone exists for it, so the
// upload succeeds and the publication outcome stays unconfirmed).
import { existsSync, readFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'

export const PLACEHOLDER_ROUTE_PATTERN = 'cloud.tunnel-alpha.example.invalid'

const HOSTNAME_PATTERN = /^[A-Za-z0-9.-]+\.[A-Za-z]{2,}$/

export function isDeployableRoutePattern(pattern: string): boolean {
  return (
    pattern.length > 0 &&
    pattern.length <= 253 &&
    !pattern.includes('://') &&
    !pattern.includes('/') &&
    !pattern.includes(':') &&
    !pattern.includes(' ') &&
    !pattern.toLowerCase().includes('example.invalid') &&
    HOSTNAME_PATTERN.test(pattern)
  )
}

function hostnameOfOrigin(value: string, label: string): string {
  // Origins carry a network path (host/net-id); the route needs only the host.
  let url: URL
  try {
    url = new URL(value)
  } catch {
    throw new Error(`${label} must be an HTTPS origin`)
  }
  if (url.protocol !== 'https:' || !url.hostname || url.username || url.password) {
    throw new Error(`${label} must be an HTTPS origin`)
  }
  return url.hostname
}

function hostnameOfRouteOrigin(value: string): string {
  return hostnameOfOrigin(value, 'Worker route origin')
}

export function resolveWorkerRoutePattern(
  env: Record<string, string | undefined>,
  readConfigFile: (path: string) => string | null,
): string {
  const explicit = (env.TM_CLOUD_WORKER_ROUTE ?? '').trim()
  if (explicit) {
    if (!isDeployableRoutePattern(explicit)) {
      throw new Error('TM_CLOUD_WORKER_ROUTE must be a bare deployable hostname, not a URL or placeholder')
    }
    return explicit
  }
  const originEnv = (env.TM_CLOUD_WORKER_ORIGIN ?? '').trim()
  if (originEnv) return hostnameOfRouteOrigin(originEnv)
  const home = env.HOME || homedir()
  for (const candidate of [
    env.TM_CLOUD_CONFIG,
    join(home, '.team-machine/cloud-writer.json'),
    join(home, '.team-machine/cloud-writer.disabled.json'),
    join(home, '.team-machine/cloud-bootstrap/agentbus-cloud-beta.json'),
  ]) {
    if (!candidate) continue
    let parsed: { origin?: unknown; workerOrigin?: unknown }
    try {
      const text = readConfigFile(candidate)
      if (text == null) continue
      parsed = JSON.parse(text)
    } catch {
      continue
    }
    const origin = parsed.origin ?? parsed.workerOrigin
    if (typeof origin !== 'string' || !origin.trim()) continue
    try {
      return hostnameOfRouteOrigin(origin)
    } catch {
      continue
    }
  }
  throw new Error(
    'no Worker route configured: set TM_CLOUD_WORKER_ROUTE to the production route pattern',
  )
}

function readFileOrNull(path: string): string | null {
  try {
    if (!existsSync(path)) return null
    return readFileSync(path, 'utf8')
  } catch {
    return null
  }
}

if (import.meta.main) {
  try {
    console.log(resolveWorkerRoutePattern(process.env, readFileOrNull))
  } catch (error) {
    console.error(`worker-route-pattern: ${error instanceof Error ? error.message : error}`)
    process.exit(1)
  }
}
