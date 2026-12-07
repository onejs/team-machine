import { createContext, memo, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from 'react'
import { Portal, PortalHost } from '~/interface/platform/overlayPortals'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import { One, style, type Value } from 'one'
import { Values, useValue } from 'one/values'
import { column, cover, fill } from '~/interface/layout'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { ease } from './ease'
import './floating-pip.css'
import {
  MOBILE_COMPOSER_RESERVED_HEIGHT,
  MobileComposer,
  type MobileComposerProps,
  type MobileComposerEngagement,
} from './MobileComposer'
import { selectComposerSurface, topSurface } from './composerSurfaceRank'
import { createSliceStoreContext, SliceStore, usePublishedSliceStore, useSlice } from '~/features/tm/sliceStore'
import { useMobileVoiceRecorderOwner } from './mobileVoiceActivity'
import { COMPOSER_CORNER_GLASS_TOP, restingGlassComposerHeight } from './MobileComposerChrome'
import { useLatestRef } from './useStableCallback'

const screenLayer = style(column, fill, { position: 'relative' })

// box-none: the layer never takes a hit, and its tm-pip-pass child hands the
// composer the pointer-events it should have.
const overlayLayer = style(column, cover, { pointerEvents: 'none' })

export type SharedMobileComposerSurface = Omit<MobileComposerProps, 'onHeightChange' | 'onEngagementChange' | 'onCollapsedChange' | 'focused'> & {
  active: boolean
  hidden?: boolean
  priority?: number
  // a temporary owner (floating dictation) that retargets the composer already
  // on screen: it keeps that surface's place and layout, see `retarget`.
  overlay?: boolean
  // an overlay that brings its own place and look instead (pip dictation sits in
  // the deck's action row, not on the overview band behind the card).
  placed?: boolean
  // floating dictation requests ownership before its native capture starts.
  voiceActive?: boolean
  frameLeftInset?: number
  frameRightInset?: number
  // the PortalHost inside the page that owns the surface. the composer renders
  // there, so the native stack carries it with that page on a push, a pop or a
  // back swipe. without one it floats over the whole window.
  host?: string
  // 0 = expanded, 1 = docked/minimized. Drives placed composer opacity on the
  // UI thread so expanding/minimizing a PiP card never waits on React commits.
  morphProgress?: Value<number>
}

type StoredSurface = SharedMobileComposerSurface & {
  id: string
  order: number
}

type SharedMobileComposerContextValue = {
  composerDockHeight: Value<number>
  // how far above the screen bottom the on-screen composer rests: the overview's
  // band sits mid-screen, so whatever docks above the composer reads this.
  composerRestingLift: number
  // how far the corner glass hangs above the card, which a deck docked over the
  // composer clears. the glass appearance keeps its controls inside the card.
  composerTopOverhang: number
  composerFrameLeftInset: number
  composerFrameRightInset: number
  // the PiP card's reply composer as it occupies the card, 0 when the presented
  // card takes no reply. the card's content scrolls its end clear of it.
  placedComposerReservesHeight: boolean
}

type SharedMobileComposerActionsContextValue = {
  setSurface: (id: string, surface: SharedMobileComposerSurface) => void
  clearSurface: (id: string) => void
  setPipOverlayModal: (active: boolean) => void
}

type SharedMobileComposerAnimationContextValue = {
  composerGrowth: Value<number>
  composerCollapseProgress: Value<number>
}

// the composer sits above the whole app, so its changing values ride a slice
// store: a change re-renders only the readers of that key instead of making
// react walk every fiber for consumers
type SharedMobileComposerSlices = SharedMobileComposerContextValue &
  SharedMobileComposerAnimationContextValue

type ComposerMeasurements = {
  height: number
  occupiedHeight: number
  placedOccupiedHeight: number
  engagement: MobileComposerEngagement
  // an expanded PiP card covers the screen; stored in the slice store so
  // flipping it never re-renders SharedMobileComposerProvider or MobileComposer.
  pipOverlayModal: boolean
}
const INITIAL_MEASUREMENTS: ComposerMeasurements = {
  height: MOBILE_COMPOSER_RESERVED_HEIGHT,
  occupiedHeight: MOBILE_COMPOSER_RESERVED_HEIGHT,
  placedOccupiedHeight: 0,
  engagement: {
    sessionId: '',
    hasDraft: false,
    hasContent: false,
    voiceActive: false,
    engaged: false,
    quickReplies: [],
  },
  pipOverlayModal: false,
}
const ComposerMeasurementContext = createContext<SliceStore<ComposerMeasurements> | null>(null)

function useComposerMeasurement<K extends keyof ComposerMeasurements>(key: K, enabled = true) {
  const store = useContext(ComposerMeasurementContext)
  if (!store) throw new Error(MISSING_PROVIDER)
  const read = useCallback(() => (enabled ? store.values : INITIAL_MEASUREMENTS)[key], [enabled, key, store])
  const subscribe = useCallback(
    (listener: () => void) => enabled ? store.subscribe(key, listener) : () => {},
    [enabled, key, store],
  )
  return useSyncExternalStore(subscribe, read, read)
}

const ScreenAriaLayer = memo(function ScreenAriaLayer({ children }: { children: ReactNode }) {
  const pipOverlayModal = useComposerMeasurement('pipOverlayModal')
  return (
    <div {...screenLayer} aria-hidden={pipOverlayModal}>
      {children}
    </div>
  )
})

const ComposerAriaLayer = memo(function ComposerAriaLayer({
  left,
  right,
  hidden,
  owner,
  surfaceHidden,
  children,
}: {
  left: number
  right: number
  hidden: boolean
  owner: boolean
  surfaceHidden: boolean
  children: ReactNode
}) {
  const pipOverlayModal = useComposerMeasurement('pipOverlayModal')
  return (
    <div
      {...overlayLayer}
      style={{ left, right, zIndex: 1, opacity: surfaceHidden ? 0 : 1 }}
      aria-hidden={hidden || pipOverlayModal || !owner}
    >
      {children}
    </div>
  )
})

const SharedMobileComposerContext = createSliceStoreContext<SharedMobileComposerSlices>()
const MISSING_PROVIDER = 'shared mobile composer hooks must be used inside SharedMobileComposerProvider'
const SharedMobileComposerActionsContext =
  createContext<SharedMobileComposerActionsContextValue | null>(null)

function sameComposerSurface(a: StoredSurface | undefined, b: SharedMobileComposerSurface): boolean {
  if (!a) return false
  const keys = Object.keys(b) as Array<keyof SharedMobileComposerSurface>
  for (const key of keys) {
    if (a[key] !== b[key]) return false
  }
  const prevKeys = Object.keys(a)
  // StoredSurface adds `id` and `order` on top of SharedMobileComposerSurface.
  return prevKeys.length - 2 === keys.length
}

export function SharedMobileComposerProvider({ children }: { children: ReactNode }) {
  const orderRef = useRef(0)
  const skinId = useAppSkinId()
  const restingHeight = One.platform === 'ios'
    ? restingGlassComposerHeight(skinId)
    : INITIAL_MEASUREMENTS.occupiedHeight
  const [measurements] = useState(() => new SliceStore({
    ...INITIAL_MEASUREMENTS,
    occupiedHeight: restingHeight,
  }))
  const setMeasurement = useCallback(<K extends keyof ComposerMeasurements>(key: K, value: ComposerMeasurements[K]) => {
    const previous = measurements.values
    if (Object.is(previous[key], value)) return
    measurements.write({ ...previous, [key]: value })
    measurements.notify()
  }, [measurements])
  const composerDockHeight = useValue(0)
  const restingSurfaceVisible = useRef(false)
  const composerGrowth = useValue(0)
  const composerCollapseProgress = useValue(0)
  const baseOccupiedHeightRef = useRef<number | null>(null)
  useLayoutEffect(() => {
    baseOccupiedHeightRef.current = null
  }, [skinId])
  const handleComposerHeightChange = useCallback((height: number) => {
    if (measurements.values.height === height) return
    if (restingSurfaceVisible.current) composerDockHeight.set(height)
    setMeasurement('height', height)
  }, [composerDockHeight, measurements, setMeasurement])
  const handleOccupiedHeightChange = useCallback((height: number) => {
    setMeasurement('occupiedHeight', height)
    if (baseOccupiedHeightRef.current === null) {
      baseOccupiedHeightRef.current = Math.min(height, skinId === 'retro' ? restingHeight : 56)
    } else if (height < baseOccupiedHeightRef.current) {
      baseOccupiedHeightRef.current = height
    }
    composerGrowth.set(Math.max(0, height - baseOccupiedHeightRef.current))
  }, [composerGrowth, restingHeight, setMeasurement, skinId])
  const handlePlacedOccupiedHeightChange = useCallback((height: number) => {
    setMeasurement('placedOccupiedHeight', height)
  }, [setMeasurement])
  const setEngagement = useCallback((engagement: MobileComposerEngagement) => {
    setMeasurement('engagement', engagement)
  }, [setMeasurement])
  const [surfaceStore] = useState(() => new SliceStore({ surfaces: {} as Record<string, StoredSurface> }))
  const readSurfaces = useCallback(() => surfaceStore.values.surfaces, [surfaceStore])
  const subscribeSurfaces = useCallback((listener: () => void) => surfaceStore.subscribe('surfaces', listener), [surfaceStore])
  const surfaces = useSyncExternalStore(subscribeSurfaces, readSurfaces, readSurfaces)
  // when an expanded PiP card (teleported ABOVE this provider, so it stays
  // reachable) covers the screen, the composer + session content behind it must
  // drop out of VoiceOver. FloatingPipProvider publishes its overlayModal here.
  const setPipOverlayModal = useCallback((active: boolean) => {
    setMeasurement('pipOverlayModal', active)
  }, [setMeasurement])

  const setSurface = useCallback((id: string, surface: SharedMobileComposerSurface) => {
    const current = surfaceStore.values.surfaces
    const previous = current[id]
    if (sameComposerSurface(previous, surface)) return
    const order = previous?.order ?? ++orderRef.current
    surfaceStore.write({ surfaces: { ...current, [id]: { ...surface, id, order } } })
    surfaceStore.notify()
  }, [surfaceStore])

  const clearSurface = useCallback((id: string) => {
    const current = surfaceStore.values.surfaces
    if (!current[id]) return
    const surfaces = { ...current }
    delete surfaces[id]
    surfaceStore.write({ surfaces })
    surfaceStore.notify()
  }, [surfaceStore])

  const recordingOwner = useMobileVoiceRecorderOwner()
  const { surface: activeSurface, voiceOwnerKey } = useMemo(
    () => selectComposerSurface(surfaces, recordingOwner), [surfaces, recordingOwner]
  )
  const baseSurface = useMemo(() => topSurface(surfaces, true), [surfaces])
  const underlay = activeSurface?.overlay ? baseSurface : undefined
  // a hidden composer rests nowhere: the folded Duo's list hides it while the
  // split still reports a mid-screen band, which floated the pip deck there.
  const restingSurface = baseSurface?.hidden ? undefined : baseSurface
  const composerRestingLift = restingSurface?.restingLift ?? 0
  const composerTopOverhang = baseSurface?.appearance === 'glass' ? 0 : -COMPOSER_CORNER_GLASS_TOP
  const placedSurface = activeSurface?.placed ? activeSurface : undefined
  // Keep a registered placed surface (PipReplyComposer) mounted for the life of
  // the deck even while docked/minimized so expanding and minimizing a PiP card
  // never mounts or unmounts MobileComposer.
  const mountedPlacedSurface = useMemo(() => {
    if (placedSurface) return placedSurface
    let candidate: StoredSurface | undefined
    for (const surface of Object.values(surfaces)) {
      if (!surface.placed) continue
      if (!candidate || surface.order > candidate.order) candidate = surface
    }
    return candidate
  }, [placedSurface, surfaces])
  const placedActiveRef = useLatestRef(!!placedSurface)
  const baseEngagementRef = useRef<MobileComposerEngagement | null>(null)
  const placedEngagementRef = useRef<MobileComposerEngagement | null>(null)
  const handleCollapsedChange = useCallback((collapsed: boolean) => {
    void composerCollapseProgress.setSource(ease(collapsed ? 1 : 0, 120))
  }, [composerCollapseProgress])
  const handleBaseEngagementChange = useCallback((next: MobileComposerEngagement) => {
    baseEngagementRef.current = next
    if (!placedActiveRef.current) setEngagement(next)
  }, [placedActiveRef, setEngagement])
  const handlePlacedEngagementChange = useCallback((next: MobileComposerEngagement) => {
    placedEngagementRef.current = next
    if (placedActiveRef.current) setEngagement(next)
  }, [placedActiveRef, setEngagement])
  const baseComposerSurface = useMemo(
    () =>
      activeSurface && !activeSurface.placed
        ? underlay
          ? retarget(underlay, activeSurface)
          : activeSurface
        : baseSurface,
    [activeSurface, baseSurface, underlay]
  )
  // the registered surface whose place the live composer takes: the retargeted
  // underlay, else the surface itself.
  const baseOwnerId = (activeSurface && !activeSurface.placed ? underlay ?? activeSurface : baseSurface)?.id
  const hostedSurfaces = useMemo(
    () => Object.values(surfaces).filter((surface) => surface.host && !surface.overlay),
    [surfaces]
  )
  const activeSurfaceSessionId = activeSurface?.sessionId ?? ''
  const activeSurfacePresent = !!activeSurface
  const activeSurfaceKey = activeSurface ? `${activeSurface.id}:${activeSurfaceSessionId}` : ''
  useEffect(() => {
    const { occupiedHeight, engagement: previous } = measurements.values
    const baseHeight = baseOccupiedHeightRef.current
    composerGrowth.set(occupiedHeight > 0 && baseHeight !== null ? Math.max(0, occupiedHeight - baseHeight) : 0)
    const known = placedActiveRef.current ? placedEngagementRef.current : baseEngagementRef.current
    // keep the incoming owner engaged until its live composer can report its state.
    const next = known?.sessionId === activeSurfaceSessionId ? known : {
      sessionId: activeSurfaceSessionId,
      hasDraft: false,
      hasContent: false,
      voiceActive: false,
      engaged: activeSurfacePresent,
      quickReplies: [],
    }
    if (
      previous.sessionId === next.sessionId &&
      previous.hasDraft === next.hasDraft &&
      previous.hasContent === next.hasContent &&
      previous.voiceActive === next.voiceActive &&
      previous.engaged === next.engaged &&
      previous.quickReplies.length === next.quickReplies.length &&
      previous.quickReplies.every((reply, index) => reply === next.quickReplies[index])
    ) return
    setEngagement(next)
  }, [activeSurfaceKey, activeSurfacePresent, activeSurfaceSessionId, composerGrowth, measurements, placedActiveRef, setEngagement])

  const actionsValue = useMemo<SharedMobileComposerActionsContextValue>(
    () => ({
      setSurface,
      clearSurface,
      setPipOverlayModal,
    }),
    [clearSurface, setPipOverlayModal, setSurface]
  )
  const hasRestingSurface = !!restingSurface
  useLayoutEffect(() => {
    restingSurfaceVisible.current = hasRestingSurface
    composerDockHeight.set(hasRestingSurface ? measurements.values.height : 0)
  }, [composerDockHeight, hasRestingSurface, measurements])
  const composerFrameLeftInset = restingSurface?.frameLeftInset ?? 0
  const composerFrameRightInset = restingSurface?.frameRightInset ?? 0
  const effectiveTopOverhang = hasRestingSurface ? composerTopOverhang : 0
  const placedComposerReservesHeight = !!mountedPlacedSurface && !mountedPlacedSurface.hidden
  const slices = useMemo<SharedMobileComposerSlices>(
    () => ({
      composerDockHeight,
      composerRestingLift,
      composerTopOverhang: effectiveTopOverhang,
      composerFrameLeftInset,
      composerFrameRightInset,
      placedComposerReservesHeight,
      composerGrowth,
      composerCollapseProgress,
    }),
    [
      composerCollapseProgress,
      composerDockHeight,
      composerFrameLeftInset,
      composerFrameRightInset,
      composerGrowth,
      composerRestingLift,
      effectiveTopOverhang,
      placedComposerReservesHeight,
    ],
  )
  const store = usePublishedSliceStore<SharedMobileComposerSlices>(slices)
  const placedMorphProgress = mountedPlacedSurface?.morphProgress
  const mountedPlacedHidden = !!mountedPlacedSurface?.hidden
  const placedVisible = !!placedSurface && !placedSurface.hidden
  const placedMotion = useMemo(
    () => ({
      opacity:
        placedMorphProgress && !mountedPlacedHidden
          ? Values.subtract(1, placedMorphProgress)
          : Values.value(placedMorphProgress || !placedVisible ? 0 : 1),
    }),
    [mountedPlacedHidden, placedMorphProgress, placedVisible]
  )

  // only the owner is live: it follows the keyboard, reports the metrics and
  // engagement. the rest rest in place on pages under the top of the stack.
  const renderComposer = (surface: StoredSurface, owner: boolean) => {
    // the placed composer's card covers this one, so it stays drawn underneath.
    const covered = owner && !!placedSurface
    const hidden = !!surface.hidden || covered
    const measured = owner && !surface.overlay
    return (
      <ComposerAriaLayer
        left={surface.host ? 0 : surface.frameLeftInset ?? 0}
        right={surface.host ? 0 : surface.frameRightInset ?? 0}
        hidden={hidden}
        owner={owner}
        surfaceHidden={!!surface.hidden}
      >
        <div className="tm-pip-pass" style={{ pointerEvents: hidden ? 'none' : 'auto' }}>
          <MobileComposer
            {...surface}
            voiceOwnerKey={surface.id}
            onCollapsedChange={measured ? handleCollapsedChange : undefined}
            focused={owner && surface.active}
            onHeightChange={measured ? handleComposerHeightChange : undefined}
            onOccupiedHeightChange={measured ? handleOccupiedHeightChange : undefined}
            onEngagementChange={owner ? handleBaseEngagementChange : undefined}
          />
        </div>
      </ComposerAriaLayer>
    )
  }

  return (
    <SharedMobileComposerActionsContext.Provider value={actionsValue}>
      <ComposerMeasurementContext.Provider value={measurements}>
        <SharedMobileComposerContext.Provider value={store}>
            <ScreenAriaLayer>{children}</ScreenAriaLayer>
            {/* each page that hosts a composer keeps its own for its whole life,
                so a push, a pop or a back swipe carries a settled composer with
                its page. moving one composer between page hosts mid-transition
                tore its glass down and laid it out a frame late. */}
            {hostedSurfaces.map((surface) => {
              const owner = surface.id === baseOwnerId
              return (
                <Portal key={surface.id} hostName={surface.host} name={`team-machine-composer:${surface.id}`}>
                  {renderComposer(owner && baseComposerSurface ? baseComposerSurface : surface, owner)}
                </Portal>
              )
            })}
            {/* a surface with no page host (dictation with no chat under it)
                floats over the whole window, under the pip layer. */}
            {baseComposerSurface && !baseComposerSurface.host ? (
              <Portal hostName="root" name="team-machine-composer">
                {renderComposer(baseComposerSurface, true)}
              </Portal>
            ) : null}
            <Portal hostName="root" name="team-machine-pip">
              <div {...overlayLayer} style={{ zIndex: 2 }}>
                {/* only the pip's own reply belongs above the card; background
                    dictation keeps capturing in its original layer. the deck
                    layer sets its own pointer-events, so the host needs no pass. */}
                <PortalHost name="team-machine-pip" style={{ ...overlayAbsoluteFill, zIndex: 10000 }} />
                <PortalHost name="team-machine-pip-trash" style={{ ...overlayAbsoluteFill, zIndex: 100005 }} />
              </div>
            </Portal>
            <Portal hostName={mountedPlacedSurface?.host ?? 'root'} name="team-machine-placed-composer" style={{ zIndex: 100002 }}>
                {mountedPlacedSurface ? (
                  <div {...overlayLayer} style={{
                      left: mountedPlacedSurface.frameLeftInset ?? 0,
                      right: mountedPlacedSurface.frameRightInset ?? 0,
                    }}
                    aria-hidden={!placedVisible}>
                    <div className="tm-placed-composer" motion={placedMotion}>
                      <MobileComposer
                        {...mountedPlacedSurface}
                        voiceOwnerKey={voiceOwnerKey}
                        focused={!!placedSurface}
                        onOccupiedHeightChange={handlePlacedOccupiedHeightChange}
                        onEngagementChange={handlePlacedEngagementChange}
                      />
                    </div>
                  </div>
                ) : null}
            </Portal>
        </SharedMobileComposerContext.Provider>
      </ComposerMeasurementContext.Provider>
    </SharedMobileComposerActionsContext.Provider>
  )
}

// one composer: an overlay takes the place and look of the surface under it (the
// overview's band between its panes) and brings only its own target, chip and
// submit. the underlay's gestures stay behind, since dragging dictation must not
// move the split.
function retarget(underlay: StoredSurface, overlay: StoredSurface): StoredSurface {
  return {
    ...overlay,
    appearance: underlay.appearance,
    idleSingleLine: overlay.idleSingleLine ?? underlay.idleSingleLine,
    maxInputLines: underlay.maxInputLines,
    restingLift: underlay.restingLift,
    keyboardGap: underlay.keyboardGap,
    sideInset: underlay.sideInset,
    frameLeftInset: underlay.frameLeftInset,
    frameRightInset: underlay.frameRightInset,
    host: underlay.host,
  }
}

function useSharedMobileComposerActionsContext() {
  const context = useContext(SharedMobileComposerActionsContext)
  if (!context) {
    throw new Error('shared mobile composer hooks must be used inside SharedMobileComposerProvider')
  }
  return context
}

export function useSharedMobileComposerSurface(id: string, surface: SharedMobileComposerSurface) {
  const { setSurface, clearSurface } = useSharedMobileComposerActionsContext()
  useLayoutEffect(() => {
    setSurface(id, surface)
  }, [id, setSurface, surface])
  useLayoutEffect(
    () => () => {
      clearSurface(id)
    },
    [clearSurface, id]
  )
}

export function useSharedMobileComposerDockMetrics() {
  return {
    composerHeight: useSlice(SharedMobileComposerContext, 'composerDockHeight', MISSING_PROVIDER),
    composerRestingLift: useSlice(SharedMobileComposerContext, 'composerRestingLift', MISSING_PROVIDER),
    composerTopOverhang: useSlice(SharedMobileComposerContext, 'composerTopOverhang', MISSING_PROVIDER),
    composerFrameLeftInset: useSlice(SharedMobileComposerContext, 'composerFrameLeftInset', MISSING_PROVIDER),
    composerFrameRightInset: useSlice(SharedMobileComposerContext, 'composerFrameRightInset', MISSING_PROVIDER),
  }
}

export function useSharedMobileComposerOccupiedHeight() {
  return useComposerMeasurement('occupiedHeight')
}

export function usePipReplyOccupiedHeight() {
  const reservesHeight = useSlice(SharedMobileComposerContext, 'placedComposerReservesHeight', MISSING_PROVIDER)
  const height = useComposerMeasurement('placedOccupiedHeight', reservesHeight)
  return reservesHeight ? height : 0
}

export function useSharedMobileComposerAnimationMetrics() {
  return {
    composerGrowth: useSlice(SharedMobileComposerContext, 'composerGrowth', MISSING_PROVIDER),
    composerCollapseProgress: useSlice(SharedMobileComposerContext, 'composerCollapseProgress', MISSING_PROVIDER),
  }
}

export function useSharedMobileComposerEngagement() {
  return useComposerMeasurement('engagement')
}

export function usePipOverlayModal() {
  return useComposerMeasurement('pipOverlayModal')
}

// FloatingPipProvider reports whether an expanded PiP card is covering the
// screen so this provider can drop the composer + session content out of
// VoiceOver (the overlay itself teleports above this provider and stays live).
export function useReportPipOverlayModal(active: boolean) {
  const { setPipOverlayModal } = useSharedMobileComposerActionsContext()
  useEffect(() => {
    const timer = setTimeout(() => {
      setPipOverlayModal(active)
    }, 240)
    return () => clearTimeout(timer)
  }, [active, setPipOverlayModal])
  useEffect(() => () => setPipOverlayModal(false), [setPipOverlayModal])
}
