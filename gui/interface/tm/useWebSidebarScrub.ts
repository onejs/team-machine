import { useEffect, useLayoutEffect, useRef, type PointerEvent } from 'react'
import { preloadSessionMessages } from '~/features/session/useSession'
import { IS_MACOS } from '~/features/tm/platform'
import type { SelectionStore } from './selectionStore'
import { useStableCallback } from './useStableCallback'

export type ScrubSelection =
  | SelectionStore
  | {
      get(): string
      set(id: string): void
      subscribe?(listener: () => void): () => void
    }

function writeSelection(selection: ScrubSelection, id: string) {
  if ('setActiveId' in selection) selection.setActiveId(id)
  else if (selection.get() !== id) selection.set(id)
}

const EDGE = 48
const SCROLL_PER_MS = 0.7
const HOVER_PRELOAD_MS = 50

const ROW_SELECTOR = '[data-session-id], [data-testid^="overview-row:"]'
const ROW_TESTID_PREFIX = 'overview-row:'

export type ScrubElement = {
  closest(selector: string): ScrubElement | null
  getAttribute(name: string): string | null
  getBoundingClientRect(): { top: number; bottom: number; height: number }
  scrollTop: number
  setPointerCapture(pointerId: number): void
  hasPointerCapture(pointerId: number): boolean
  releasePointerCapture(pointerId: number): void
}

export type ScrubPointerEvent = {
  target: unknown
  currentTarget: unknown
  pointerId: number
  pointerType: string
  isPrimary: boolean
  button: number
  buttons: number
  clientY: number
  metaKey: boolean
  ctrlKey: boolean
  shiftKey: boolean
  altKey: boolean
  preventDefault(): void
  stopPropagation(): void
}

function asElement(value: unknown): ScrubElement | null {
  return value && typeof (value as ScrubElement).closest === 'function' ? (value as ScrubElement) : null
}

export function sessionIdForScrubRow(row: ScrubElement | null): string | undefined {
  if (!row) return undefined
  const direct = row.getAttribute('data-session-id')
  if (direct) return direct
  const testId = row.getAttribute('data-testid')
  return testId?.startsWith(ROW_TESTID_PREFIX) ? testId.slice(ROW_TESTID_PREFIX.length) : undefined
}

type Scrub = {
  pointerId: number
  capture: ScrubElement
  viewport: ScrubElement
  id: string
  clientY: number
  lastFrame: number
  frame?: number
}

type Preload = {
  id: string
  timer?: ReturnType<typeof setTimeout>
  release?: () => void
}

export type SidebarScrubScroll = {
  getScrollTop: () => number
  setScrollTop: (y: number) => void
}

export type SidebarScrubOptions = {
  allowTouch: boolean
  selection: ScrubSelection
  getSelectedId: () => string | undefined
  sessionAtOffset: (offset: number) => string | undefined
  selectSession: (id: string) => void
  preloadSession?: (id: string) => (() => void) | undefined
  getScroll?: () => SidebarScrubScroll | undefined
  onActiveChange?: (active: boolean) => void
}

export function createSidebarScrubController(options: SidebarScrubOptions) {
  let active: Scrub | null = null
  let preload: Preload | undefined
  const preloadSession = options.preloadSession ?? preloadSessionMessages
  const readScrollTop = (viewport: ScrubElement) => options.getScroll?.()?.getScrollTop() ?? viewport.scrollTop
  const writeScrollTop = (viewport: ScrubElement, y: number) => {
    const scroll = options.getScroll?.()
    if (scroll) scroll.setScrollTop(y)
    else viewport.scrollTop = y
  }
  const warm = (id?: string, delay: number = 0) => {
    const previous = preload
    if (previous?.id === id && (delay || previous?.release)) return
    clearTimeout(previous?.timer)
    previous?.release?.()
    const next: Preload | undefined = id && id !== options.getSelectedId() ? { id } : undefined
    preload = next
    if (!next) return
    const read = () => {
      next.timer = undefined
      next.release = preloadSession(next.id)
    }
    if (delay) next.timer = setTimeout(read, delay)
    else read()
  }
  const commit = (id: string) => {
    if (id !== options.getSelectedId()) options.selectSession(id)
  }
  const hitRow = (scrub: Scrub, top: number, bottom: number) => {
    const y = Math.max(top, Math.min(bottom - 1, scrub.clientY))
    return options.sessionAtOffset(readScrollTop(scrub.viewport) + y - top)
  }
  const selectHit = (scrub: Scrub, id: string | undefined) => {
    if (!id || id === scrub.id) return
    scrub.id = id
    warm(id)
    writeSelection(options.selection, id)
    commit(id)
  }
  const frame = (time: number) => {
    const scrub = active
    if (!scrub) return
    scrub.frame = undefined
    const { top, bottom, height } = scrub.viewport.getBoundingClientRect()
    const band = Math.min(EDGE, height / 3)
    if (!band) return
    const position = Math.min(bottom, Math.max(top, scrub.clientY))
    const speed = (Math.max(0, position - bottom + band) - Math.max(0, top + band - position)) / band
    const elapsed = Math.max(0, Math.min(32, time - scrub.lastFrame))
    scrub.lastFrame = time
    const before = readScrollTop(scrub.viewport)
    if (speed) writeScrollTop(scrub.viewport, before + elapsed * SCROLL_PER_MS * speed)
    selectHit(scrub, hitRow(scrub, top, bottom))
    if (speed && readScrollTop(scrub.viewport) !== before) scrub.frame = requestAnimationFrame(frame)
  }
  const stop = (released: boolean) => {
    const scrub = active
    if (!scrub) return
    active = null
    options.onActiveChange?.(false)
    if (scrub.frame !== undefined) cancelAnimationFrame(scrub.frame)
    if (scrub.capture.hasPointerCapture(scrub.pointerId)) scrub.capture.releasePointerCapture(scrub.pointerId)
    if (released) {
      warm(scrub.id)
      writeSelection(options.selection, scrub.id)
      commit(scrub.id)
    } else {
      writeSelection(options.selection, options.getSelectedId() ?? '')
    }
    warm()
  }
  const cancel = (event: Pick<ScrubPointerEvent, 'pointerId'>) => {
    if (active?.pointerId === event.pointerId) stop(false)
  }
  const handlers = {
    onPointerOver(event: ScrubPointerEvent) {
      const target = asElement(event.target)
      if (active || (!options.allowTouch && event.pointerType !== 'mouse') || event.buttons || !target) return
      warm(sessionIdForScrubRow(target.closest(ROW_SELECTOR)), HOVER_PRELOAD_MS)
    },
    onPointerLeave() {
      if (!active) warm()
    },
    onPointerDownCapture(event: ScrubPointerEvent) {
      const target = asElement(event.target)
      if (!event.isPrimary || (!options.allowTouch && event.pointerType === 'touch') || event.button !== 0 ||
          event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || !target) return
      const row = target.closest(ROW_SELECTOR)
      const id = sessionIdForScrubRow(row)
      if (!row || !id) return
      const capture = asElement(event.currentTarget)
      if (!capture) return
      const viewport = row.closest('[data-one-id="chats-list"], [data-testid="overview-admin-list"]') ?? capture
      const control = target.closest('a, button, input, textarea, select, [role="button"], [contenteditable="true"]')
      if (control && control !== row) return
      stop(false)
      capture.setPointerCapture(event.pointerId)
      active = { pointerId: event.pointerId, capture, viewport, id, clientY: event.clientY, lastFrame: 0 }
      options.onActiveChange?.(true)
      warm(id)
      writeSelection(options.selection, id)
      commit(id)
      event.preventDefault()
      event.stopPropagation()
    },
    onPointerMove(event: ScrubPointerEvent) {
      const scrub = active
      if (scrub?.pointerId !== event.pointerId) return
      if (!(event.buttons & 1)) {
        stop(false)
        return
      }
      scrub.clientY = event.clientY
      const { top, bottom, height } = scrub.viewport.getBoundingClientRect()
      selectHit(scrub, hitRow(scrub, top, bottom))
      const band = Math.min(EDGE, height / 3)
      const nearEdge = band > 0 && (scrub.clientY < top + band || scrub.clientY > bottom - band)
      if (nearEdge && scrub.frame === undefined) {
        scrub.lastFrame = performance.now() - 16
        scrub.frame = requestAnimationFrame(frame)
      }
    },
    onPointerUp(event: ScrubPointerEvent) {
      const scrub = active
      if (scrub?.pointerId !== event.pointerId) return
      if (scrub.clientY !== event.clientY || scrub.frame !== undefined) {
        scrub.clientY = event.clientY
        const { top, bottom } = scrub.viewport.getBoundingClientRect()
        scrub.id = hitRow(scrub, top, bottom) ?? scrub.id
      }
      stop(true)
    },
    onPointerCancel: cancel,
    onLostPointerCapture: cancel,
  }
  return {
    handlers,
    isActive: () => active !== null,
    reset() {
      stop(false)
      warm()
    },
  }
}

export type CommittedSelectionSignal = {
  get(): string
  subscribe(listener: () => void): () => void
}

export function useWebSidebarScrub(
  enabled: boolean,
  selection: ScrubSelection,
  selectedId: string | undefined,
  sessionAtOffset: (offset: number) => string | undefined,
  selectSession: (id: string) => void,
  scroll?: SidebarScrubScroll,
  committedSelection?: CommittedSelectionSignal,
  onActiveChange?: (active: boolean) => void,
) {
  const selectedRef = useRef(selectedId)
  selectedRef.current = selectedId
  const committedRef = useRef(committedSelection)
  committedRef.current = committedSelection
  const scrollRef = useRef(scroll)
  scrollRef.current = scroll
  const atOffset = useStableCallback(sessionAtOffset)
  const select = useStableCallback(selectSession)
  const handleActiveChange = useStableCallback((active: boolean) => onActiveChange?.(active))
  const controllerRef = useRef<ReturnType<typeof createSidebarScrubController> | null>(null)
  if (!controllerRef.current) {
    controllerRef.current = createSidebarScrubController({
      allowTouch: IS_MACOS,
      selection,
      getSelectedId: () => committedRef.current?.get() || selectedRef.current,
      sessionAtOffset: atOffset,
      selectSession: select,
      getScroll: () => scrollRef.current,
      onActiveChange: handleActiveChange,
    })
  }
  useLayoutEffect(() => {
    const controller = controllerRef.current!
    if (!enabled) controller.reset()
    if (!controller.isActive()) {
      writeSelection(selection, committedSelection ? committedSelection.get() : (selectedId ?? ''))
    }
  }, [committedSelection, enabled, selectedId, selection])
  useEffect(() => {
    if (!committedSelection) return
    return committedSelection.subscribe(() => {
      // flushValues clears its changed set after notify(), so writing another
      // signal synchronously inside subscribe re-enters notify() recursively.
      queueMicrotask(() => {
        if (!controllerRef.current?.isActive()) writeSelection(selection, committedSelection.get())
      })
    })
  }, [committedSelection, selection])
  useLayoutEffect(() => () => controllerRef.current?.reset(), [])

  return enabled
    ? (controllerRef.current.handlers as {
        onPointerOver(event: PointerEvent<HTMLDivElement>): void
        onPointerLeave(): void
        onPointerDownCapture(event: PointerEvent<HTMLDivElement>): void
        onPointerMove(event: PointerEvent<HTMLDivElement>): void
        onPointerUp(event: PointerEvent<HTMLDivElement>): void
        onPointerCancel(event: PointerEvent<HTMLDivElement>): void
        onLostPointerCapture(event: PointerEvent<HTMLDivElement>): void
      })
    : undefined
}
