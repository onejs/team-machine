import { One } from 'one'
import type { Skin } from 'one/skin'
import { Values, useValue } from 'one/values'
import { useEffect, useMemo, useSyncExternalStore } from 'react'
import { CHROME_GROUND, RETRO_GROUND, TE_GROUND } from './skinTokens'
import { perksUnlocked, subscribeSupporter } from '~/features/tm/support/supportState'

export type AppSkinId = 'hardware' | 'chrome' | 'retro' | 'system'
type CustomSkinId = Exclude<AppSkinId, 'system'>

export const appSkins = [
  { id: 'hardware', title: 'Hardware' },
  { id: 'chrome', title: 'Y2K' },
  { id: 'retro', title: 'Retro Timeline' },
] as const satisfies readonly { id: CustomSkinId; title: string }[]

const SKIN_STORAGE_KEY = 'tm.skin.v1'
const listeners = new Set<() => void>()
const loadedSkins = new Map<CustomSkinId, Skin>()
const loadingSkins = new Set<CustomSkinId>()

function loadCustomSkin(id: CustomSkinId): Promise<Skin> {
  if (id === 'hardware') return import('./teHardwareSkin').then((m) => m.teHardwareSkin)
  if (id === 'chrome') return import('./chromeSkin').then((m) => m.y2kChromeSkin)
  return import('./retroTimelineSkin').then((m) => m.retroTimelineSkin)
}

function ensureSkinLoaded(id: AppSkinId): Skin | null {
  if (id === 'system') return null
  const cached = loadedSkins.get(id)
  if (cached) return cached
  if (!loadingSkins.has(id)) {
    loadingSkins.add(id)
    void loadCustomSkin(id)
      .then((skin) => {
        loadedSkins.set(id, skin)
        notify()
      })
      .finally(() => {
        loadingSkins.delete(id)
      })
  }
  return null
}

function readStoredSkin(): AppSkinId {
  try {
    const stored = One.Storage.getItem(SKIN_STORAGE_KEY)
    const skin = appSkins.find(({ id }) => id === stored)
    if (skin) return skin.id
  } catch {
    // storage may be unavailable before bootstrap
  }
  return 'system'
}

let chosenSkin: AppSkinId = readStoredSkin()
// the support screen previews a skin live without choosing it.
let previewSkin: AppSkinId | null = null
if (chosenSkin !== 'system') ensureSkinLoaded(chosenSkin)

const notify = () => {
  for (const listener of listeners) listener()
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  const stopSupport = subscribeSupporter(listener)
  return () => {
    listeners.delete(listener)
    stopSupport()
  }
}

// skins are a support perk; without it the chosen skin waits until the subscription returns.
export function getAppSkinId(): AppSkinId {
  return previewSkin ?? (perksUnlocked() ? chosenSkin : 'system')
}

export function setAppSkinId(next: AppSkinId) {
  if (chosenSkin === next && previewSkin === null) return
  previewSkin = null
  if (chosenSkin !== next) {
    chosenSkin = next
    try {
      One.Storage.setItem(SKIN_STORAGE_KEY, next)
    } catch {
      // ignore persistence failure
    }
  }
  ensureSkinLoaded(next)
  notify()
}

export function setPreviewSkin(next: AppSkinId | null) {
  if (previewSkin === next) return
  previewSkin = next
  if (next) ensureSkinLoaded(next)
  notify()
}

export function useAppSkinId(): AppSkinId {
  return useSyncExternalStore(subscribe, getAppSkinId, getAppSkinId)
}

function getResolvedAppSkin(): Skin | null {
  return ensureSkinLoaded(getAppSkinId())
}

export function useAppSkin(): Skin | null {
  return useSyncExternalStore(subscribe, getResolvedAppSkin, getResolvedAppSkin)
}

// true whenever any custom tactile WGSL skin (Hardware or Y2K) is active.
export function useIsHardwareSkin() {
  const id = useAppSkinId()
  return id === 'hardware' || id === 'chrome'
}

export function getAppSkinGround(id: AppSkinId, scheme: 'light' | 'dark'): string | null {
  if (id === 'hardware') return TE_GROUND[scheme]
  if (id === 'chrome') return CHROME_GROUND[scheme]
  if (id === 'retro') return RETRO_GROUND[scheme]
  return null
}

export function useAppSkinGround(scheme: 'light' | 'dark' | null | undefined): string | null {
  return getAppSkinGround(useAppSkinId(), scheme === 'dark' ? 'dark' : 'light')
}

// smooth device tilt reactive Values for the 3D cover-glass shader.
// shared singleton listener + deadband so accelerometer noise at rest lets
// CADisplayLink sleep instead of running 120Hz Metal passes continuously.
const REST_DRIFT = 0.006
const MAX_TILT = 0.35
const TILT_EPSILON = 0.006
const TILT_SAMPLE_MS = 60
const TILT_SMOOTH_MS = 140

type TiltConsumer = (x: number, y: number) => void
const tiltConsumers = new Set<TiltConsumer>()
let stopTiltMotion: (() => void) | null = null
let stopTiltAppState: (() => void) | null = null
let tiltAppActive = true
let tiltRest: { x: number; y: number } | null = null
let lastTiltX = 0
let lastTiltY = 0

function syncTiltMotionListener() {
  const shouldRun = tiltConsumers.size > 0 && tiltAppActive
  if (!shouldRun) {
    stopTiltMotion?.()
    stopTiltMotion = null
    tiltRest = null
    return
  }
  if (stopTiltMotion) return
  const motion = (One as unknown as {
    Motion?: {
      getAvailability(): { deviceMotion?: boolean }
      addListener(
        kind: string,
        interval: number,
        cb: (r: { gravity?: { x: number; y: number } }) => void,
        err: () => void,
      ): () => void
    }
  }).Motion
  if (!motion?.getAvailability?.()?.deviceMotion) {
    if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') return
    let lastSample = 0
    const onPointerMove = (event: Event) => {
      if (!('clientX' in event) || typeof event.clientX !== 'number' || !('clientY' in event) || typeof event.clientY !== 'number') {
        return
      }
      const now = performance.now()
      if (now - lastSample < TILT_SAMPLE_MS) return
      lastSample = now
      const w = Math.max(window.innerWidth, 1)
      const h = Math.max(window.innerHeight, 1)
      const nextX = ((event.clientX / w) * 2 - 1) * MAX_TILT * 0.75
      const nextY = ((event.clientY / h) * 2 - 1) * MAX_TILT * 0.75
      if (Math.abs(nextX - lastTiltX) < TILT_EPSILON && Math.abs(nextY - lastTiltY) < TILT_EPSILON) {
        return
      }
      lastTiltX = nextX
      lastTiltY = nextY
      for (const consumer of tiltConsumers) consumer(nextX, nextY)
    }
    window.addEventListener('pointermove', onPointerMove, { passive: true })
    stopTiltMotion = () => {
      window.removeEventListener('pointermove', onPointerMove)
    }
    return
  }
  tiltRest = null
  stopTiltMotion = motion.addListener(
    'deviceMotion',
    TILT_SAMPLE_MS,
    (reading) => {
      const gravity = reading.gravity
      if (!gravity) return
      tiltRest = tiltRest
        ? {
            x: tiltRest.x + (gravity.x - tiltRest.x) * REST_DRIFT,
            y: tiltRest.y + (gravity.y - tiltRest.y) * REST_DRIFT,
          }
        : { x: gravity.x, y: gravity.y }
      const nextX = Math.asin(Math.max(-MAX_TILT, Math.min(MAX_TILT, gravity.x - tiltRest.x)))
      const nextY = Math.asin(Math.max(-MAX_TILT, Math.min(MAX_TILT, gravity.y - tiltRest.y)))
      if (Math.abs(nextX - lastTiltX) < TILT_EPSILON && Math.abs(nextY - lastTiltY) < TILT_EPSILON) {
        return
      }
      lastTiltX = nextX
      lastTiltY = nextY
      for (const consumer of tiltConsumers) consumer(nextX, nextY)
    },
    () => {},
  )
}

function subscribeTilt(consumer: TiltConsumer): () => void {
  tiltConsumers.add(consumer)
  const appState = (One as unknown as {
    AppState?: {
      current?(): string
      subscribe?(cb: (state: string) => void): () => void
    }
  }).AppState
  if (!stopTiltAppState && appState?.subscribe) {
    tiltAppActive = appState.current ? appState.current() === 'active' : true
    stopTiltAppState = appState.subscribe((state) => {
      const active = state === 'active'
      if (active === tiltAppActive) return
      tiltAppActive = active
      syncTiltMotionListener()
    })
  }
  syncTiltMotionListener()
  return () => {
    tiltConsumers.delete(consumer)
    syncTiltMotionListener()
    if (tiltConsumers.size === 0 && stopTiltAppState) {
      stopTiltAppState()
      stopTiltAppState = null
      tiltAppActive = true
    }
  }
}

export function useDeviceTiltValues(enabled: boolean) {
  const tiltX = useValue(0)
  const tiltY = useValue(0)
  useEffect(() => {
    if (!enabled) {
      tiltX.set(0)
      tiltY.set(0)
      return
    }
    return subscribeTilt((x, y) => {
      void tiltX.setSource(Values.timing(x, { duration: TILT_SMOOTH_MS }))
      void tiltY.setSource(Values.timing(y, { duration: TILT_SMOOTH_MS }))
    })
  }, [enabled, tiltX, tiltY])
  return useMemo(() => ({ tiltX, tiltY }), [tiltX, tiltY])
}
