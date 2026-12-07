import type { FetchRequest } from '../types'
// drives trusted-device pairing to a terminal answer: submit, then poll until the
// owner approves, the request dies, or we stop polling.
//
// The owner has to approve in a terminal, so pairing is inherently a wait. Two
// clocks bound it: the DAEMON's own expiry (it answers 410 expired, authoritative)
// and a CLIENT foreground window, so a phone left on this screen stops polling
// instead of burning battery until the daemon gives up. Hitting the client window
// is not a failure — it returns the request id so the caller can resume the SAME
// request later rather than re-submitting and making the owner approve twice.
//
// Pure and injectable (now/sleep/fetch/shouldContinue) so the whole state machine
// is testable without real timers.
//
// FAIL-CLOSED, one path: every TrustedDeviceError is terminal. There is no
// retry-some-errors fork — not even for a 500 — because "which errors are
// transient" is exactly the kind of guess that turns into a silent retry loop
// against a daemon that is refusing us. The caller re-initiates deliberately.
// Unknown/malformed 410 is already a hard stop inside the client: it is reported
// as malformed rather than treated as a retryable expiry.

import {
  pollTrustedDeviceStatus,
  submitTrustedDeviceRequest,
  TrustedDeviceError,
  type TrustedDeviceActive,
  type TrustedDeviceErrorKind,
  type TrustedDevicePending,
  type TrustedDeviceRecipient,
} from './trustedDeviceClient'

// 1s -> 5s: responsive right after the owner is prompted, then backs off.
const FIRST_DELAY_MS = 1_000
const MAX_DELAY_MS = 5_000
const DEFAULT_WINDOW_MS = 5 * 60 * 1_000

export type PairingOutcome =
  | { readonly status: 'active'; readonly record: TrustedDeviceActive }
  // not a failure: the request is still alive on the daemon, resume with this id.
  | {
      readonly status: 'paused'
      readonly reason: 'backgrounded' | 'window-expired'
      readonly resume: PairingResumeState
    }
  // nothing was created, so there is nothing to resume — just call again later.
  // Kept distinct from 'paused' so a resumable pause ALWAYS carries an id and the
  // caller cannot accidentally resume a request that was never submitted.
  | { readonly status: 'not-started'; readonly reason: 'backgrounded' | 'window-expired' }
  | { readonly status: 'failed'; readonly kind: TrustedDeviceErrorKind; readonly message: string }

export type PairingDriverOptions = {
  readonly pairingUrl: string
  readonly daemonBearer: string
  readonly networkID: string
  readonly deviceID: string
  readonly recipient: TrustedDeviceRecipient
  readonly pairingNonce?: string
  readonly now: () => number
  readonly sleep: (ms: number) => Promise<void>
  // false means the app left the foreground; we pause rather than keep polling.
  readonly shouldContinue?: () => boolean
  // aborts an in-flight network await the instant the app backgrounds. Merely
  // checking shouldContinue after fetch returns would let background wall time
  // consume the foreground-only budget and leave the request running unseen.
  readonly subscribeBackground?: (listener: () => void) => () => void
  // the owner must compare this fingerprint before approving. surface the
  // pending record as soon as the daemon creates it instead of leaving the
  // caller silently polling for a decision they do not know how to make.
  readonly onPending?: (record: TrustedDevicePending) => void
  // resume an EXISTING attempt. The remaining foreground budget is carried
  // across calls, so background/resume cannot reset the five-minute window.
  readonly resume?: PairingResumeState
  readonly windowMs?: number
  readonly fetch?: FetchRequest
}

export type PairingResumeState = {
  readonly requestID: string
  readonly remainingWindowMs: number
}

export async function runTrustedDevicePairing(options: PairingDriverOptions): Promise<PairingOutcome> {
  let backgroundedAt: number | undefined
  let abortNetwork: (() => void) | undefined
  const unsubscribe = options.subscribeBackground?.(() => {
    backgroundedAt ??= options.now()
    abortNetwork?.()
  })
  const lifecycle = {
    shouldContinue: () => backgroundedAt === undefined && (options.shouldContinue?.() ?? true),
    pauseNow: () => backgroundedAt ?? options.now(),
    registerAbort: (abort: (() => void) | undefined) => {
      abortNetwork = abort
    },
  }
  try {
    return await runTrustedDevicePairingWithinWindow(options, lifecycle)
  } finally {
    abortNetwork = undefined
    unsubscribe?.()
  }
}

async function runTrustedDevicePairingWithinWindow(
  options: PairingDriverOptions,
  lifecycle: {
    readonly shouldContinue: () => boolean
    readonly pauseNow: () => number
    readonly registerAbort: (abort: (() => void) | undefined) => void
  },
): Promise<PairingOutcome> {
  const requestedWindow = options.resume?.remainingWindowMs ?? options.windowMs ?? DEFAULT_WINDOW_MS
  if (!Number.isSafeInteger(requestedWindow) || requestedWindow < 0) {
    throw new Error('invalid pairing foreground window')
  }
  // Production's five-minute ceiling cannot be lengthened through this option;
  // tests and resumed attempts may only tighten it.
  const windowMs = Math.min(DEFAULT_WINDOW_MS, requestedWindow)
  const deadline = options.now() + windowMs
  const shouldContinue = lifecycle.shouldContinue
  const common = {
    pairingUrl: options.pairingUrl,
    daemonBearer: options.daemonBearer,
    networkID: options.networkID,
    deviceID: options.deviceID,
    recipient: options.recipient,
    pairingNonce: options.pairingNonce,
    fetch: deadlineFetch(
      options.fetch ?? globalThis.fetch,
      options.now,
      deadline,
      shouldContinue,
      lifecycle.registerAbort,
    ),
  }

  let requestID = options.resume?.requestID
  let pendingReported = false
  const paused = (reason: 'backgrounded' | 'window-expired'): PairingOutcome => ({
    status: 'paused',
    reason,
    resume: {
      requestID: requestID!,
      remainingWindowMs: Math.max(0, deadline - lifecycle.pauseNow()),
    },
  })

  // gate the SUBMIT too, not just the polling. Submitting is not a read: it
  // creates a request the OWNER is prompted to approve in a terminal. Firing that
  // while the app is backgrounded, or after the caller's window already elapsed,
  // prompts a human for something nobody is waiting on.
  if (!shouldContinue()) {
    return requestID ? paused('backgrounded') : { status: 'not-started', reason: 'backgrounded' }
  }
  if (options.now() >= deadline) {
    return requestID ? paused('window-expired') : { status: 'not-started', reason: 'window-expired' }
  }

  try {
    if (requestID === undefined) {
      const submitted = await submitTrustedDeviceRequest(common)
      requestID = submitted.request_id
      // Network time is foreground time. A response arriving after the budget,
      // or after the app backgrounded, cannot activate the edge.
      if (!shouldContinue()) return paused('backgrounded')
      if (options.now() >= deadline) return paused('window-expired')
      // the daemon can approve immediately (a device it already trusts).
      if (submitted.state === 'active') return { status: 'active', record: submitted }
      options.onPending?.(submitted)
      pendingReported = true
    }
  } catch (error) {
    if (error instanceof PairingBackgroundError) {
      return requestID ? paused('backgrounded') : { status: 'not-started', reason: 'backgrounded' }
    }
    if (error instanceof PairingDeadlineError) {
      return requestID ? paused('window-expired') : { status: 'not-started', reason: 'window-expired' }
    }
    return failure(error)
  }

  // poll until active, terminal, or we stop.
  let delay = FIRST_DELAY_MS
  for (;;) {
    // check BEFORE sleeping so a caller that is already backgrounded pauses without
    // waiting out a delay first.
    if (!shouldContinue()) return paused('backgrounded')
    if (options.now() >= deadline) return paused('window-expired')

    // never sleep past the window: a plain backoff would overshoot it by up to a
    // full MAX_DELAY_MS, so a "5 minute" budget would quietly be 5m05s.
    await options.sleep(Math.min(delay, deadline - options.now()))
    delay = Math.min(MAX_DELAY_MS, delay * 2)

    // re-check after waking: the window may have passed, or the app may have left
    // the foreground while we slept. Polling once more would be a wasted request.
    if (!shouldContinue()) return paused('backgrounded')
    if (options.now() >= deadline) return paused('window-expired')

    try {
      const record = await pollTrustedDeviceStatus({ ...common, requestID })
      if (!shouldContinue()) return paused('backgrounded')
      if (options.now() >= deadline) return paused('window-expired')
      if (record.state === 'active') return { status: 'active', record }
      if (!pendingReported) {
        options.onPending?.(record)
        pendingReported = true
      }
    } catch (error) {
      if (error instanceof PairingBackgroundError) return paused('backgrounded')
      if (error instanceof PairingDeadlineError) return paused('window-expired')
      return failure(error)
    }
  }
}

class PairingDeadlineError extends Error {}
class PairingBackgroundError extends Error {}

function deadlineFetch(
  base: FetchRequest,
  now: () => number,
  deadline: number,
  shouldContinue: () => boolean,
  registerAbort: (abort: (() => void) | undefined) => void,
): FetchRequest {
  return async (input, init) => {
    if (!shouldContinue()) throw new PairingBackgroundError('pairing paused in background')
    const remaining = deadline - now()
    if (remaining <= 0) throw new PairingDeadlineError('pairing foreground window expired')
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), remaining)
    registerAbort(() => controller.abort())
    try {
      return await base(input, { ...init, signal: controller.signal })
    } catch (error) {
      if (controller.signal.aborted && !shouldContinue()) {
        throw new PairingBackgroundError('pairing paused in background')
      }
      if (controller.signal.aborted && now() >= deadline) {
        throw new PairingDeadlineError('pairing foreground window expired')
      }
      throw error
    } finally {
      clearTimeout(timer)
      registerAbort(undefined)
    }
  }
}

function failure(error: unknown): PairingOutcome {
  if (error instanceof TrustedDeviceError) {
    return { status: 'failed', kind: error.kind, message: error.message }
  }
  // a non-TrustedDeviceError (network throw, bug) is still terminal: we do not
  // know what happened, so we must not keep asking.
  return {
    status: 'failed',
    kind: 'unexpected',
    message: error instanceof Error ? error.message : String(error),
  }
}
