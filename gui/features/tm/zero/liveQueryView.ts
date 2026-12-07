import { cancelScrollUpdate, deferWhileScrolling } from './scrollUpdates'

const EMPTY_ARRAY: readonly unknown[] = Object.freeze([])
const RESULT_UNKNOWN = Object.freeze({ type: 'unknown' as const })
const RESULT_COMPLETE = Object.freeze({ type: 'complete' as const })
const RESULT_ERROR = Object.freeze({ type: 'error' as const })
const EMPTY_SINGULAR_UNKNOWN = Object.freeze([undefined, RESULT_UNKNOWN] as const)
const EMPTY_SINGULAR_COMPLETE = Object.freeze([undefined, RESULT_COMPLETE] as const)
const EMPTY_SINGULAR_ERROR = Object.freeze([undefined, RESULT_ERROR] as const)
const EMPTY_PLURAL_UNKNOWN = Object.freeze([EMPTY_ARRAY, RESULT_UNKNOWN] as const)
const EMPTY_PLURAL_COMPLETE = Object.freeze([EMPTY_ARRAY, RESULT_COMPLETE] as const)
const EMPTY_PLURAL_ERROR = Object.freeze([EMPTY_ARRAY, RESULT_ERROR] as const)
const RECENT_VIEW_MS = 15_000
const MAX_RECENT_VIEWS = 3

function makeErrorResult(retry: () => void, error: { error?: string; message?: string; details?: unknown }) {
  return {
    type: 'error' as const,
    retry,
    refetch: retry,
    error: {
      type: error.error ?? 'app',
      message: error.message ?? 'An unknown error occurred',
      ...(error.details !== undefined ? { details: error.details } : {}),
    },
  }
}

function buildSnapshot(
  singular: boolean,
  data: unknown,
  resultType: string,
  retry: () => void,
  error: { error?: string; message?: string; details?: unknown } | undefined,
): readonly [unknown, { readonly type: string; readonly retry?: () => void }] {
  if (singular && data === undefined) {
    if (resultType === 'error') return error ? [undefined, makeErrorResult(retry, error)] : EMPTY_SINGULAR_ERROR
    return resultType === 'complete' ? EMPTY_SINGULAR_COMPLETE : EMPTY_SINGULAR_UNKNOWN
  }
  if (!singular && Array.isArray(data) && data.length === 0) {
    if (resultType === 'error') return error ? [EMPTY_ARRAY, makeErrorResult(retry, error)] : EMPTY_PLURAL_ERROR
    return resultType === 'complete' ? EMPTY_PLURAL_COMPLETE : EMPTY_PLURAL_UNKNOWN
  }
  if (resultType === 'error') {
    return [data, makeErrorResult(retry, error ?? { error: 'app', message: 'An unknown error occurred' })]
  }
  return [data, resultType === 'complete' ? RESULT_COMPLETE : RESULT_UNKNOWN]
}

type MaterializedView = {
  addListener: (
    listener: (
      data: unknown,
      resultType: string,
      error?: { error?: string; message?: string; details?: unknown },
    ) => void,
  ) => () => void
  destroy: () => void
  updateTTL?: (ttl: unknown) => void
}

export type ZeroMaterializer = {
  readonly closed?: boolean
  readonly context?: unknown
  materialize: (query: unknown, options?: { ttl?: unknown }) => MaterializedView
}

type LiveSnapshot = readonly [unknown, { readonly type: string; readonly retry?: () => void }]

export type LiveQueryView = {
  readonly subscribe: (listener: () => void, ttl: unknown, keepWarm?: boolean) => () => void
  readonly getSnapshot: () => LiveSnapshot
  readonly seedCachedRows: (rows: unknown) => void
}

class LiveViewEntry implements LiveQueryView {
  #view: MaterializedView | undefined
  #listeners = new Set<() => void>()
  #snapshot: LiveSnapshot
  #pendingSnapshot: LiveSnapshot | undefined
  #destroyTimer: ReturnType<typeof setTimeout> | undefined
  #keepWarm = false
  #ttl: unknown
  #unsubscribe: (() => void) | undefined
  readonly #query: unknown
  readonly #zero: ZeroMaterializer
  readonly #singular: boolean
  readonly #deferDuringScroll: boolean
  readonly #entries: Map<string, LiveViewEntry>
  readonly #recent: Set<LiveViewEntry>
  readonly #key: string

  constructor(
    query: unknown,
    zeroInstance: ZeroMaterializer,
    singular: boolean,
    deferDuringScroll: boolean,
    entries: Map<string, LiveViewEntry>,
    recent: Set<LiveViewEntry>,
    key: string,
  ) {
    this.#query = query
    this.#zero = zeroInstance
    this.#deferDuringScroll = deferDuringScroll
    this.#entries = entries
    this.#recent = recent
    this.#key = key
    this.#singular = singular
    this.#snapshot = singular ? EMPTY_SINGULAR_UNKNOWN : EMPTY_PLURAL_UNKNOWN
  }

  #onData = (
    data: unknown,
    resultType: string,
    error?: { error?: string; message?: string; details?: unknown },
  ) => {
    const next = buildSnapshot(this.#singular, data, resultType, this.#retry, error)
    if (
      (Object.is(this.#snapshot[0], next[0]) && this.#snapshot[1] === next[1]) ||
      (this.#snapshot[1].type === 'complete' &&
        (next === EMPTY_SINGULAR_UNKNOWN || next === EMPTY_PLURAL_UNKNOWN))
    ) {
      this.#clearPending()
      return
    }
    if (
      this.#deferDuringScroll &&
      this.#snapshot[1].type === 'complete' &&
      resultType === 'complete' &&
      deferWhileScrolling(this.#publishPending)
    ) {
      this.#pendingSnapshot = next
      return
    }
    this.#clearPending()
    this.#publish(next)
  }

  #publish(snapshot: LiveSnapshot) {
    if (this.#snapshot === snapshot) return
    this.#snapshot = snapshot
    for (const listener of this.#listeners) listener()
  }

  #publishPending = () => {
    const snapshot = this.#pendingSnapshot
    this.#pendingSnapshot = undefined
    if (snapshot && !this.#zero.closed) this.#publish(snapshot)
  }

  #clearPending() {
    this.#pendingSnapshot = undefined
    cancelScrollUpdate(this.#publishPending)
  }

  #destroyView() {
    this.#clearPending()
    const view = this.#view
    this.#view = undefined
    this.#unsubscribe?.()
    this.#unsubscribe = undefined
    view?.destroy()
  }

  #retry = () => {
    if (this.#listeners.size === 0 || this.#zero.closed) return
    this.#destroyView()
    this.#materialize()
  }

  #materialize() {
    const view = this.#zero.materialize(this.#query, { ttl: this.#ttl })
    this.#view = view
    this.#unsubscribe = view.addListener((data, type, error) => {
      if (this.#view === view && !this.#zero.closed) this.#onData(data, type, error)
    })
  }

  getSnapshot = () => {
    const active = this.#entries.get(this.#key)
    if (active) return active.#snapshot
    return this.#singular ? EMPTY_SINGULAR_UNKNOWN : EMPTY_PLURAL_UNKNOWN
  }

  seedCachedRows = (rows: unknown) => {
    const entry = this.#entries.get(this.#key)
    if (entry && entry.#snapshot === EMPTY_PLURAL_UNKNOWN && !this.#zero.closed) {
      entry.#onData(rows, 'unknown', undefined)
    }
  }

  subscribe = (listener: () => void, ttl: unknown, keepWarm = false) => {
    if (this.#zero.closed) return () => {}
    const entry = this.#entries.get(this.#key) ?? this
    this.#entries.set(this.#key, entry)
    return entry.#attach(listener, ttl, keepWarm)
  }

  #dispose = () => {
    clearTimeout(this.#destroyTimer)
    this.#destroyTimer = undefined
    this.#recent.delete(this)
    this.#entries.delete(this.#key)
    this.#destroyView()
    this.#snapshot = this.#singular ? EMPTY_SINGULAR_UNKNOWN : EMPTY_PLURAL_UNKNOWN
  }

  #attach(listener: () => void, ttl: unknown, keepWarm: boolean) {
    this.#listeners.add(listener)
    this.#keepWarm ||= keepWarm
    if (this.#destroyTimer !== undefined) {
      clearTimeout(this.#destroyTimer)
      this.#destroyTimer = undefined
      this.#recent.delete(this)
    }
    if (this.#view) {
      if (ttl !== this.#ttl) this.#view.updateTTL?.(ttl)
      this.#ttl = ttl
    } else {
      this.#ttl = ttl
      this.#materialize()
    }
    return () => {
      if (!this.#listeners.delete(listener) || this.#listeners.size > 0) return
      // zero's ttl keeps the registration, but a new watch still copies its rows over the native bridge.
      const retain = this.#keepWarm && !this.#zero.closed && this.#snapshot[1] === RESULT_COMPLETE
      if (retain) {
        if (this.#recent.size === MAX_RECENT_VIEWS) this.#recent.values().next().value!.#dispose()
        this.#recent.add(this)
      }
      this.#destroyTimer = setTimeout(this.#dispose, retain ? RECENT_VIEW_MS : 10)
    }
  }
}

const liveViewsByClient = new WeakMap<ZeroMaterializer, {
  entries: Map<string, LiveViewEntry>
  recent: Set<LiveViewEntry>
}>()

function liveViewsForClient(zeroInstance: ZeroMaterializer) {
  let views = liveViewsByClient.get(zeroInstance)
  if (!views) {
    views = { entries: new Map(), recent: new Set() }
    liveViewsByClient.set(zeroInstance, views)
  }
  return views
}

export function liveQueryView(
  client: ZeroMaterializer,
  key: string,
  query: unknown,
  singular: boolean,
  deferDuringScroll = false,
): LiveQueryView {
  const { entries, recent } = liveViewsForClient(client)
  return (
    entries.get(key) ??
    new LiveViewEntry(query, client, singular, deferDuringScroll, entries, recent, key)
  )
}
