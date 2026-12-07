import { type Href, One, type useRouter } from 'one'
import { useLayoutEffect, useSyncExternalStore } from 'react'

// opt-in demo setting for the custom 3D cube-up view transition on Dashboard
// machine cards (off by default so Apple's native UIKit zoom remains default).
const CUBE_TRANSITION_STORAGE_KEY = 'tm.demo.cubeTransition.v1'
const cubePrefListeners = new Set<() => void>()

function readCubeTransitionEnabled(): boolean {
  try {
    return One.Storage.getItem(CUBE_TRANSITION_STORAGE_KEY) === '1'
  } catch {
    return false
  }
}

let cubeTransitionEnabled = readCubeTransitionEnabled()

function subscribeCubeTransition(listener: () => void) {
  cubePrefListeners.add(listener)
  return () => {
    cubePrefListeners.delete(listener)
  }
}

export function getCubeTransitionEnabled(): boolean {
  return cubeTransitionEnabled
}

export function setCubeTransitionEnabled(next: boolean) {
  if (cubeTransitionEnabled === next) return
  cubeTransitionEnabled = next
  try {
    One.Storage.setItem(CUBE_TRANSITION_STORAGE_KEY, next ? '1' : '0')
  } catch {
    // ignore persistence failure
  }
  for (const listener of cubePrefListeners) listener()
}

export function useCubeTransitionEnabled(): boolean {
  return useSyncExternalStore(subscribeCubeTransition, getCubeTransitionEnabled, () => false)
}

// css view-transition-name requires a single custom-ident (no colons, dots, or spaces).
// hex-escape non-ident characters so distinct ids never collide.
export function viewTransitionIdent(prefix: string, raw: string): string {
  const safe = raw.replace(/[^a-zA-Z0-9-]/g, (char) => `_${char.charCodeAt(0).toString(16)}_`)
  return `tm-${prefix}-${safe}`
}

export const machineTransitionName = (machineId: string) => viewTransitionIdent('machine', machineId)
export const accountTransitionName = (key: string) => viewTransitionIdent('account', key)
export const taskTransitionName = (taskId: string) => viewTransitionIdent('task', taskId)

let activeTransitionName: string | null = null
let committedTransitionName: string | null = null
const transitionListeners = new Map<string, Set<() => void>>()
let commitWaiters: Array<() => void> = []

function setActiveTransition(next: string | null) {
  const previous = activeTransitionName
  if (previous === next) return
  activeTransitionName = next
  if (next === null) committedTransitionName = null
  if (previous) transitionListeners.get(previous)?.forEach((listener) => listener())
  if (next) transitionListeners.get(next)?.forEach((listener) => listener())
}

function subscribeTransition(name: string | undefined, listener: () => void) {
  if (!name) return () => {}
  let set = transitionListeners.get(name)
  if (!set) {
    set = new Set()
    transitionListeners.set(name, set)
  }
  set.add(listener)
  return () => {
    set.delete(listener)
    if (set.size === 0) transitionListeners.delete(name)
  }
}

export function useActiveViewTransition(name: string | undefined): string | undefined {
  const active = useSyncExternalStore(
    (listener) => subscribeTransition(name, listener),
    () => Boolean(name && activeTransitionName === name),
    () => false,
  )
  useLayoutEffect(() => {
    if (!active || !name) return
    committedTransitionName = name
    if (commitWaiters.length > 0) {
      const waiters = commitWaiters
      commitWaiters = []
      for (const resolve of waiters) resolve()
    }
  }, [active, name])
  return active ? name : undefined
}

function waitForCommit(name: string): Promise<void> {
  if (committedTransitionName === name || !transitionListeners.has(name)) {
    return Promise.resolve()
  }
  return new Promise((resolve) => {
    let done = false
    const finish = () => {
      if (done) return
      done = true
      clearTimeout(timer)
      resolve()
    }
    const timer = setTimeout(finish, 40)
    commitWaiters.push(finish)
  })
}

function nextFrame(): Promise<void> {
  return new Promise((resolve) => {
    if (typeof requestAnimationFrame === 'function') requestAnimationFrame(() => resolve())
    else setTimeout(resolve, 16)
  })
}

export async function runTypedViewTransition(
  name: string,
  types: string[],
  navigate: () => unknown,
): Promise<void> {
  if (typeof document === 'undefined' || typeof document.startViewTransition !== 'function') {
    await navigate()
    return
  }
  setActiveTransition(name)
  await waitForCommit(name)
  const transition = document.startViewTransition({
    types,
    update: async () => {
      await navigate()
      await nextFrame()
      await nextFrame()
      await nextFrame()
    },
  })
  void transition.finished.then(
    () => {
      if (activeTransitionName === name) setActiveTransition(null)
    },
    () => {
      if (activeTransitionName === name) setActiveTransition(null)
    },
  )
  await transition.updateCallbackDone
}

export function pushWithViewTransition(
  router: ReturnType<typeof useRouter>,
  href: Href,
  name?: string,
) {
  if (typeof document === 'undefined' || typeof document.startViewTransition !== 'function') {
    void router.push(href)
    return
  }
  if (!name) {
    document.startViewTransition(() => router.push(href))
    return
  }
  void (async () => {
    setActiveTransition(name)
    await waitForCommit(name)
    const transition = document.startViewTransition(() => router.push(href))
    void transition.finished.then(
      () => {
        if (activeTransitionName === name) setActiveTransition(null)
      },
      () => {
        if (activeTransitionName === name) setActiveTransition(null)
      },
    )
  })()
}
