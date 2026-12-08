// Lightweight Team Machine Zero facade.
// Keeps Lime Sync, limesync, and zeroSchema out of the cold-launch
// critical path until live sync is enabled; fixture/conformance builds never load
// them. Mac and web setup start the live module while the router loads.

import { launchSplashSignal } from './macLaunchState'
import {
  createContext,
  memo,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  useSyncExternalStore,
  type ComponentType,
  type ReactNode,
} from 'react'
import type { MutationError } from 'limesync/data'
import type * as Core from './zero/core'
import type * as LiveModule from './zeroClientLive'
import { useConformanceScenario } from './conformanceScenarioContext'
import { frozenDemo } from './frozenDemo'
import { fixtureRowsEnabled } from './zeroClientHelpers'
import { demoFixtureEnabled } from './demoLaunch'
import { setZeroClientDisabled } from './zeroClientGate'
import { isSingularQuery } from './data/queryBuilder'
import type { ZeroSchemaGate } from './zeroSchemaGateStatus'
import type { LiveQueryView } from './zero/liveQueryView'
import type { LiveSubscriptionGate } from './liveSubscriptionGate'

export {
  ZERO_CLIENT_STATE_NOT_FOUND_REMINT_REASON,
  ZERO_MANUAL_RESET_REASON,
  createZeroClientStateNotFoundHandler,
  isNativeReplicaResetResponse,
  requestZeroClientReMint,
  requestZeroReconnect,
  zeroAuthTokenForConnection,
  zeroConsoleMethodForLog,
  zeroDaemonStorageKey,
} from './zeroClientHelpers'

type LiveZeroModule = typeof LiveModule
type LiveZeroHostProps = {
  readonly onCacheScope: (scope: string | undefined) => void
  readonly onRuntime: (runtime: LiveModule.LiveZeroRuntime | null) => void
  readonly onSchemaGate: (gate: ZeroSchemaGate) => void
  readonly onConnectionState: (state: LiveModule.LiveConnectionState) => void
}

let loadedLive: LiveZeroModule | undefined
let loadLivePromise: Promise<LiveZeroModule> | undefined
let preparingNativeZero: Promise<void> | undefined
const pendingMutationErrorListeners = new Map<(error: MutationError) => void, (() => void) | undefined>()

function attachPendingListeners(mod: LiveZeroModule) {
  for (const [listener, unsub] of pendingMutationErrorListeners) {
    if (!unsub) {
      pendingMutationErrorListeners.set(listener, mod.onMutationError(listener))
    }
  }
}

function loadZeroLive(): Promise<LiveZeroModule> {
  if (loadedLive) return Promise.resolve(loadedLive)
  if (!loadLivePromise) {
    loadLivePromise = import('./zeroClientLive').then((mod) => {
      loadedLive = mod
      attachPendingListeners(mod)
      return mod
    })
  }
  return loadLivePromise
}

export function prepareLiveZero() {
  if (frozenDemo || demoFixtureEnabled() || fixtureRowsEnabled()) return
  void loadZeroLive().catch((error) => {
    console.error('[team-machine] Zero startup preparation failed', error)
  })
}

export function prepareIOSZero() {
  if (preparingNativeZero || fixtureRowsEnabled()) return
  preparingNativeZero = loadZeroLive().then((mod) => mod.prepareIOSZero()).catch((error) => {
    console.error('[team-machine] Zero startup preparation failed', error)
  })
}

export function prepareMacZero() {
  if (preparingNativeZero || frozenDemo || demoFixtureEnabled() || fixtureRowsEnabled()) return
  preparingNativeZero = loadZeroLive().then((mod) => mod.prepareMacZero()).catch((error) => {
    console.error('[team-machine] Zero startup preparation failed', error)
  })
}

const DEFAULT_SCHEMA_GATE: ZeroSchemaGate = Object.freeze({
  status: 'idle',
  clientFingerprint: '',
})
const DISCONNECTED_STATE: LiveModule.LiveConnectionState = Object.freeze({
  name: 'disconnected',
})

const ZeroSchemaGateContext = createContext<ZeroSchemaGate>(DEFAULT_SCHEMA_GATE)
const ZeroCacheScopeContext = createContext<string | undefined>(undefined)
export const useZeroCacheScope = () => useContext(ZeroCacheScopeContext)
const ZeroLiveContext = createContext<LiveModule.LiveZeroRuntime | null>(null)
const ZeroConnectionStateContext =
  createContext<LiveModule.LiveConnectionState>(DISCONNECTED_STATE)

export const ZeroQueryVisibility = createContext<LiveSubscriptionGate | null>(null)

export function useZeroSchemaGate() {
  return useContext(ZeroSchemaGateContext)
}

export function useZeroConnectionState() {
  return useContext(ZeroConnectionStateContext)
}

export function useZeroLiveRuntime() {
  return useContext(ZeroLiveContext)
}

export function preloadLiveQueryView({ view, ttl }: { view: LiveQueryView; ttl: unknown }) {
  let unsubscribe: (() => void) | undefined
  const release = () => {
    unsubscribe?.()
    unsubscribe = undefined
  }
  const onResult = () => {
    if (view.getSnapshot()[1].type !== 'unknown') release()
  }
  unsubscribe = view.subscribe(onResult, ttl)
  onResult()
  return release
}

const EMPTY_PLURAL: readonly unknown[] = Object.freeze([])
const RESULT_UNKNOWN = Object.freeze({ type: 'unknown' as const })
const EMPTY_RESPONSE_PLURAL = Object.freeze([EMPTY_PLURAL, RESULT_UNKNOWN] as const)
const EMPTY_RESPONSE_SINGULAR = Object.freeze([undefined, RESULT_UNKNOWN] as const)
const disabledSubscribe = () => () => {}
const getEmptyPlural = () => EMPTY_RESPONSE_PLURAL
const getEmptySingular = () => EMPTY_RESPONSE_SINGULAR

function useLiveQuery(
  fn: unknown,
  paramsOrOptions: unknown,
  optionsArg: unknown,
  sameSnapshot?: (previous: ReturnType<LiveQueryView['getSnapshot']>, next: ReturnType<LiveQueryView['getSnapshot']>) => boolean,
) {
  const live = useContext(ZeroLiveContext)
  const visibility = useContext(ZeroQueryVisibility)
  const { view, ttl, keepWarm } = live?.getView(fn, paramsOrOptions, optionsArg) ?? {}
  const subscribe = useCallback((listener: () => void) => {
    if (!view) return disabledSubscribe()
    const stopView = view.subscribe(listener, ttl, keepWarm)
    if (!visibility) return stopView
    const stopVisibility = visibility.subscribe(listener)
    return () => {
      stopVisibility()
      stopView()
    }
  }, [keepWarm, ttl, view, visibility])
  const getFallback = isSingularQuery(fn) ? getEmptySingular : getEmptyPlural
  const read = useMemo(() => {
    if (!view) return getFallback
    if (!sameSnapshot && !visibility) return view.getSnapshot
    let input = view.getSnapshot()
    let snapshot = input
    return () => {
      // finish the first read offscreen, then keep the view warm without publishing into the tab.
      if (visibility && !visibility.active && snapshot[1].type !== 'unknown') return snapshot
      const next = view.getSnapshot()
      if (next !== input) {
        input = next
        if (!sameSnapshot?.(snapshot, next)) snapshot = next
      }
      return snapshot
    }
  }, [getFallback, sameSnapshot, view, visibility])
  return useSyncExternalStore(subscribe, read, read)
}

export const useQuery = ((...args: unknown[]) => {
  const [fn, paramsOrOptions, optionsArg] = args
  return useLiveQuery(fn, paramsOrOptions, optionsArg)
}) as typeof Core.useQuery

export function useQueryWithRowsEquality<Row>(
  fn: () => unknown,
  enabled: boolean,
  sameRows?: (previous: readonly Row[], next: readonly Row[]) => boolean,
): readonly [readonly Row[] | undefined, ReturnType<LiveQueryView['getSnapshot']>[1]] {
  type Snapshot = ReturnType<LiveQueryView['getSnapshot']>
  const sameSnapshot = useMemo(() => sameRows && ((previous: Snapshot, next: Snapshot) => (
    previous[1] === next[1] && (
      previous[0] === next[0] || sameRows(
        (previous[0] ?? EMPTY_PLURAL) as readonly Row[],
        (next[0] ?? EMPTY_PLURAL) as readonly Row[],
      )
    )
  )), [sameRows])
  return useLiveQuery(fn, undefined, { enabled }, sameSnapshot) as ReturnType<typeof useQueryWithRowsEquality<Row>>
}

export function useSingularQueryWithEquality<Row, Params>(
  fn: (params: Params) => unknown,
  params: Params,
  options: { enabled?: boolean; ttl?: string },
  sameRow: (previous: Row | undefined, next: Row | undefined) => boolean,
): readonly [Row | undefined, ReturnType<LiveQueryView['getSnapshot']>[1]] {
  type Snapshot = ReturnType<LiveQueryView['getSnapshot']>
  const sameSnapshot = useMemo(() => (previous: Snapshot, next: Snapshot) => (
    previous[0] === next[0] || sameRow(previous[0] as Row | undefined, next[0] as Row | undefined)
  ), [sameRow])
  return useLiveQuery(fn, params, options, sameSnapshot) as ReturnType<typeof useSingularQueryWithEquality<Row, Params>>
}

export const getQuery = ((...args: Parameters<typeof Core.getQuery>) => {
  if (!loadedLive) throw new Error('Zero client is not loaded')
  return loadedLive.getQuery(...args)
}) as typeof Core.getQuery

export const preload = ((...args: Parameters<typeof Core.preload>) => {
  if (!loadedLive) {
    return {
      cleanup: () => {},
      complete: Promise.resolve(),
    }
  }
  return loadedLive.preload(...args)
}) as typeof Core.preload

export const zero: typeof Core.zero = new Proxy({} as typeof Core.zero, {
  get(_target, prop, receiver) {
    if (!loadedLive) throw new Error('Zero instance not initialized')
    return Reflect.get(loadedLive.zero, prop, receiver)
  },
})

export const zeroEvents: typeof Core.zeroEvents = new Proxy({} as typeof Core.zeroEvents, {
  get(_target, prop, receiver) {
    if (!loadedLive) throw new Error('Zero events not initialized')
    return Reflect.get(loadedLive.zeroEvents, prop, receiver)
  },
})

export function observeMutation(
  ...args: Parameters<LiveZeroModule['observeMutation']>
): Promise<void> {
  if (loadedLive) return loadedLive.observeMutation(...args)
  return loadZeroLive().then((mod) => mod.observeMutation(...args))
}

export function onMutationError(listener: (error: MutationError) => void): () => void {
  if (loadedLive) return loadedLive.onMutationError(listener)
  pendingMutationErrorListeners.set(listener, undefined)
  return () => {
    const unsub = pendingMutationErrorListeners.get(listener)
    pendingMutationErrorListeners.delete(listener)
    unsub?.()
  }
}

export const runZeroQuery = ((...args: unknown[]) => {
  if (loadedLive) return (loadedLive.run as (...params: unknown[]) => unknown)(...args)
  return loadZeroLive().then((mod) => (mod.run as (...params: unknown[]) => unknown)(...args))
}) as LiveZeroModule['run']

export async function pullHttpPullTransports(
  ...args: Parameters<LiveZeroModule['pullHttpPullTransports']>
) {
  return (await loadZeroLive()).pullHttpPullTransports(...args)
}

export async function waitForZeroReady(timeoutMs = 6_000): Promise<void> {
  const mod = loadedLive ?? (await loadZeroLive())
  return mod.waitForZeroReady(timeoutMs)
}

export const ProvideZero = memo(function ProvideZero({ children }: { children: ReactNode }) {
  const conformanceScenario = useConformanceScenario()
  const inert = frozenDemo || demoFixtureEnabled() || fixtureRowsEnabled() || !!conformanceScenario
  const [LiveHost, setLiveHost] = useState<ComponentType<LiveZeroHostProps> | null>(
    () => (loadedLive && !inert ? loadedLive.LiveZeroHost : null),
  )
  const [liveRuntime, setLiveRuntime] = useState<LiveModule.LiveZeroRuntime | null>(
    () => (inert ? null : loadedLive?.readStartupRuntime() ?? null),
  )
  const [cacheScope, setCacheScope] = useState<string>()
  const [schemaGate, setSchemaGate] = useState<ZeroSchemaGate>(DEFAULT_SCHEMA_GATE)
  const [connectionState, setConnectionState] =
    useState<LiveModule.LiveConnectionState>(DISCONNECTED_STATE)
  const [launchSignal] = useState(launchSplashSignal)
  const [starting, setStarting] = useState(() => !!(launchSignal || preparingNativeZero) && !inert && !liveRuntime)
  const onRuntime = useCallback((runtime: LiveModule.LiveZeroRuntime | null) => {
    setLiveRuntime(runtime)
    setStarting(false)
  }, [])

  useEffect(() => {
    if (!starting) return
    let cancelled = false
    const onAbort = () => setStarting(false)
    if (launchSignal) {
      if (launchSignal.aborted) {
        setStarting(false)
        return
      }
      launchSignal.addEventListener('abort', onAbort, { once: true })
    }
    const timer = launchSignal ? undefined : setTimeout(() => setStarting(false), 200)
    void preparingNativeZero?.then(() => {
      if (cancelled) return
      const runtime = loadedLive?.readStartupRuntime()
      if (!runtime) return
      setLiveRuntime((current) => current ?? runtime)
      setStarting(false)
      if (launchSignal) setTimeout(() => {}, 0)
    })
    return () => {
      cancelled = true
      if (timer !== undefined) clearTimeout(timer)
      launchSignal?.removeEventListener('abort', onAbort)
    }
  }, [launchSignal, starting])

  if (inert || !LiveHost) {
    setZeroClientDisabled(true)
  }

  useEffect(() => {
    if (inert) {
      setZeroClientDisabled(true)
      setLiveRuntime(null)
      return
    }
    let cancelled = false
    void loadZeroLive().then((mod) => {
      if (cancelled) return
      setLiveHost(() => mod.LiveZeroHost)
    })
    return () => {
      cancelled = true
    }
  }, [inert])

  return (
    <ZeroSchemaGateContext.Provider value={schemaGate}>
      <ZeroConnectionStateContext.Provider value={connectionState}>
        <ZeroLiveContext.Provider value={inert ? null : liveRuntime}>
          {!inert && LiveHost ? (
            <LiveHost
              onCacheScope={setCacheScope}
              onRuntime={onRuntime}
              onSchemaGate={setSchemaGate}
              onConnectionState={setConnectionState}
            />
          ) : null}
          <ZeroCacheScopeContext.Provider value={inert ? undefined : cacheScope}>
            {(!starting || inert) && children}
          </ZeroCacheScopeContext.Provider>
        </ZeroLiveContext.Provider>
      </ZeroConnectionStateContext.Provider>
    </ZeroSchemaGateContext.Provider>
  )
})
