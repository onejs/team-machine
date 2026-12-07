export function scheduleWhenIdle(run: () => void): () => void {
  const runtime: typeof globalThis & {
    requestIdleCallback?: (callback: () => void) => number
    cancelIdleCallback?: (id: number) => void
  } = globalThis
  if (typeof runtime.requestIdleCallback === 'function' && typeof runtime.cancelIdleCallback === 'function') {
    const id = runtime.requestIdleCallback(run)
    const cancel = runtime.cancelIdleCallback.bind(runtime)
    return () => cancel(id)
  }
  const id = setTimeout(run, 0)
  return () => clearTimeout(id)
}
