import type { ComponentProps } from 'react'
import type { Context, LogLevel, LogSink } from '@rocicorp/logger'
import { app } from 'limesync:app'
import { addContextToQuery, asQueryInternals } from 'limesync/zero/bindings'
import {
  classifyZeroRecoveryLog,
  DataProvider,
  onMutationError,
  run,
} from 'limesync/data'
import { pullHttpPullTransports } from 'limesync/client'
import {
  memo,
  useCallback,
  useEffect,
  useInsertionEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react'
import { useLatestRef, useStableCallback } from '~/interface/tm/useStableCallback'

import {
  TeamMachineClient,
  hydrateTeamMachineConfig,
  isTeamMachineConfigHydrated,
  subscribeTeamMachineConfig,
} from './api'
import {
  cloudZeroOriginConfigured,
  prepareCloudZeroConnection,
  reportCloudZeroMounted,
  subscribeCloudZeroResolver,
  type CloudZeroConnection,
} from './cloud/cloudZeroTarget'
import {
  cloudConnectionMode,
  reportCloudSyncState,
  type CloudSyncState,
} from './cloud/cloudConnectionRuntime'
import { useConformanceScenario } from './conformanceScenarioContext'
import { loadConnectionProfile, profileDeviceID } from './connectionProfile'
import { fleetLoops } from './data/fleetLoop/queries'
import { machines, machineStorage } from './data/machine/queries'
import { messagesBySession } from './data/message/queries'
import { projects } from './data/project/queries'
import { mobileParkedSessionRoster, mobileRecentExitedSessionRoster, mobileSessionRoster } from './data/session/queries'
import { hotTaskAssignments, taskAssignmentsByStatuses, tasksByStatuses } from './data/task/queries'
import { worktrees } from './data/worktree/queries'
import { registerZqlBuilder } from './data/queryBuilder'
import { initZqlBuilder } from './data/queryBuilderInit'
import { recordDiagnosticEvent, setZeroDiagnostics } from './diagnostics'
import { frozenDemo } from './frozenDemo'
import { launchSplashSignal, onMacSplashHidden, readLastMacChatId, setStartupDefaultChatId } from './macLaunchState'
import { messageWindowQueryLimit } from '../session/selectedMessageWindowModel'
import { isTerminalOnly } from './sessionView'
import type { SessionRow } from './zeroSchema'
import { MESSAGE_PAGE } from './storeConfig'
import { nowMs } from './now'
import { IS_MACOS } from './platform'
import { DEMO_FIXTURE } from './storeConfig'
import {
  getQuery,
  preload,
  zero,
  zeroEvents,
} from './zero/core'
import { daemonZeroTransport } from './zero/daemonZeroTransport'
import { liveQueryView, type LiveQueryView, type ZeroMaterializer } from './zero/liveQueryView'
import { observeMutation } from './zero/observeMutation'
import { createKVStore } from '~/features/tm/zero/kvStore'
import {
  completeZeroLocalReset,
  deleteZeroLocalState,
  reloadZeroAppLastResort,
  zeroRecoveryCallbacks,
} from '~/features/tm/zero/recoveryCallbacks'
import {
  acquireNativeZero,
  kickNativeZeroRetry,
  nativeZeroEnabled,
  rotateActiveNativeZeroEpochs,
  useNativeZero,
} from './zero/useNativeZero'
import {
  createZeroClientStateNotFoundHandler,
  fixtureRowsEnabled,
  registerZeroReconnectHandler,
  registerZeroReMintHandler,
  requestZeroReconnect,
  ZERO_MANUAL_RESET_REASON,
  ZERO_PERSISTENCE_EPOCH,
  zeroAuthTokenForConnection,
  zeroConsoleMethodForLog,
  zeroDaemonStorageKey,
  zeroServerUrl,
} from './zeroClientHelpers'
import { setZeroClientDisabled } from './zeroClientGate'
import {
  shouldRemintAfterBackground,
  subscribeForegroundRemint,
  ZERO_FOREGROUND_REMINT_STALE_MS,
} from './zeroForegroundRemint'
import { teamMachineZeroSchemaFingerprint } from './zeroSchemaFingerprint'
import {
  incompatibleZeroSchemaGate,
  promoteZeroSchemaGateOnConnect,
  zeroSchemaGateForHealth,
  type ZeroSchemaGate,
} from './zeroSchemaGate'

registerZqlBuilder(initZqlBuilder())

export {
  daemonZeroTransport,
  getQuery,
  observeMutation,
  onMutationError,
  preload,
  pullHttpPullTransports,
  run,
  zero,
  zeroEvents,
}

export type LiveZeroRuntime = {
  readonly getView: (
    fn: unknown,
    paramsOrOptions?: unknown,
    optionsArg?: unknown,
  ) => { view: LiveQueryView; ttl: unknown; keepWarm: boolean } | undefined
}

export type LiveConnectionState = {
  readonly name: string
  readonly reason?: unknown
}

const ZERO_REMINT_GUARD_MS = 12_000
const MAX_REMINT_ATTEMPTS = 5
const REMINT_ATTEMPT_RESET_MS = 60_000
const MAX_NEEDS_AUTH_RETRIES = 8
const NEEDS_AUTH_RETRY_MIN_MS = 3_000
const NEEDS_AUTH_RETRY_MAX_MS = 30_000

// one app-lifetime coordinator owns close/delete/rotate for the shared Lime
// client so multi-window hosts (Main, Settings, pop-out chat) rotate in
// lockstep and manual Clear Local Cache awaits completion.
let sharedReMintGeneration = 0
const sharedReMintGenerationListeners = new Set<() => void>()
let activeReMintPromise: Promise<boolean> | undefined
let sharedLastReMintMs = 0
let sharedReMintAttempts = 0
let mountedZeroHostCount = 0

function subscribeSharedReMintGeneration(listener: () => void): () => void {
  sharedReMintGenerationListeners.add(listener)
  return () => {
    sharedReMintGenerationListeners.delete(listener)
  }
}

function getSharedReMintGeneration(): number {
  return sharedReMintGeneration
}

function publishSharedReMintGeneration(): void {
  sharedReMintGeneration += 1
  for (const listener of [...sharedReMintGenerationListeners]) listener()
}

function triggerSharedZeroReMint(reason = 'client-state-not-found'): Promise<boolean> {
  if (frozenDemo) return Promise.resolve(false)
  if (activeReMintPromise) return activeReMintPromise
  const manual = reason === ZERO_MANUAL_RESET_REASON
  const now = nowMs()
  const sinceLast = now - sharedLastReMintMs
  if (!manual && sinceLast < ZERO_REMINT_GUARD_MS) {
    recordDiagnosticEvent('zero.remint.suppressed', {
      reason,
      cause: 'guard',
      guardMs: ZERO_REMINT_GUARD_MS,
    })
    return Promise.resolve(false)
  }
  if (manual || sinceLast > REMINT_ATTEMPT_RESET_MS) sharedReMintAttempts = 0
  if (sharedReMintAttempts >= MAX_REMINT_ATTEMPTS) {
    recordDiagnosticEvent('zero.remint.suppressed', {
      reason,
      cause: 'max-attempts',
      attempts: sharedReMintAttempts,
    })
    return Promise.resolve(false)
  }
  sharedLastReMintMs = now
  sharedReMintAttempts += 1
  recordDiagnosticEvent('zero.remint.requested', {
    reason,
    attempt: sharedReMintAttempts,
  })
  const operation: Promise<boolean> = (async () => {
    try {
      if (nativeZeroEnabled && !manual) {
        rotateActiveNativeZeroEpochs()
      } else {
        await deleteZeroLocalState()
        if (nativeZeroEnabled) rotateActiveNativeZeroEpochs(true)
      }
      publishSharedReMintGeneration()
      return true
    } catch (err) {
      if (manual) throw err
      console.error('[team-machine] zero re-mint: local-state drop failed; reloading', err)
      reloadZeroAppLastResort()
      return false
    } finally {
      activeReMintPromise = undefined
    }
  })()
  activeReMintPromise = operation
  return operation
}

export async function waitForZeroReady(timeoutMs = 6_000): Promise<void> {
  try {
    if (!zero.closed) return
  } catch {
    // zero instance is mid-transition or not mounted yet — wait for publish below
  }
  kickNativeZeroRetry()
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), timeoutMs)
  try {
    while (!controller.signal.aborted) {
      const instance = await app.client.waitForZero({ signal: controller.signal })
      if (!instance.closed) return
      await new Promise((resolve) => setTimeout(resolve, 25))
    }
    throw new Error('Sync is reconnecting — try sending again in a moment.')
  } catch {
    throw new Error('Sync is reconnecting — try sending again in a moment.')
  } finally {
    clearTimeout(timer)
  }
}
const ZERO_SCHEMA_HEALTH_TIMEOUT_MS = 4_000
const ZERO_SCHEMA_RECOVERY_POLL_MS = 30_000
const MAX_ZERO_REASON_LENGTH = 500
const DEFAULT_TTL = 'none'

const ProvideZeroCore = DataProvider<typeof app.schema, typeof app.models>

// these cross-session snapshots can wait for the gesture;
// the transcript and its on-demand pages still publish immediately.
const deferDuringScroll = new Set<unknown>([
  fleetLoops,
  hotTaskAssignments,
  machines,
  machineStorage,
  mobileParkedSessionRoster,
  mobileRecentExitedSessionRoster,
  mobileSessionRoster,
  projects,
  taskAssignmentsByStatuses,
  tasksByStatuses,
  worktrees,
])

function parseUseQueryArgs(paramsOrOptions: unknown, optionsArg: unknown) {
  const hasParams =
    optionsArg !== undefined ||
    (paramsOrOptions !== null &&
      typeof paramsOrOptions === 'object' &&
      !('enabled' in paramsOrOptions) &&
      !('ttl' in paramsOrOptions))
  return {
    params: hasParams ? paramsOrOptions : undefined,
    options: hasParams ? optionsArg : paramsOrOptions,
  }
}

type ResolvedQueryMeta = {
  context: unknown
  key: string
  query: unknown
  singular: boolean
}

function fastParamCacheKey(params: unknown): string | undefined {
  if (params === null || typeof params !== 'object' || Array.isArray(params)) return undefined
  const record = params as Record<string, unknown>
  for (const prop in record) {
    if (!Object.prototype.hasOwnProperty.call(record, prop)) continue
    const val = record[prop]
    if (val === null || typeof val === 'string' || typeof val === 'boolean') continue
    if (typeof val === 'number' && Number.isFinite(val) && !Object.is(val, -0)) continue
    return undefined
  }
  return JSON.stringify(record)
}

function buildResolvedQueryMeta(
  fn: unknown,
  params: unknown,
  context: unknown,
): ResolvedQueryMeta {
  const request = params === undefined ? getQuery(fn as never) : getQuery(fn as never, params as never)
  const query = addContextToQuery(request as never, context as never)
  const internals = asQueryInternals(query)
  return {
    context,
    key: `${internals.hash()}:${JSON.stringify(internals.format)}`,
    query,
    singular: !!internals.format.singular,
  }
}

function createLiveRuntime(zeroInstance: ZeroMaterializer): LiveZeroRuntime {
  const noArgCache = new Map<unknown, ResolvedQueryMeta>()
  const paramCache = new Map<unknown, Map<string, ResolvedQueryMeta>>()
  const resolveMeta = (fn: unknown, params: unknown): ResolvedQueryMeta => {
    const context = zeroInstance.context
    if (params === undefined) {
      const hit = noArgCache.get(fn)
      if (hit && hit.context === context) return hit
      const meta = buildResolvedQueryMeta(fn, undefined, context)
      noArgCache.set(fn, meta)
      return meta
    }
    const pKey = fastParamCacheKey(params)
    if (pKey !== undefined) {
      let byParam = paramCache.get(fn)
      const hit = byParam?.get(pKey)
      if (hit && hit.context === context) return hit
      const meta = buildResolvedQueryMeta(fn, params, context)
      if (!byParam) {
        byParam = new Map()
        paramCache.set(fn, byParam)
      } else if (byParam.size >= 256) {
        byParam.clear()
      }
      byParam.set(pKey, meta)
      return meta
    }
    return buildResolvedQueryMeta(fn, params, context)
  }
  return {
    getView(fn, paramsOrOptions, optionsArg) {
      if (zeroInstance.closed) return undefined
      const { params, options } = parseUseQueryArgs(paramsOrOptions, optionsArg)
      let enabled = true
      let ttl: unknown = DEFAULT_TTL
      if (typeof options === 'boolean') {
        enabled = options
      } else if (options && typeof options === 'object') {
        const record = options as { enabled?: boolean; ttl?: unknown }
        if (record.enabled !== undefined) enabled = record.enabled
        if (record.ttl !== undefined) ttl = record.ttl
      }
      if (!enabled) return undefined
      const meta = resolveMeta(fn, params)
      return {
        view: liveQueryView(
          zeroInstance,
          meta.key,
          meta.query,
          meta.singular,
          deferDuringScroll.has(fn),
        ),
        ttl,
        keepWarm: process.env.ONE_PLATFORM === 'ios' && fn === messagesBySession,
      }
    },
  }
}

function logZeroMessage(level: LogLevel, context: Context | undefined, ...args: unknown[]) {
  const prefix = context
    ? Object.entries(context)
        .map(([key, value]) => (value === undefined ? key : `${key}=${value}`))
        .join(' ')
    : ''
  const method = zeroConsoleMethodForLog(level, args)
  console[method](...(prefix ? [prefix] : []), ...args)
}

function zeroReasonText(reason: unknown): string | undefined {
  if (!reason) return undefined
  const text = typeof reason === 'string' ? reason : JSON.stringify(reason)
  return text.length > MAX_ZERO_REASON_LENGTH ? `${text.slice(0, MAX_ZERO_REASON_LENGTH)}...` : text
}

type ZeroTarget = {
  baseUrl: string
  server: string
  auth: string | undefined
  authMode: 'none' | 'token' | 'pin'
  daemonStorageKey: string
  deviceID?: string
  enrolledCloudCacheScope?: string
}

type ZeroInstance = Awaited<ReturnType<typeof app.client.waitForZero>>
type StartupRoster = {
  readonly instance: ZeroInstance
  readonly runtime: LiveZeroRuntime
}
let startupRoster: {
  target: ZeroTarget
  ready: Promise<StartupRoster | undefined>
  instance?: ZeroInstance
  value?: StartupRoster
} | undefined

async function readCachedRoster(
  instance: ZeroInstance,
  runtime: LiveZeroRuntime,
  stops: (() => void)[],
  queries: readonly [unknown, unknown],
  onRows?: () => void,
) {
  await Promise.all(queries.map(async (query) => {
    const entry = runtime.getView(query)
    if (!entry) return
    const onChange = () => {
      if (!onRows) return
      const rows = entry.view.getSnapshot()[0]
      if (Array.isArray(rows) && rows.length > 0) onRows()
    }
    stops.push(entry.view.subscribe(onChange, entry.ttl))
    entry.view.seedCachedRows(await instance.run(getQuery(query as never), { type: 'unknown' }))
    onChange()
  }))
}

async function waitForMacRoster(
  instance: ZeroInstance,
  runtime: LiveZeroRuntime,
  stops: (() => void)[],
  signal: AbortSignal,
) {
  if (signal.aborted) return
  const { promise, resolve } = Promise.withResolvers<void>()
  const ready = () => resolve()
  signal.addEventListener('abort', ready, { once: true })
  try {
    const read = readCachedRoster(instance, runtime, stops, [mobileSessionRoster, mobileRecentExitedSessionRoster], ready)
    await Promise.race([read.then(() => promise), promise])
  } finally {
    signal.removeEventListener('abort', ready)
  }
}

export function readStartupRuntime() {
  if (!startupRoster?.value || cloudConnectionMode() !== 'daemon' || cloudZeroOriginConfigured()) return null
  const { server, auth, daemonStorageKey } = deriveZeroTarget()
  const { target, value } = startupRoster
  return server === target.server && auth === target.auth &&
    daemonStorageKey === target.daemonStorageKey && !value.instance.closed
    ? value.runtime
    : null
}

async function seedMacChatMessages(
  instance: ZeroInstance,
  runtime: LiveZeroRuntime,
  stops: (() => void)[],
  sessionId: string,
  awaitCache: boolean,
) {
  const params = { session_id: sessionId, limit: messageWindowQueryLimit(MESSAGE_PAGE) }
  const entry = runtime.getView(messagesBySession, params)
  if (!entry) return
  stops.push(entry.view.subscribe(() => {}, entry.ttl))
  if (!awaitCache) return
  const rows = await instance.run(getQuery(messagesBySession, params), { type: 'unknown' })
  entry.view.seedCachedRows(rows)
}

function pickInitialRosterChatId(runtime: LiveZeroRuntime): string | undefined {
  const live = runtime.getView(mobileSessionRoster)?.view.getSnapshot()[0] as
    | readonly { metadata?: SessionRow }[]
    | undefined
  const firstLive =
    live?.find((r) => r.metadata && !isTerminalOnly(r.metadata))?.metadata?.id ??
    live?.[0]?.metadata?.id
  if (firstLive) return firstLive
  const recent = runtime.getView(mobileRecentExitedSessionRoster)?.view.getSnapshot()[0] as
    | readonly { metadata?: SessionRow }[]
    | undefined
  return recent?.[0]?.metadata?.id
}

async function prepareNativeStartupZero(waitForLiveRoster: boolean) {
  await hydrateTeamMachineConfig()
  if (
    !nativeZeroEnabled ||
    cloudConnectionMode() !== 'daemon' ||
    cloudZeroOriginConfigured() ||
    loadConnectionProfile()?.transport === 'cloud' ||
    fixtureRowsEnabled()
  ) return
  const target = deriveZeroTarget()
  const { server, auth, daemonStorageKey: storageKey } = target
  if (!/^https?:\/\//.test(server)) return
  const lease = acquireNativeZero({
    server,
    auth,
    storageKey,
    generation: getSharedReMintGeneration(),
    deferSync: waitForLiveRoster,
  })
  const stops: (() => void)[] = []
  const read = lease.entry.promise.then(async (native) => {
    if (startupRoster !== startup) {
      native.enableSync()
      return undefined
    }
    const instance = native as unknown as ZeroInstance
    startup.instance = instance
    const runtime = createLiveRuntime(instance as unknown as ZeroMaterializer)
    if (waitForLiveRoster) {
      const signal = launchSplashSignal()
      const savedChatId = readLastMacChatId()
      // read local SQLite cache first with sync deferred so a warm launch never
      // stalls initial React mount behind a network pull.
      const chatSeed = savedChatId
        ? seedMacChatMessages(instance, runtime, stops, savedChatId, true).catch(() => {})
        : undefined
      let hasCachedRoster = false
      await readCachedRoster(
        instance,
        runtime,
        stops,
        [mobileSessionRoster, mobileRecentExitedSessionRoster],
        () => { hasCachedRoster = true },
      )
      if (hasCachedRoster) {
        if (chatSeed) await chatSeed
        // resume live network sync right after the first window frame hides the splash.
        onMacSplashHidden(() => {
          requestAnimationFrame(() => native.enableSync())
        })
      } else {
        // cold start (empty SQLite): start network sync immediately and wait for roster rows.
        native.enableSync()
        if (signal && !signal.aborted) {
          await waitForMacRoster(instance, runtime, stops, signal)
        }
        if (chatSeed) {
          await chatSeed
        } else {
          const initialId = pickInitialRosterChatId(runtime)
          if (initialId) {
            setStartupDefaultChatId(initialId)
            void seedMacChatMessages(instance, runtime, stops, initialId, false)
          }
        }
      }
    } else {
      await readCachedRoster(instance, runtime, stops, [mobileSessionRoster, mobileRecentExitedSessionRoster])
    }
    return { instance, runtime }
  })
  const release = () => {
    if (startupRoster !== startup) return
    startupRoster = undefined
    lease.release()
    for (const stop of stops.splice(0)) stop()
  }
  let timer: ReturnType<typeof setTimeout> | undefined
  const expiry = new Promise<undefined>((resolve) => {
    timer = setTimeout(() => {
      release()
      resolve(undefined)
    }, 2_000)
  })
  const ready = Promise.race([read, expiry])
  const startup: NonNullable<typeof startupRoster> = { target, ready }
  startupRoster = startup
  try {
    startup.value = await ready
  } catch (error) {
    clearTimeout(timer)
    release()
    throw error
  }
}

export function prepareIOSZero() {
  return prepareNativeStartupZero(false)
}

export function prepareMacZero() {
  return prepareNativeStartupZero(true)
}

function deriveZeroTarget(): ZeroTarget {
  const client = new TeamMachineClient()
  const auth = zeroAuthTokenForConnection(client)
  const profile = loadConnectionProfile()
  return {
    baseUrl: client.baseUrl,
    server: zeroServerUrl(client.baseUrl),
    auth,
    authMode: !auth ? 'none' : auth === client.pin ? 'pin' : 'token',
    daemonStorageKey: zeroDaemonStorageKey(client.baseUrl, profile),
    deviceID: profileDeviceID(profile),
    enrolledCloudCacheScope: profile?.cloud && profile.cloudEnrollment?.state === 'active'
      ? JSON.stringify([`${ZERO_PERSISTENCE_EPOCH}:cloud:${profile.cloud.networkID}`, profile.cloud.deviceID])
      : undefined,
  }
}

function zeroHealthClientForTarget(target: Omit<ZeroTarget, 'daemonStorageKey'>) {
  return new TeamMachineClient({
    baseUrl: target.baseUrl,
    token: target.authMode === 'token' ? target.auth : undefined,
    pin: target.authMode === 'pin' ? target.auth : undefined,
  })
}

const DISCONNECTED = Object.freeze({ name: 'disconnected' })
const subscribeDisconnected = () => () => {}

function ZeroRuntimeBridge({
  connection,
  effectiveAuth,
  refreshAuth,
  reconnectNative,
  onRuntime,
  onConnectionState,
  onConnected,
  onCloudStateChange,
}: {
  readonly connection: CloudZeroConnection | null
  readonly effectiveAuth: string | undefined
  readonly refreshAuth: () => Promise<string | undefined>
  readonly reconnectNative?: (auth?: string) => Promise<void>
  readonly onRuntime: (runtime: LiveZeroRuntime | null) => void
  readonly onConnectionState: (state: LiveConnectionState) => void
  readonly onConnected?: () => void
  readonly onCloudStateChange?: (state: CloudSyncState) => void
}) {
  const effectiveAuthRef = useLatestRef(effectiveAuth)
  const needsAuthRetryRef = useRef(0)
  const generation = app.client.useDataProviderGeneration()
  const [ready, setReady] = useState<{
    generation: NonNullable<typeof generation>
    instance: ZeroInstance
    runtime: LiveZeroRuntime
  }>()
  const initialized = useRef(false)
  useEffect(() => {
    if (!generation) {
      setReady(undefined)
      return
    }
    const controller = new AbortController()
    const stops: (() => void)[] = []
    const initialize = async () => {
      const instance = await app.client.waitForZero({ signal: controller.signal })
      if (controller.signal.aborted || !generation.isCurrent()) return
      const startup = startupRoster
      const early = !initialized.current && startup?.instance === instance
        ? await startup.ready.catch(() => undefined)
        : undefined
      if (controller.signal.aborted || !generation.isCurrent()) return
      const runtime = early?.instance === instance
        ? early.runtime
        : createLiveRuntime(instance as unknown as ZeroMaterializer)
      const launchSignal = IS_MACOS && !initialized.current && early?.instance !== instance ? launchSplashSignal() : undefined
      if (launchSignal) {
        await waitForMacRoster(instance, runtime, stops, AbortSignal.any([controller.signal, launchSignal]))
          .catch((error) => recordDiagnosticEvent('zero.runtime.error', { error }))
      }
      if (controller.signal.aborted || !generation.isCurrent()) return
      initialized.current = true
      setReady({ generation, instance, runtime })
    }
    void initialize().catch((error) => {
      if (!controller.signal.aborted) recordDiagnosticEvent('zero.runtime.error', { error })
    })
    return () => {
      controller.abort()
      stops.forEach((stop) => stop())
    }
  }, [generation])

  const current = ready?.generation === generation ? ready : undefined
  const zeroInstance = current?.instance
  const connectionStore = zeroInstance?.connection.state
  const readConnection = () => connectionStore?.current ?? DISCONNECTED
  const state = useSyncExternalStore(
    connectionStore?.subscribe ?? subscribeDisconnected,
    readConnection,
    readConnection,
  )
  const lastKeyRef = useRef('')

  useEffect(() => {
    if (!current && !initialized.current) return
    onRuntime(current?.runtime ?? null)
  }, [onRuntime, current])

  useEffect(() => {
    onConnectionState(state)
    if (onCloudStateChange) {
      switch (state.name) {
        case 'connected':
          onCloudStateChange('connected')
          break
        case 'connecting':
          onCloudStateChange('connecting')
          break
        case 'error':
          onCloudStateChange('error')
          break
        default:
          onCloudStateChange('disconnected')
      }
    }
    const reason = 'reason' in state ? zeroReasonText(state.reason) : undefined
    const key = JSON.stringify({ name: state.name, reason })
    if (lastKeyRef.current === key) return
    lastKeyRef.current = key
    recordDiagnosticEvent('zero.connection', {
      state: state.name,
      reason,
    })
    if (state.name === 'connected') {
      sharedReMintAttempts = 0
      needsAuthRetryRef.current = 0
      onConnected?.()
    }
  }, [state, onConnectionState, onConnected, onCloudStateChange])

  // the native adapter retries auth alongside its foreground and wake lifecycle.
  useEffect(() => {
    if (nativeZeroEnabled || state.name !== 'needs-auth' || !zeroInstance || zeroInstance.closed) return
    if (needsAuthRetryRef.current >= MAX_NEEDS_AUTH_RETRIES) return
    let cancelled = false
    const attempt = needsAuthRetryRef.current
    const delayMs = Math.min(NEEDS_AUTH_RETRY_MAX_MS, NEEDS_AUTH_RETRY_MIN_MS * 2 ** attempt)
    const timer = setTimeout(() => {
      if (cancelled || zeroInstance.closed) return
      needsAuthRetryRef.current += 1
      recordDiagnosticEvent('zero.needs_auth.retry', { attempt: needsAuthRetryRef.current })
      void Promise.resolve(refreshAuth())
        .catch(() => undefined)
        .then((latestAuth) => {
          if (cancelled || zeroInstance.closed) return
          const authToUse = latestAuth ?? effectiveAuthRef.current
          return zeroInstance.connection.connect(authToUse ? { auth: authToUse } : undefined)
        })
        .catch(() => {})
    }, delayMs)
    return () => {
      cancelled = true
      clearTimeout(timer)
    }
  }, [effectiveAuthRef, refreshAuth, state.name, zeroInstance])

  useEffect(() => {
    return registerZeroReconnectHandler(() => {
      kickNativeZeroRetry()
      if (!zeroInstance || zeroInstance.closed || !generation?.isCurrent()) return
      needsAuthRetryRef.current = 0
      void Promise.resolve(refreshAuth())
        .catch(() => undefined)
        .then((latestAuth) => {
          if (zeroInstance.closed || !generation.isCurrent()) return
          const authToUse = latestAuth ?? effectiveAuthRef.current
          if (reconnectNative) return reconnectNative(authToUse)
          return zeroInstance.connection.connect(authToUse ? { auth: authToUse } : undefined)
        })
        .catch(() => {})
    })
  }, [effectiveAuthRef, generation, reconnectNative, refreshAuth, zeroInstance])

  const targetRef = useRef<CloudZeroConnection | null>(null)
  const previousInstanceRef = useRef<typeof zeroInstance>(undefined)

  useEffect(() => {
    const previousTarget = targetRef.current
    const previousInstance = previousInstanceRef.current
    const targetChanged =
      previousTarget?.networkID !== connection?.networkID ||
      previousTarget?.origin !== connection?.origin ||
      previousTarget?.deviceID !== connection?.deviceID ||
      previousTarget?.anchorMachineID !== connection?.anchorMachineID
    targetRef.current = connection
    previousInstanceRef.current = zeroInstance
    if (!connection || !zeroInstance) {
      reportCloudZeroMounted(undefined)
      return
    }
    if (zeroInstance === previousInstance && targetChanged) {
      reportCloudZeroMounted(undefined)
    } else {
      reportCloudZeroMounted(connection.networkID, connection)
    }
  }, [connection, zeroInstance])

  return null
}

export const LiveZeroHost = memo(function LiveZeroHost({
  onRuntime,
  onCacheScope,
  onSchemaGate,
  onConnectionState,
}: {
  readonly onRuntime: (runtime: LiveZeroRuntime | null) => void
  readonly onCacheScope: (scope: string | undefined) => void
  readonly onSchemaGate: (gate: ZeroSchemaGate) => void
  readonly onConnectionState: (state: LiveConnectionState) => void
}) {
  const conformanceScenario = useConformanceScenario()
  const kvStore = useMemo(() => {
    completeZeroLocalReset()
    return createKVStore()
  }, [])

  const [{ baseUrl, server, auth, authMode, daemonStorageKey, deviceID, enrolledCloudCacheScope }, setTarget] =
    useState<ZeroTarget>(deriveZeroTarget)
  const [configReady, setConfigReady] = useState(isTeamMachineConfigHydrated)
  const [schemaGate, setSchemaGate] = useState<ZeroSchemaGate>({
    status: 'checking',
    clientFingerprint: teamMachineZeroSchemaFingerprint,
  })
  const schemaGateRef = useRef(schemaGate)
  useInsertionEffect(() => {
    schemaGateRef.current = schemaGate
  }, [schemaGate])
  const commitSchemaGate = useCallback(
    (next: ZeroSchemaGate) => {
      schemaGateRef.current = next
      setSchemaGate(next)
      onSchemaGate(next)
    },
    [onSchemaGate],
  )
  const schemaProbeRef = useRef<(() => void) | undefined>(undefined)
  const schemaRecoveryRef = useRef<
    { readonly exactGate: ZeroSchemaGate; readonly minGeneration: number } | undefined
  >(undefined)

  const [cloudConn, setCloudConn] = useState<CloudZeroConnection | null>(null)
  const [cloudBlocked, setCloudBlocked] = useState(() => cloudConnectionMode() !== 'daemon')

  useEffect(() => {
    if (frozenDemo || DEMO_FIXTURE) return
    let cancelled = false
    const refresh = () => {
      if (cancelled) return
      setTarget((prev) => {
        const next = deriveZeroTarget()
        return prev.baseUrl === next.baseUrl &&
          prev.server === next.server &&
          prev.auth === next.auth &&
          prev.authMode === next.authMode &&
          prev.daemonStorageKey === next.daemonStorageKey && prev.deviceID === next.deviceID &&
          prev.enrolledCloudCacheScope === next.enrolledCloudCacheScope
          ? prev
          : next
      })
    }
    void hydrateTeamMachineConfig().then(() => {
      if (cancelled) return
      refresh()
      setConfigReady(true)
    })
    const unsubscribe = subscribeTeamMachineConfig(refresh)
    return () => {
      cancelled = true
      unsubscribe()
    }
  }, [])

  useEffect(() => {
    if (frozenDemo || DEMO_FIXTURE) return
    let cancelled = false
    let latestRequest = 0
    const resolve = () => {
      const request = ++latestRequest
      void prepareCloudZeroConnection().then((next) => {
        if (cancelled || request !== latestRequest) return
        setCloudBlocked(next === null && cloudConnectionMode() !== 'daemon')
        setCloudConn((prev) =>
          prev?.origin === next?.origin &&
          prev?.auth === next?.auth &&
          prev?.deviceID === next?.deviceID && prev?.networkID === next?.networkID
            ? prev
            : next,
        )
      })
    }
    resolve()
    const unsubscribeConfig = subscribeTeamMachineConfig(resolve)
    const unsubscribeResolver = subscribeCloudZeroResolver(resolve)
    return () => {
      cancelled = true
      unsubscribeConfig()
      unsubscribeResolver()
    }
  }, [])

  const reMintGeneration = useSyncExternalStore(
    subscribeSharedReMintGeneration,
    getSharedReMintGeneration,
    getSharedReMintGeneration,
  )
  const reMintGenerationRef = useLatestRef(reMintGeneration)

  const reMintZeroClient = useStableCallback((reason: string = 'client-state-not-found') => {
    const manual = reason === ZERO_MANUAL_RESET_REASON
    const willRun =
      !frozenDemo &&
      (Boolean(activeReMintPromise) ||
        manual ||
        (nowMs() - sharedLastReMintMs >= ZERO_REMINT_GUARD_MS &&
          sharedReMintAttempts < MAX_REMINT_ATTEMPTS))
    void triggerSharedZeroReMint(reason).catch(() => {})
    return willRun
  })

  useEffect(() => {
    if (frozenDemo) return
    return subscribeForegroundRemint((backgroundedAt) => {
      if (nativeZeroEnabled) {
        kickNativeZeroRetry()
        return
      }
      if (
        /^https?:\/\//.test(server) &&
        shouldRemintAfterBackground(
          backgroundedAt,
          nowMs(),
          ZERO_FOREGROUND_REMINT_STALE_MS,
        )
      ) {
        reMintZeroClient('foreground-after-background')
        return
      }
      requestZeroReconnect()
    })
  }, [reMintZeroClient, server])

  useEffect(() => {
    const httpTarget = /^https?:\/\//.test(server) && /^https?:\/\//.test(baseUrl)
    if (fixtureRowsEnabled() || cloudConn || !httpTarget) {
      schemaProbeRef.current = undefined
      schemaRecoveryRef.current = undefined
      commitSchemaGate({
        status: 'idle',
        clientFingerprint: teamMachineZeroSchemaFingerprint,
      })
      return
    }

    let cancelled = false
    let retryTimer: ReturnType<typeof setTimeout> | undefined
    const target = { baseUrl, server, auth, authMode }
    schemaRecoveryRef.current = undefined
    commitSchemaGate({
      status: 'checking',
      clientFingerprint: teamMachineZeroSchemaFingerprint,
    })

    const probe = async (recoverUntilExact: boolean) => {
      try {
        const health = await zeroHealthClientForTarget(target).zeroHealth({
          timeoutMs: ZERO_SCHEMA_HEALTH_TIMEOUT_MS,
        })
        if (cancelled) return
        const observed = zeroSchemaGateForHealth(health)
        const current = schemaGateRef.current
        let retryRecovery = false

        if (current.status === 'incompatible') {
          if (observed.status === 'exact') {
            if (
              !schemaRecoveryRef.current &&
              reMintZeroClient('schema-health-exact-after-incompatible')
            ) {
              schemaRecoveryRef.current = {
                exactGate: observed,
                minGeneration: reMintGenerationRef.current + 1,
              }
            } else if (!schemaRecoveryRef.current) {
              retryRecovery = true
            }
          } else {
            retryRecovery = recoverUntilExact
          }
        } else if (current.status !== 'compatible-skew' || observed.status === 'exact') {
          commitSchemaGate(observed)
        }

        if (retryRecovery || observed.status === 'health-unavailable') {
          retryTimer = setTimeout(
            () => void probe(recoverUntilExact),
            ZERO_SCHEMA_RECOVERY_POLL_MS,
          )
        }
      } catch (error) {
        if (cancelled) return
        const unavailable: ZeroSchemaGate = {
          status: 'health-unavailable',
          clientFingerprint: teamMachineZeroSchemaFingerprint,
          reason: `schema health unavailable: ${error instanceof Error ? error.message : String(error)}`,
        }
        const current = schemaGateRef.current
        if (current.status !== 'incompatible' && current.status !== 'compatible-skew') {
          commitSchemaGate(unavailable)
        }
        retryTimer = setTimeout(
          () => void probe(recoverUntilExact),
          ZERO_SCHEMA_RECOVERY_POLL_MS,
        )
      }
    }

    const requestRecoveryProbe = () => {
      if (retryTimer) clearTimeout(retryTimer)
      void probe(true)
    }
    schemaProbeRef.current = requestRecoveryProbe
    void probe(false)
    return () => {
      cancelled = true
      if (schemaProbeRef.current === requestRecoveryProbe) schemaProbeRef.current = undefined
      if (retryTimer) clearTimeout(retryTimer)
    }
  }, [auth, authMode, baseUrl, server, cloudConn, commitSchemaGate, reMintZeroClient])

  const recoveryCallbacks = useMemo(() => zeroRecoveryCallbacks(), [])
  const recoveryLogSink = useMemo<LogSink>(
    () => ({
      log(level, context, ...args) {
        logZeroMessage(level, context, ...args)
        const recovery = classifyZeroRecoveryLog(level, args)
        if (!recovery) return
        const reMintRequested = reMintZeroClient(recovery.message)
        recordDiagnosticEvent('zero.recovery_log', {
          reason: recovery.message,
          reMintRequested,
        })
      },
    }),
    [reMintZeroClient],
  )

  const onClientStateNotFound = useMemo(
    () => createZeroClientStateNotFoundHandler(reMintZeroClient),
    [reMintZeroClient],
  )

  const onUpdateNeeded = useCallback(
    (reason: { type?: string; message?: string }) => {
      if (reason?.type === 'SchemaVersionNotSupported') {
        schemaRecoveryRef.current = undefined
        recordDiagnosticEvent('zero.schema.incompatible', {
          reason: reason.message ?? reason.type,
        })
        commitSchemaGate(
          incompatibleZeroSchemaGate(
            schemaGateRef.current,
            reason.message || 'server schema is incompatible',
          ),
        )
        return
      }
      recoveryCallbacks.onUpdateNeeded?.(reason as never)
    },
    [commitSchemaGate, recoveryCallbacks],
  )

  useEffect(() => {
    if (schemaGate.status === 'incompatible') schemaProbeRef.current?.()
  }, [schemaGate])

  useEffect(() => {
    mountedZeroHostCount += 1
    const unregister = mountedZeroHostCount === 1 ? registerZeroReMintHandler(triggerSharedZeroReMint) : undefined
    return () => {
      mountedZeroHostCount = Math.max(0, mountedZeroHostCount - 1)
      if (mountedZeroHostCount === 0) registerZeroReMintHandler(undefined)
      else unregister?.()
    }
  }, [])

  const promoteSchemaGateOnConnect = useCallback(() => {
    const recovery = schemaRecoveryRef.current
    if (recovery && reMintGenerationRef.current >= recovery.minGeneration) {
      schemaRecoveryRef.current = undefined
      commitSchemaGate(recovery.exactGate)
      return
    }
    commitSchemaGate(promoteZeroSchemaGateOnConnect(schemaGateRef.current))
  }, [commitSchemaGate, reMintGenerationRef])

  const effectiveServer = cloudBlocked ? '' : cloudConn ? cloudConn.origin : server
  const effectiveAuth = cloudBlocked ? undefined : cloudConn ? cloudConn.auth : auth
  const effectiveAuthMode: ZeroTarget['authMode'] = cloudBlocked
    ? 'none'
    : cloudConn
      ? cloudConn.auth
        ? 'token'
        : 'none'
      : authMode
  const disabled =
    !configReady ||
    !!conformanceScenario ||
    fixtureRowsEnabled() ||
    !/^https?:\/\//.test(effectiveServer)
  const storageKey = cloudConn
    ? `${ZERO_PERSISTENCE_EPOCH}:cloud:${cloudConn.networkID}`
    : daemonStorageKey
  const identity = cloudConn?.deviceID ?? deviceID
  const cacheScope = configReady && cloudBlocked
    ? enrolledCloudCacheScope
    : !disabled && identity ? JSON.stringify([storageKey, identity]) : undefined
  useLayoutEffect(() => onCacheScope(cacheScope), [cacheScope, onCacheScope])
  const nativeZero = useNativeZero({
    enabled: nativeZeroEnabled && !disabled,
    server: effectiveServer,
    storageKey,
    auth: effectiveAuth,
    cloud: cloudConn,
    generation: reMintGeneration,
  })
  const clientDisabled = disabled || (nativeZeroEnabled && !nativeZero)
  useEffect(() => {
    if (configReady && disabled) onRuntime(null)
  }, [configReady, disabled, onRuntime])
  setZeroClientDisabled(clientDisabled)
  const reportActiveCloudState = useCallback(
    (state: CloudSyncState) => reportCloudSyncState(cloudConn ? state : 'unavailable'),
    [cloudConn],
  )

  useEffect(() => {
    setZeroDiagnostics({
      server: effectiveServer,
      disabled: clientDisabled,
      authMode: effectiveAuthMode,
      authPresent: !!effectiveAuth,
      schemaGate,
    })
  }, [effectiveAuth, effectiveAuthMode, clientDisabled, schemaGate, effectiveServer])

  const refreshAuth = useCallback(async () => {
    if (cloudConn) {
      const next = await prepareCloudZeroConnection()
      if (
        next?.origin === cloudConn.origin &&
        next.networkID === cloudConn.networkID &&
        next.deviceID === cloudConn.deviceID
      ) return next.auth
      return
    }
    if (cloudConnectionMode() !== 'daemon') return
    const current = deriveZeroTarget()
    if (current.baseUrl === baseUrl && current.daemonStorageKey === daemonStorageKey) return current.auth
  }, [baseUrl, cloudConn, daemonStorageKey])

  return (
    <ProvideZeroCore
      key={nativeZeroEnabled ? undefined : reMintGeneration}
      app={app}
      zero={nativeZero as ComponentProps<typeof ProvideZeroCore>['zero']}
      server={effectiveServer}
      auth={effectiveAuth}
      refreshAuth={refreshAuth}
      transport={cloudConn || nativeZeroEnabled ? undefined : daemonZeroTransport}
      userID="team-machine"
      storageKey={storageKey}
      kvStore={kvStore}
      disable={clientDisabled}
      {...recoveryCallbacks}
      logSink={recoveryLogSink}
      onClientStateNotFound={onClientStateNotFound}
      onUpdateNeeded={onUpdateNeeded}
    >
      <ZeroRuntimeBridge
        connection={cloudConn}
        effectiveAuth={effectiveAuth}
        refreshAuth={refreshAuth}
        reconnectNative={nativeZero?.reconnect}
        onRuntime={onRuntime}
        onConnectionState={onConnectionState}
        onConnected={promoteSchemaGateOnConnect}
        onCloudStateChange={reportActiveCloudState}
      />
    </ProvideZeroCore>
  )
})
