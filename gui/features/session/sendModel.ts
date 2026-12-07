import { sessionControls } from '../tm/sessionView'
import type { ActivityItem, TeamMachineViewModel } from '../tm/types'
import { requestZeroReconnect, zero, zeroAuthTokenForConnection } from '../tm/zeroClient'
import type { SessionRow } from '../tm/zeroSchema'

let zeroMessageSequence = 0

type ComposerSendRoute = 'send' | 'command' | 'answer'

export function composerSendRoute(session: SessionRow | undefined, text: string): ComposerSendRoute {
  if (session?.awaiting_answer) return 'answer'
  if (text.startsWith('/') && (!session || sessionControls(session).command)) return 'command'
  return 'send'
}

export type SendDeliveryOutcome = {
  status: string
  reason?: string
  question?: string
}

export function newLocalMessageId(sessionId: string) {
  zeroMessageSequence += 1
  return `local:${sessionId}:${Date.now()}:${zeroMessageSequence}`
}

// the locally drawn outgoing row for carriers with no daemon replica to seed
// (the encrypted cloud edge). Over the daemon the Zero `message.send` mutator
// writes this same shape as a `message` row instead.
export function pendingUserMessage(id: string, text: string, tsMs: number): ActivityItem {
  return {
    id,
    kind: 'user',
    title: 'user',
    body: text,
    status: 'sending',
    statusDetail: 'sending to Team Machine',
    tsMs,
  }
}

export function addPendingMessage(
  model: TeamMachineViewModel,
  sessionId: string,
  item: ActivityItem
): TeamMachineViewModel {
  const current = model.activityBySession[sessionId] ?? []
  if (current.some((existing) => existing.id === item.id)) return model
  return {
    ...model,
    activityBySession: {
      ...model.activityBySession,
      [sessionId]: [...current, item],
    },
  }
}

export function markPendingMessageFailed(
  model: TeamMachineViewModel,
  sessionId: string,
  messageId: string,
  statusDetail?: string
): TeamMachineViewModel {
  const current = model.activityBySession[sessionId] ?? []
  let changed = false
  const next = current.map((item) => {
    if (item.id !== messageId || !isPendingUserMessage(item)) return item
    changed = true
    return {
      ...item,
      status: 'failed',
      statusDetail,
    }
  })
  if (!changed) return model
  return {
    ...model,
    activityBySession: {
      ...model.activityBySession,
      [sessionId]: next,
    },
  }
}

// The daemon's direct response is the authoritative outcome for one outgoing row.
// The durable chat row is the harness's later re-observation of the prompt. It can
// lag behind delivery, merge multiple prompts, or never appear for swallowed input,
// so it cannot decide whether this send succeeded.
//
// Terminal states are `sent` and `failed`; `queued` is reached only when the
// daemon durably held the message, and the idle nudge's own delivery
// acknowledgement moves it to `sent` when it finally lands.
export function applySendDelivery(
  model: TeamMachineViewModel,
  sessionId: string,
  messageId: string,
  delivery: SendDeliveryOutcome
): TeamMachineViewModel {
  const resolution = sendDeliveryResolution(delivery)
  const current = model.activityBySession[sessionId] ?? []
  let changed = false
  const next = current.map((item) => {
    // `sent` and `failed` are terminal: a late frame never drags a settled row
    // back into a pending treatment.
    if (item.id !== messageId || !isPendingUserMessage(item)) return item
    if (item.status === resolution.status && item.statusDetail === resolution.statusDetail) {
      return item
    }
    changed = true
    return { ...item, ...resolution }
  })
  if (!changed) return model
  return {
    ...model,
    activityBySession: {
      ...model.activityBySession,
      [sessionId]: next,
    },
  }
}

function sendDeliveryResolution(delivery: SendDeliveryOutcome): {
  status: string
  statusDetail?: string
} {
  switch (delivery.status) {
    // the bytes reached the agent's input. `inserted` is the legacy-wrapper
    // shape of the same fact: the text is in the composer, not lost.
    case 'delivered':
    case 'inserted':
    case 'task_note':
      return { status: 'sent', statusDetail: undefined }
    // the first copy owns the outcome; ignore duplicate acknowledgments.
    case 'queued_mid_turn':
    case 'already_delivered':
      return { status: 'sent', statusDetail: sendDeliveryReason(delivery) }
    // durably queued on the daemon. still true, still going to land, and the
    // nudge that submits it emits its own `delivered` for this same id.
    case 'pending_startup':
    case 'pending_busy':
    case 'pending_question':
    case 'pending_human_attached':
    case 'pending_provider_limit':
    // `throttled` is the recipient coalescing inbound agent messages into one
    // delivery per window. It must read as queued, not failed: falling through
    // to `failed` is exactly what makes a sender send the same thing again,
    // which costs the recipient the turn the throttle was set to save.
    case 'throttled':
      return { status: 'queued', statusDetail: sendDeliveryReason(delivery) ?? 'waiting for agent' }
    // the owner's machine is temporarily unreachable; the send is durably held
    // on the fleet command queue and the owner applies it once on reconnect.
    // queued is the honest state: never sent (nothing landed yet) and never
    // failed (a resend would land a second copy when it reconnects).
    case 'pending_offline':
      return { status: 'queued', statusDetail: sendDeliveryReason(delivery) ?? 'waiting for its owner to reconnect' }
    // nothing was delivered and nothing ever will be — the row must say so and
    // keep its text so it can be resent.
    default:
      return { status: 'failed', statusDetail: sendDeliveryReason(delivery) ?? 'not delivered' }
  }
}

function sendDeliveryReason(delivery: SendDeliveryOutcome): string | undefined {
  if (delivery.reason?.trim()) return delivery.reason.trim()
  if (delivery.question?.trim()) return `waiting: the agent is asking "${delivery.question.trim()}"`
  return undefined
}

export function isFailedLocalUserMessage(item: ActivityItem): boolean {
  return (
    item.kind === 'user' &&
    item.status === 'failed' &&
    item.seq == null &&
    item.id.startsWith('local:')
  )
}

export function reviveFailedMessage(
  model: TeamMachineViewModel,
  sessionId: string,
  messageId: string
): TeamMachineViewModel {
  const current = model.activityBySession[sessionId] ?? []
  let changed = false
  const next = current.map((item) => {
    if (item.id !== messageId || !isFailedLocalUserMessage(item)) return item
    changed = true
    return {
      ...item,
      status: 'sending',
      statusDetail: 'sending to Team Machine',
    }
  })
  if (!changed) return model
  return {
    ...model,
    activityBySession: {
      ...model.activityBySession,
      [sessionId]: next,
    },
  }
}

export function deleteFailedLocalMessage(
  model: TeamMachineViewModel,
  sessionId: string,
  messageId: string
): TeamMachineViewModel {
  const current = model.activityBySession[sessionId] ?? []
  const next = current.filter(
    (item) => item.id !== messageId || !isFailedLocalUserMessage(item)
  )
  if (next.length === current.length) return model
  return {
    ...model,
    activityBySession: {
      ...model.activityBySession,
      [sessionId]: next,
    },
  }
}

// a discarded send leaves the feed at once. a held row the daemon withdrew is
// gone from Zero, but its queued overlay would otherwise outlive it.
export function dropDiscardedMessage(
  model: TeamMachineViewModel,
  sessionId: string,
  messageId: string
): TeamMachineViewModel {
  const activity = model.activityBySession[sessionId] ?? []
  const timeline = model.timelineBySession[sessionId] ?? []
  const nextActivity = activity.filter((item) => item.id !== messageId)
  const nextTimeline = timeline.filter((entry) => entry.id !== messageId)
  if (nextActivity.length === activity.length && nextTimeline.length === timeline.length) {
    return model
  }
  return {
    ...model,
    activityBySession: { ...model.activityBySession, [sessionId]: nextActivity },
    timelineBySession: { ...model.timelineBySession, [sessionId]: nextTimeline },
  }
}

// a control submission (answer/command) has no optimistic pending row — the text
// goes straight into the session's PTY on success. when the daemon rejects it,
// materialize a failed row so the text the composer already cleared stays visible
// in the feed instead of vanishing silently.
export function failedControlMessage(text: string, error: unknown): ActivityItem {
  const tsMs = Date.now()
  zeroMessageSequence += 1
  return {
    id: `local:control:${tsMs}:${zeroMessageSequence}`,
    kind: 'user',
    title: 'user',
    body: text,
    status: 'failed',
    statusDetail: sendFailureMessage(error),
    tsMs,
  }
}

function isPendingUserMessage(item: ActivityItem) {
  return item.kind === 'user' && (item.status === 'queued' || item.status === 'sending')
}

export function sendFailureMessage(error: unknown) {
  if (error instanceof Error) return error.message
  // limesync mutation errors arrive as { scope, kind, message, details }
  if (error && typeof error === 'object' && 'message' in error) {
    return String((error as { message: unknown }).message)
  }
  return String(error)
}

export function zeroTransportErrorText(error: unknown): string | undefined {
  if (!error || typeof error !== 'object') return undefined
  const zeroError = error as { kind?: unknown; message?: unknown; details?: unknown }
  if (zeroError.kind !== 'zero') return undefined
  return `${String(zeroError.message ?? '')} ${errorDetailsText(zeroError.details)}`.toLowerCase()
}

export function isZeroClientStateLostError(error: unknown): boolean {
  const msg = zeroTransportErrorText(error)
  if (!msg) return false
  return (
    msg.includes('clientnotfound') ||
    msg.includes('client not found') ||
    msg.includes('client state not found')
  )
}

export function isZeroMutationSchemaDriftError(error: unknown): boolean {
  if (!error || typeof error !== 'object') return false
  const zeroError = error as { kind?: unknown; message?: unknown; details?: unknown }
  if (zeroError.kind !== 'app') return false
  const msg = `${String(zeroError.message ?? '')} ${errorDetailsText(zeroError.details)}`.toLowerCase()
  return msg.includes('invalid key') && msg.includes('expected') && msg.includes('seq')
}

function errorDetailsText(details: unknown) {
  if (details === undefined) return ''
  try {
    return JSON.stringify(details)
  } catch {
    return String(details)
  }
}

// Zero owns its own socket + auto-reconnect, but it PAUSES retries in the `error`
// and `needs-auth` states. zero.connection.connect() resumes those paused states
// and refreshes the auth token — a harmless auth-only update when already
// connected, and what gets a phone that came back online out of a stuck Zero
// connection. Accessing `zero` throws before the provider has mounted a real
// client (native boot / no daemon configured yet), so guard it: there's nothing
// to kick in that case, and the freshly-mounted client auto-connects anyway.
export function kickZeroReconnect(config: { baseUrl: string; token?: string; pin?: string }) {
  if (requestZeroReconnect()) return
  try {
    const auth = zeroAuthTokenForConnection(config)
    void zero.connection.connect(auth ? { auth } : undefined).catch(() => {})
  } catch {
    // zero provider not initialized yet — nothing to reconnect.
  }
}

// zero transport churn is not actionable for the user. app/permission mutation
// failures still surface because limesync normalizes those as kind='app'.
export function isBenignZeroTransportError(error: unknown): boolean {
  const msg = zeroTransportErrorText(error)
  if (!msg) return false
  return (
    msg.includes('rehome') ||
    msg.includes('reconnect required') ||
    msg.includes('connection_closed') ||
    msg.includes('connection_destroyed') ||
    msg.includes('connection closed') ||
    msg.includes('zero was explicitly closed') ||
    // ClientNotFound (zero-cache evicted our client group during the orez cascade)
    // is now SELF-HEALING: ProvideZero's onClientStateNotFound re-mints the client
    // in place (drop local state → fresh client → reconnect). Surfacing it as a
    // persistent banner left a scary "ClientNotFound" error on screen even after
    // recovery; suppress it so the re-mint heals it silently.
    msg.includes('clientnotfound') ||
    msg.includes('client not found') ||
    msg.includes('client state not found')
  )
}
