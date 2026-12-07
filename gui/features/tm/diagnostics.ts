declare const __DEV__: boolean | undefined

import { recordToDeviceLog } from './deviceLog'

const MAX_DIAGNOSTIC_EVENTS = 160
const MAX_CONSOLE_ARG = 1200
const MAX_REDACTION_DEPTH = 7
const SECRET_KEY_RE = /(authorization|password|secret|token|pin|access[_-]?token|agentbus[_-]?pin)/i
const ZERO_DEV_OVERLAY_SUPPRESSED_ERRORS = [
  'clientnotfound',
  'client state not found',
  'zero was explicitly closed by calling zero.close()',
]

declare global {
  var __teamMachineDiagnosticsConsoleInstalled: boolean | undefined
}

export type DiagnosticEvent = {
  tsMs: number
  name: string
  details?: unknown
}

export type ZeroDiagnostics = {
  server: string
  disabled: boolean
  authMode: 'none' | 'token' | 'pin'
  authPresent: boolean
  schemaGate?: {
    status: string
    clientFingerprint: string
    serverFingerprint?: string
    reason?: string
  }
}

export type TeamMachineDiagnosticsSnapshot = {
  connection: {
    status: string
    url: string
    token: string
    pin: string
    error?: string
  }
  zero?: ZeroDiagnostics
  store?: Record<string, unknown>
  selectedSession?: Record<string, unknown>
  runtime?: Record<string, unknown>
  perf?: Record<string, unknown>
  events: DiagnosticEvent[]
}

const events: DiagnosticEvent[] = []
let zeroDiagnostics: ZeroDiagnostics | undefined

// records the event after `ms`, with how the main thread paced frames meanwhile.
export function recordPacedDiagnosticEvent(name: string, ms: number, details: () => Record<string, unknown> | Promise<Record<string, unknown>>) {
  const start = performance.now()
  let last = start
  let frames = 0
  let longest = 0
  const step = (now: number) => {
    frames += 1
    longest = Math.max(longest, now - last)
    last = now
    if (now - start < ms) return void requestAnimationFrame(step)
    void Promise.resolve(details()).then((values) =>
      recordDiagnosticEvent(name, { ...values, frames, longestFrameMs: Math.round(longest) })
    )
  }
  requestAnimationFrame(step)
}

export function recordDiagnosticEvent(name: string, details?: unknown) {
  const event: DiagnosticEvent = {
    tsMs: Date.now(),
    name,
    details: details === undefined ? undefined : redactDiagnosticValue(details),
  }
  events.push(event)
  if (events.length > MAX_DIAGNOSTIC_EVENTS) {
    events.splice(0, events.length - MAX_DIAGNOSTIC_EVENTS)
  }
  // mirror to the durable on-device log (native only; a no-op on web/desktop) so a
  // failure survives an app kill and ships home on the next connect. `details` is
  // already redacted above, so nothing secret reaches disk.
  recordToDeviceLog(event)
}

export function installConsoleDiagnostics() {
  if (globalThis.__teamMachineDiagnosticsConsoleInstalled) return
  globalThis.__teamMachineDiagnosticsConsoleInstalled = true
  const originalError = console.error
  console.error = (...args: unknown[]) => {
    const formattedArgs = args.map(formatConsoleArg)
    recordDiagnosticEvent('console.error', {
      args: formattedArgs,
    })
    if (isNativeDev() && shouldSuppressNativeDevConsoleError(formattedArgs)) return
    originalError(...args)
  }

  const errorUtils = (globalThis as typeof globalThis & {
    ErrorUtils?: {
      getGlobalHandler?: () => (error: unknown, isFatal?: boolean) => void
      setGlobalHandler?: (handler: (error: unknown, isFatal?: boolean) => void) => void
    }
  }).ErrorUtils
  const previousHandler = errorUtils?.getGlobalHandler?.()
  if (errorUtils?.setGlobalHandler) {
    errorUtils.setGlobalHandler((error, isFatal) => {
      recordDiagnosticEvent('js.global_error', {
        isFatal,
        error: formatConsoleArg(error),
      })
      previousHandler?.(error, isFatal)
    })
  }
}

export function getDiagnosticEvents(): DiagnosticEvent[] {
  return events.map((event) => ({ ...event }))
}

export function shouldSuppressNativeDevConsoleError(args: readonly unknown[]): boolean {
  const text = args.map(consoleArgSearchText).join(' ').toLowerCase()
  if (!text) return false
  if (text.includes('got unexpected socket close event')) {
    return text.includes('clientid=') || text.includes('wsid=')
  }
  return ZERO_DEV_OVERLAY_SUPPRESSED_ERRORS.some((pattern) => text.includes(pattern))
}

export function setZeroDiagnostics(next: ZeroDiagnostics) {
  const previous = zeroDiagnostics
  zeroDiagnostics = next
  if (
    !previous ||
    previous.server !== next.server ||
    previous.disabled !== next.disabled ||
    previous.authMode !== next.authMode ||
    previous.authPresent !== next.authPresent ||
    previous.schemaGate?.status !== next.schemaGate?.status ||
    previous.schemaGate?.clientFingerprint !== next.schemaGate?.clientFingerprint ||
    previous.schemaGate?.serverFingerprint !== next.schemaGate?.serverFingerprint ||
    previous.schemaGate?.reason !== next.schemaGate?.reason
  ) {
    recordDiagnosticEvent('zero.target', next)
  }
}

export function getZeroDiagnostics() {
  return zeroDiagnostics
}

export function secretPresence(value: string | undefined): string {
  return value ? `present(len=${value.length})` : 'missing'
}

export function redactUrl(value: string): string {
  if (!value) return value
  try {
    const url = new URL(value)
    for (const key of [...url.searchParams.keys()]) {
      url.searchParams.set(key, SECRET_KEY_RE.test(key) ? '[redacted]' : '[value]')
    }
    if (url.username) url.username = '[redacted]'
    if (url.password) url.password = '[redacted]'
    return url.toString()
  } catch {
    return value.replace(
      /([?&](?:access_token|agentbus_pin|token|pin)=)[^&\s]+/gi,
      '$1[redacted]'
    )
  }
}

export function redactDiagnosticValue(value: unknown, key = '', depth = 0): unknown {
  if (value == null) return value
  if (SECRET_KEY_RE.test(key)) {
    return typeof value === 'string' ? secretPresence(value) : '[redacted]'
  }
  if (typeof value === 'string') {
    return /^https?:\/\//i.test(value) || /[?&](?:access_token|agentbus_pin|token|pin)=/i.test(value)
      ? redactUrl(value)
      : value
  }
  if (typeof value !== 'object') return value
  if (depth >= MAX_REDACTION_DEPTH) return '[truncated]'
  if (Array.isArray(value)) {
    const items = key === 'events' ? value : value.slice(-40)
    return items.map((item) => redactDiagnosticValue(item, key, depth + 1))
  }
  const out: Record<string, unknown> = {}
  for (const [childKey, childValue] of Object.entries(value as Record<string, unknown>)) {
    out[childKey] = redactDiagnosticValue(childValue, childKey, depth + 1)
  }
  return out
}

export function formatDiagnosticsReport(snapshot: TeamMachineDiagnosticsSnapshot): string {
  const payload = redactDiagnosticValue({
    generatedAt: new Date().toISOString(),
    ...snapshot,
  })
  return `Team Machine mobile diagnostics\n\n${JSON.stringify(payload, null, 2)}`
}

function formatConsoleArg(value: unknown): unknown {
  if (value instanceof Error) {
    return trimLongText(value.stack || value.message)
  }
  if (typeof value === 'string') return trimLongText(value)
  try {
    return redactDiagnosticValue(JSON.parse(JSON.stringify(value)))
  } catch {
    return trimLongText(String(value))
  }
}

function trimLongText(value: string) {
  return value.length > MAX_CONSOLE_ARG ? `${value.slice(0, MAX_CONSOLE_ARG)}...` : value
}

function consoleArgSearchText(value: unknown): string {
  if (value instanceof Error) return value.stack || value.message
  if (typeof value === 'string') return value
  try {
    return JSON.stringify(value)
  } catch {
    return String(value)
  }
}

function isNativeDev() {
  return typeof __DEV__ !== 'undefined' && __DEV__
}
