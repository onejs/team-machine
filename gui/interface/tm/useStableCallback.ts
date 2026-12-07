import { useCallback, useInsertionEffect, useRef, type RefObject } from 'react'

// publish the current callback after commit so interrupted renders cannot replace it.

// Stable callback identity with live closure contents. Use for props that cross
// memoized component boundaries but still need latest render state.
export function useStableCallback<A extends unknown[], R>(fn: (...args: A) => R): (...args: A) => R {
  const ref = useRef(fn)
  useInsertionEffect(() => {
    ref.current = fn
  }, [fn])
  return useCallback((...args: A) => ref.current(...args), [])
}

// A ref that always holds the latest committed value, for reading inside async
// callbacks and event handlers. Replaces the `const r = useRef(v); r.current = v`
// pattern, which bails the compiler on the whole component.
export function useLatestRef<T>(value: T): RefObject<T> {
  const ref = useRef(value)
  useInsertionEffect(() => {
    ref.current = value
  }, [value])
  return ref
}
