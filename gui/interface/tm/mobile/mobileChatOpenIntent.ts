import { startTransition, useEffect, useState, useSyncExternalStore } from 'react'

export type MobileChatOpenOptions = {
  focusComposer?: boolean
  waitForSession?: boolean
  requireSession?: boolean
}

export type MobileChatOpenRequest = {
  sessionId: string
  focusComposer: boolean
  waitForSession: boolean
  token: number
}

export type MobileChatOpenRequestAction = 'wait' | 'reject' | 'select' | 'apply'

// Pure decision boundary for OverviewScreen's consumed-intent effect. In
// particular, a completed empty by-id read rejects independently of whether
// selection survived the navigation handoff. The one exception is a session
// the server just confirmed creating, whose Zero row may still be in flight.
export function mobileChatOpenRequestAction(input: {
  isFocused: boolean
  requestSessionId: string
  requestedSessionExists: boolean
  requestedReadComplete: boolean
  waitForSession: boolean
  selectedSessionId?: string
  effectiveTargetId?: string
}): MobileChatOpenRequestAction {
  if (!input.isFocused) return 'wait'
  if (!input.requestedSessionExists) {
    return input.requestedReadComplete && !input.waitForSession ? 'reject' : 'wait'
  }
  if (input.selectedSessionId !== input.requestSessionId) return 'select'
  if (input.effectiveTargetId !== input.requestSessionId) return 'wait'
  return 'apply'
}

type MobileChatOpenRuntime = {
  selectSession(sessionId: string): void
  navigateToOverview(): unknown
}

export type MobileChatIosOpenRuntime = MobileChatOpenRuntime & {
  isWide(): boolean
  isRouterReady(): boolean
  isKnownSession(sessionId: string): boolean
  pushSession(sessionId: string): unknown
  isSessionRouteCommitted(sessionId: string): boolean
}

let nextToken = 0
let pendingRequest: MobileChatOpenRequest | undefined
let pendingCompletion:
  | { token: number; resolve: (opened: boolean) => void }
  | undefined
const listeners = new Set<() => void>()

type PhoneChatRead = {
  sessionId: string
  opening: boolean
  stage?: boolean
}

type CardPreparationPhase = 'prepare' | 'ready' | 'cancel'

export function preparePhoneChatCard(sessionId: string, phase: CardPreparationPhase) {
  const prepare = (globalThis as typeof globalThis & {
    __oneStageNativeCard?: (href: string, phase: CardPreparationPhase) => void
  }).__oneStageNativeCard
  prepare?.(`/session/${encodeURIComponent(sessionId)}`, phase)
}

let phoneChatRead: PhoneChatRead | undefined
let phoneChatReleaseTimer: ReturnType<typeof setTimeout> | undefined
const phoneChatReadListeners = new Set<() => void>()

function clearPhoneChatReleaseTimer() {
  if (phoneChatReleaseTimer === undefined) return
  clearTimeout(phoneChatReleaseTimer)
  phoneChatReleaseTimer = undefined
}

function publishPhoneChatRead(read?: PhoneChatRead) {
  clearPhoneChatReleaseTimer()
  phoneChatRead = read
  for (const listener of phoneChatReadListeners) listener()
}

function subscribePhoneChatRead(listener: () => void) {
  phoneChatReadListeners.add(listener)
  return () => {
    phoneChatReadListeners.delete(listener)
  }
}

// the read joins the navigation transition it prepares; a sync update here
// would discard that render and start it over.
export function usePhoneChatRead() {
  const [read, setRead] = useState(phoneChatRead)
  useEffect(() => {
    const update = () => startTransition(() => setRead(phoneChatRead))
    update()
    return subscribePhoneChatRead(update)
  }, [])
  return read
}

export function preparePhoneChatRead(sessionId: string) {
  if (phoneChatRead?.opening) return
  if (phoneChatRead?.sessionId === sessionId) {
    clearPhoneChatReleaseTimer()
    return
  }
  publishPhoneChatRead({ sessionId, opening: false, stage: true })
}

export function releasePhoneChatPress(sessionId: string, released = false) {
  const pressed = phoneChatRead
  if (!pressed || pressed.opening || pressed.sessionId !== sessionId) return
  if (released) {
    // uikit may call didSelectRow after the touch-up and its ca commit.
    phoneChatReleaseTimer = setTimeout(() => releasePhoneChatRead(pressed), 50)
    return
  }
  queueMicrotask(() => {
    releasePhoneChatRead(pressed)
  })
}

export function openPhoneChatRead(sessionId: string) {
  const read: PhoneChatRead = {
    sessionId,
    opening: true,
    stage: phoneChatRead?.sessionId === sessionId && phoneChatRead.stage,
  }
  publishPhoneChatRead(read)
  return read
}

export function releasePhoneChatRead(read: PhoneChatRead) {
  if (phoneChatRead !== read) return
  if (read.stage) preparePhoneChatCard(read.sessionId, 'cancel')
  publishPhoneChatRead()
}

export function useMobileChatOpenRequest() {
  return useSyncExternalStore(
    subscribeMobileChatOpenRequest,
    getMobileChatOpenRequest,
    getMobileChatOpenRequest
  )
}

function publishMobileChatOpenRequest() {
  for (const listener of listeners) listener()
}

function queueMobileChatOpenRequest(
  sessionId: string,
  options: MobileChatOpenOptions = {}
): { request: MobileChatOpenRequest; completion: Promise<boolean> } | undefined {
  const normalizedSessionId = sessionId.trim()
  if (!normalizedSessionId) return undefined

  const request = {
    sessionId: normalizedSessionId,
    focusComposer: options.focusComposer ?? false,
    waitForSession: options.waitForSession ?? false,
    token: ++nextToken,
  }
  // Only one intent can own the overview handoff. Re-queuing supersedes the
  // previous caller and settles its waiter false rather than leaving an alert
  // tap or deep link awaiting a request that can no longer be consumed.
  pendingCompletion?.resolve(false)
  let resolveCompletion!: (opened: boolean) => void
  const completion = new Promise<boolean>((resolve) => {
    resolveCompletion = resolve
  })
  pendingRequest = request
  pendingCompletion = { token: request.token, resolve: resolveCompletion }
  publishMobileChatOpenRequest()
  return { request, completion }
}

export function getMobileChatOpenRequest() {
  return pendingRequest
}

// Selection can already be on the requested session and navigation can already
// be at the overview root. A subscription is therefore required: neither of
// those otherwise guarantees the focused overview will render to consume a new
// reveal/focus intent for the same session.
export function subscribeMobileChatOpenRequest(listener: () => void) {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

// Clear by token so an older focused effect cannot erase a newer request that
// arrived while navigation was settling. The overview applies the request, then
// consumes that exact token; ordinary tab returns therefore do not replay it.
function finishMobileChatOpenRequest(token: number, opened: boolean) {
  if (pendingRequest?.token !== token) return false
  pendingRequest = undefined
  if (pendingCompletion?.token === token) {
    const completion = pendingCompletion
    pendingCompletion = undefined
    completion.resolve(opened)
  }
  publishMobileChatOpenRequest()
  return true
}

export function consumeMobileChatOpenRequest(token: number) {
  return finishMobileChatOpenRequest(token, true)
}

// A completed by-id lookup can prove that an ordinary requested session no
// longer exists. Newly-created requests explicitly wait for materialization.
// Rejecting the exact token clears the request and lets notification dedupe
// remain retryable instead of treating root navigation as a chat open.
export function rejectMobileChatOpenRequest(token: number) {
  return finishMobileChatOpenRequest(token, false)
}

function clearPendingMobileChatOpenRequest() {
  if (!pendingRequest && !pendingCompletion) return
  pendingRequest = undefined
  if (pendingCompletion) {
    const completion = pendingCompletion
    pendingCompletion = undefined
    completion.resolve(false)
  }
  publishMobileChatOpenRequest()
}

// keep notification acknowledgement tied to a real session; regular opens can
// show the route and its local transcript before the session row arrives.
export async function openMobileChatOnIos(
  runtime: MobileChatIosOpenRuntime,
  sessionId: string,
  options: MobileChatOpenOptions = {}
): Promise<boolean> {
  const normalized = sessionId.trim()
  if (!normalized) return false
  if (
    !runtime.isWide() &&
    !options.focusComposer &&
    !options.waitForSession &&
    runtime.isRouterReady() &&
    (!options.requireSession || runtime.isKnownSession(normalized))
  ) {
    clearPendingMobileChatOpenRequest()
    try {
      await runtime.pushSession(normalized)
      return runtime.isSessionRouteCommitted(normalized)
    } catch {
      return false
    }
  }
  return openMobileChatWithRuntime(runtime, normalized, options)
}

// Runtime dependencies stay injected here so the request contract is testable
// without mounting One's native router. The native wrapper binds the real
// overview selection store and root-tab navigation.
export async function openMobileChatWithRuntime(
  runtime: MobileChatOpenRuntime,
  sessionId: string,
  options: MobileChatOpenOptions = {}
) {
  const queued = queueMobileChatOpenRequest(sessionId, options)
  if (!queued) return false
  const { request, completion } = queued

  // Queue first: a navigation can focus/mount OverviewScreen synchronously, and
  // that screen must already be able to observe the request when it does.
  try {
    runtime.selectSession(request.sessionId)
    await runtime.navigateToOverview()
  } catch {
    // Keep this request queued so a mounted overview can still consume it. A
    // later notification/deep-link retry re-queues the same intent under a fresh
    // token once the root navigator is ready.
    if (pendingCompletion?.token === request.token) {
      pendingCompletion.resolve(false)
      pendingCompletion = undefined
    }
    return false
  }
  // Navigation is only transport. Callers that dedupe (notably notification
  // delivery) resolve true only after Overview commits and consumes this token.
  return completion
}
