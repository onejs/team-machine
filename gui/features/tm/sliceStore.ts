import {
  type Context,
  createContext,
  createElement,
  memo,
  type ReactNode,
  startTransition,
  use,
  useCallback,
  useContext,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react'
import { concurrentStoreUpdates } from './concurrentStoreUpdates'

// a provider that hands down one of these never changes its context value, so an
// update never makes React walk the subtree for consumers; each reader subscribes
// to its key and only the readers of a changed key re-render.
export class SliceStore<T extends object> {
  private listeners = new Map<keyof T, Set<() => void>>()
  private changed: (keyof T)[] = []
  constructor(public values: T) {}

  // runs during the provider render so consumers rendering in the same pass read
  // the new values; subscribers are told in the provider's layout effect.
  write(next: T) {
    for (const key of Object.keys(next) as (keyof T)[]) {
      if (!Object.is(this.values[key], next[key])) this.changed.push(key)
    }
    this.values = next
  }

  notify() {
    if (this.changed.length === 0) return
    const changed = new Set(this.changed)
    this.changed = []
    for (const key of changed) {
      const set = this.listeners.get(key)
      if (set) for (const listener of [...set]) listener()
    }
  }

  subscribe(key: keyof T, listener: () => void) {
    let set = this.listeners.get(key)
    if (!set) this.listeners.set(key, (set = new Set()))
    set.add(listener)
    return () => {
      set.delete(listener)
    }
  }
}

const missingSlice = Symbol()
type SliceState<T extends object> = {
  readonly values: T
  subscribe?(key: keyof T, listener: () => void): () => void
}

export function createSliceStoreContext<T extends object>() {
  const store = createContext<SliceState<T> | null>(null)
  const slices = new Map<keyof T, Context<T[keyof T] | typeof missingSlice>>()
  function slice(key: keyof T) {
    let context = slices.get(key)
    if (!context) {
      context = createContext<T[keyof T] | typeof missingSlice>(missingSlice)
      slices.set(key, context)
    }
    return context
  }
  const PublishedSlices = memo(function PublishedSlices({ value, children }: { value: SliceState<T>; children?: ReactNode }) {
    const [selectorStore] = useState(() => new SliceStore(value.values))
    // publish selector snapshots only on commit so abandoned concurrent renders never tear readers.
    useLayoutEffect(() => {
      selectorStore.write(value.values)
      selectorStore.notify()
    }, [selectorStore, value])
    let tree = children
    for (const key of Object.keys(value.values) as (keyof T)[]) {
      tree = createElement(slice(key).Provider, { value: value.values[key] }, tree)
    }
    return createElement(store.Provider, { value: selectorStore }, tree)
  })
  return { store, slice, Provider: concurrentStoreUpdates ? PublishedSlices : store.Provider }
}

type SliceContext<T extends object> = ReturnType<typeof createSliceStoreContext<T>>

// the provider side: one store for the provider's lifetime, refreshed every render.
function useSynchronousSliceStore<T extends object>(values: T): SliceState<T> {
  const [store] = useState(() => new SliceStore(values))
  store.write(values)
  useLayoutEffect(() => {
    store.notify()
  })
  return store
}

function useImmutableSlices<T extends object>(values: T): SliceState<T> {
  return useMemo(() => ({ values }), [values])
}

export const usePublishedSliceStore = concurrentStoreUpdates
  ? useImmutableSlices
  : useSynchronousSliceStore

const noopUnsubscribe = () => {}
const identity = <Value>(value: Value) => value

export function useSlice<T extends object, K extends keyof T>(
  context: SliceContext<T>,
  key: K,
  missingProviderError: string,
): T[K]
export function useSlice<T extends object, K extends keyof T>(
  context: SliceContext<T>,
  key: K,
  missingProviderError: null,
): T[K] | null
export function useSlice<T extends object, K extends keyof T>(
  context: SliceContext<T>,
  key: K,
  missingProviderError: string | null,
): T[K] | null {
  return useSliceSnapshot<T, K, T[K]>(context, key, missingProviderError, identity)
}

function useSynchronousSlice<T extends object, K extends keyof T, R>(
  context: SliceContext<T>,
  key: K,
  missingProviderError: string | null,
  select: (value: T[K]) => R,
  isEqual: (prev: R, next: R) => boolean = Object.is,
): R | null {
  const store = useContext(context.store)
  if (store === null && missingProviderError !== null) throw new Error(missingProviderError)
  const committedRef = useRef<{
    store: SliceState<T> | null
    key: K
    select: (value: T[K]) => R
    isEqual: (prev: R, next: R) => boolean
    slice: T[K] | typeof missingSlice
    value: R | null
  } | null>(null)
  const getSnapshot = useMemo(() => {
    let cachedSlice: T[K] | typeof missingSlice = missingSlice
    let cachedValue: R | null = null
    return () => {
      if (!store) return null
      const liveSlice = store.values[key]
      const committed = committedRef.current
      const committedMatches =
        committed !== null &&
        committed.store === store &&
        committed.key === key &&
        committed.select === select &&
        committed.isEqual === isEqual
      if (committedMatches && Object.is(committed.slice, liveSlice)) {
        return committed.value
      }
      if (cachedSlice !== missingSlice && Object.is(cachedSlice, liveSlice)) {
        return cachedValue
      }
      const next = select(liveSlice)
      const value =
        committedMatches && committed.slice !== missingSlice && isEqual(committed.value as R, next)
          ? committed.value
          : next
      cachedSlice = liveSlice
      cachedValue = value
      return value
    }
  }, [store, key, select, isEqual])
  const subscribe = useCallback(
    (listener: () => void) =>
      store?.subscribe?.(key, () => {
        const liveSlice = store.values[key]
        const committed = committedRef.current
        if (
          committed &&
          committed.store === store &&
          committed.key === key &&
          committed.select === select &&
          committed.isEqual === isEqual
        ) {
          if (Object.is(committed.slice, liveSlice)) return
          const next = select(liveSlice)
          if (committed.slice !== missingSlice && isEqual(committed.value as R, next)) {
            committedRef.current = { ...committed, slice: liveSlice }
            return
          }
        }
        listener()
      }) ?? noopUnsubscribe,
    [store, key, select, isEqual],
  )
  const value = useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
  const currentSlice: T[K] | typeof missingSlice = store ? store.values[key] : missingSlice
  useLayoutEffect(() => {
    committedRef.current = { store, key, select, isEqual, slice: currentSlice, value }
  }, [store, key, select, isEqual, currentSlice, value])
  return value
}

function usePublishedSlice<T extends object, K extends keyof T, R>(
  context: SliceContext<T>,
  key: K,
  missingProviderError: string | null,
  select: (value: T[K]) => R,
  enabled = true,
): R | null {
  if (!enabled) return null
  const value = use(context.slice(key))
  if (value !== missingSlice) return select(value as T[K])
  if (missingProviderError !== null) throw new Error(missingProviderError)
  return null
}

const skipSlice = () => null

export function useSliceWhen<T extends object, K extends keyof T>(
  context: SliceContext<T>,
  key: K,
  enabled: boolean,
  missingProviderError: string,
): T[K] | null {
  return concurrentStoreUpdates
    ? usePublishedSlice<T, K, T[K]>(context, key, missingProviderError, identity, enabled)
    : useSynchronousSlice<T, K, T[K] | null>(
        context, key, missingProviderError, enabled ? identity : skipSlice,
      )
}

function usePublishedSliceSelector<T extends object, K extends keyof T, R>(
  context: SliceContext<T>,
  key: K,
  missingProviderError: string | null,
  select: (value: T[K]) => R,
  isEqual: (prev: R, next: R) => boolean = Object.is,
): R | null {
  const selectorStore = useContext(context.store)
  if (selectorStore === null && missingProviderError !== null) throw new Error(missingProviderError)
  const liveSlice: T[K] | typeof missingSlice = selectorStore ? selectorStore.values[key] : missingSlice
  const committedRef = useRef<{
    store: SliceState<T> | null
    key: K
    select: (value: T[K]) => R
    isEqual: (prev: R, next: R) => boolean
    slice: T[K] | typeof missingSlice
    value: R | null
  } | null>(null)
  const [pending, setPending] = useState<{
    store: SliceState<T> | null
    key: K
    select: (value: T[K]) => R
    isEqual: (prev: R, next: R) => boolean
    slice: T[K] | typeof missingSlice
    value: R | null
  } | null>(null)

  const committed = committedRef.current
  const pendingMatches =
    pending !== null &&
    pending.store === selectorStore &&
    pending.key === key &&
    pending.select === select &&
    pending.isEqual === isEqual &&
    Object.is(pending.slice, liveSlice)
  const committedMatches =
    committed !== null &&
    committed.store === selectorStore &&
    committed.key === key &&
    committed.select === select &&
    committed.isEqual === isEqual &&
    Object.is(committed.slice, liveSlice)

  const current = pendingMatches
    ? pending.value
    : committedMatches
      ? committed.value
      : liveSlice === missingSlice
        ? null
        : select(liveSlice as T[K])

  useLayoutEffect(() => {
    committedRef.current = {
      store: selectorStore,
      key,
      select,
      isEqual,
      slice: liveSlice,
      value: current,
    }
  }, [selectorStore, key, select, isEqual, liveSlice, current])

  useLayoutEffect(() => {
    if (!selectorStore?.subscribe) return
    const check = (transition: boolean) => {
      const nextSlice = selectorStore.values[key]
      const last = committedRef.current
      if (last && Object.is(last.slice, nextSlice)) return
      const next = select(nextSlice)
      if (last && last.slice !== missingSlice && isEqual(last.value as R, next)) {
        committedRef.current = { ...last, slice: nextSlice }
        return
      }
      const nextPending = {
        store: selectorStore,
        key,
        select,
        isEqual,
        slice: nextSlice,
        value: next,
      }
      if (transition) {
        startTransition(() => {
          setPending(nextPending)
        })
      } else {
        setPending(nextPending)
      }
    }
    check(false)
    return selectorStore.subscribe(key, () => check(true))
  }, [selectorStore, key, select, isEqual])

  return current
}

const useSliceSnapshot = concurrentStoreUpdates ? usePublishedSlice : useSynchronousSlice
const useSliceSelectorSnapshot = concurrentStoreUpdates ? usePublishedSliceSelector : useSynchronousSlice

export function useSliceSelector<T extends object, K extends keyof T, R>(
  context: SliceContext<T>,
  key: K,
  selector: (slice: T[K]) => R,
  missingProviderError: string,
  isEqual?: (prev: R, next: R) => boolean,
): R
export function useSliceSelector<T extends object, K extends keyof T, R>(
  context: SliceContext<T>,
  key: K,
  selector: (slice: T[K]) => R,
  missingProviderError: null,
  isEqual?: (prev: R, next: R) => boolean,
): R | null
export function useSliceSelector<T extends object, K extends keyof T, R>(
  context: SliceContext<T>,
  key: K,
  selector: (slice: T[K]) => R,
  missingProviderError: string | null,
  isEqual: (prev: R, next: R) => boolean = Object.is,
): R | null {
  return useSliceSelectorSnapshot(context, key, missingProviderError, selector, isEqual)
}
