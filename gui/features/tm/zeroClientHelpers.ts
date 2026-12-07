import type { LogLevel } from '@rocicorp/logger'
import { getConformanceScenario } from './conformanceScenario'
import { envValue, type TeamMachineEnvKey } from './env'
import { fleetMachineForUrl, normalizeEndpointUrl } from './fleetEndpoints'
import { loadConnectionProfile, type ConnectionProfile } from './connectionProfile'
import { frozenDemo } from './frozenDemo'
import { getBrowserLocation } from './browserLocation'
import { demoFixtureEnabled } from './demoLaunch'

export const ZERO_PERSISTENCE_EPOCH = 'tm-cache-v3'
export const ZERO_CLIENT_STATE_NOT_FOUND_REMINT_REASON = 'client-state-not-found'
export const ZERO_MANUAL_RESET_REASON = 'manual-cache-reset'

export function zeroDaemonStorageKey(
  baseUrl: string,
  profile: ConnectionProfile | null = loadConnectionProfile(),
) {
  const machineId = fleetMachineForUrl(profile?.fleetEndpoints, baseUrl)?.machine_id
  return `${ZERO_PERSISTENCE_EPOCH}:daemon:${machineId ?? normalizeEndpointUrl(baseUrl)}`
}

type ZeroConsoleMethod = 'debug' | 'info' | 'warn' | 'error'

function formatZeroLogArg(arg: unknown) {
  if (typeof arg === 'string') return arg
  if (arg instanceof Error) return arg.message
  try {
    return JSON.stringify(arg)
  } catch {
    return String(arg)
  }
}

function isExpectedZeroSocketCloseLog(args: unknown[]) {
  const message = args.map(formatZeroLogArg).join(' ')
  return (
    message.includes('Got unexpected socket close event') &&
    /"?code"?\s*[:=]\s*1005/.test(message) &&
    /"?wasClean"?\s*[:=]\s*false/.test(message)
  )
}

function isExpectedZeroCloseMutationLog(args: unknown[]) {
  const message = args.map(formatZeroLogArg).join(' ').toLowerCase()
  return (
    message.includes('mutator') &&
    message.includes('error on server') &&
    message.includes('zero was explicitly closed')
  )
}

function isExpectedBenignZeroLog(args: unknown[]) {
  return isExpectedZeroSocketCloseLog(args) || isExpectedZeroCloseMutationLog(args)
}

export function zeroConsoleMethodForLog(level: LogLevel, args: unknown[]): ZeroConsoleMethod {
  if (level === 'error' && isExpectedBenignZeroLog(args)) return 'info'
  return level === 'debug' ? 'debug' : level
}

export type ZeroReMintHandler = (reason: string) => Promise<boolean> | boolean

const zeroReMintHandlers = new Set<ZeroReMintHandler>()

export function registerZeroReMintHandler(handler: ZeroReMintHandler | undefined): () => void {
  if (!handler) {
    zeroReMintHandlers.clear()
    return () => {}
  }
  zeroReMintHandlers.add(handler)
  return () => {
    zeroReMintHandlers.delete(handler)
  }
}

export async function requestZeroClientReMint(reason: string): Promise<boolean> {
  const results = await Promise.all(
    [...zeroReMintHandlers].map((handler) => Promise.resolve(handler(reason))),
  )
  return results.some(Boolean)
}

export type ZeroReconnectHandler = () => void

const zeroReconnectHandlers = new Set<ZeroReconnectHandler>()

export function registerZeroReconnectHandler(handler: ZeroReconnectHandler | undefined): () => void {
  if (!handler) {
    zeroReconnectHandlers.clear()
    return () => {}
  }
  zeroReconnectHandlers.add(handler)
  return () => {
    zeroReconnectHandlers.delete(handler)
  }
}

export function requestZeroReconnect(): boolean {
  if (zeroReconnectHandlers.size === 0) return false
  for (const handler of [...zeroReconnectHandlers]) handler()
  return true
}

function replicaResetErrorText(body: unknown): string {
  if (typeof body === 'string') return body
  if (!body || typeof body !== 'object') return ''
  const record = body as Record<string, unknown>
  const parts: string[] = []
  for (const field of ['error', 'kind', 'message', 'code']) {
    if (typeof record[field] === 'string') parts.push(record[field] as string)
  }
  const nested = record.errorBody
  if (nested && typeof nested === 'object') {
    const nestedRecord = nested as Record<string, unknown>
    for (const field of ['error', 'kind', 'message', 'code']) {
      if (typeof nestedRecord[field] === 'string') parts.push(nestedRecord[field] as string)
    }
  }
  return parts.join(' ')
}

export function isNativeReplicaResetResponse(status: number, body: unknown): boolean {
  if (status !== 409 && status !== 410) return false
  const text = replicaResetErrorText(body).toLowerCase()
  if (!text) return false
  return (
    /future cookie \d+ is ahead of (?:watermark|server cookie) \d+/.test(text) ||
    text.includes('clientstatenotfound') ||
    text.includes('client state not found') ||
    text.includes('clientnotfound') ||
    text.includes('client not found') ||
    text.includes('unknown client')
  )
}

type ZeroClientReMintRequester = (reason: string) => Promise<boolean> | boolean

export function createZeroClientStateNotFoundHandler(
  requestReMint: ZeroClientReMintRequester = requestZeroClientReMint,
): () => void {
  return () => {
    void requestReMint(ZERO_CLIENT_STATE_NOT_FOUND_REMINT_REASON)
  }
}

export function zeroServerUrl(baseUrl: string): string {
  if (typeof process !== 'undefined' && process.env?.TM_ZERO_URL) {
    return process.env.TM_ZERO_URL
  }
  const base = baseUrl.replace(/\/+$/, '')
  if (!base) return ''
  return `${base}/zero`
}

export function isTunnelUrl(baseUrl: string) {
  return /^https:\/\//i.test(baseUrl.trim())
}

function envFlagEnabled(primary: TeamMachineEnvKey, fallback: TeamMachineEnvKey): boolean {
  const flag = (envValue(primary) || envValue(fallback) || '').toString().toLowerCase()
  return flag === '1' || flag === 'true'
}

export function fixtureRowsEnabled(): boolean {
  if (frozenDemo || demoFixtureEnabled() || getConformanceScenario()) return true
  const query = getBrowserLocation()?.search
  if (query) {
    const params = new URLSearchParams(query)
    if (params.get('fixture') === '1' || params.get('mock') === '1') return true
  }
  return (
    envFlagEnabled('VITE_TM_FIXTURE_ONLY', 'TM_FIXTURE_ONLY') ||
    envFlagEnabled('VITE_TM_FIXTURE_ROWS', 'TM_FIXTURE_ROWS')
  )
}

export function zeroAuthTokenForConnection(config: {
  baseUrl: string
  token?: string
  pin?: string
}) {
  if (config.pin && (!config.token || isTunnelUrl(config.baseUrl))) return config.pin
  return config.token
}
