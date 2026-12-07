import { One } from 'one'
import type { ApiWsEvent } from '~/features/tm/api'
import { getConformanceScenario } from '~/features/tm/conformanceScenario'
import { FIXTURE_ONLY } from '~/features/tm/storeConfig'
import { openMobileChat } from '~/interface/tm/mobile/openMobileChat'
import { alertOrigin } from './alertOrigin'
import { showMobileAlertChip } from '~/interface/tm/mobile/MobileAlertChip'
import { isScreenCaptured } from './screenCaptured.native'

let subtlePlayer: ReturnType<typeof One.Audio.createPlayer> | undefined

async function playSubtleSound() {
  try {
    const player = subtlePlayer ??= One.Audio.createPlayer(
      new One.FileSystem.File(One.FileSystem.Paths.bundle, 'alert-subtle.wav').uri,
    )
    if (player.isLoaded && player.currentTime > 0) await player.seekTo(0)
    player.play()
  } catch {
    subtlePlayer = undefined
  }
}

// Resolves true only after Overview commits and consumes the requested chat.
// Navigation alone is not success: an unavailable session must remain retryable
// rather than marking a notification handled at an unrelated root screen.
function openSession(sessionId?: string | null): Promise<boolean> {
  if (!sessionId) return Promise.resolve(false)
  return openMobileChat(sessionId, { requireSession: true })
}

type AlertResponse = {
  identifier: string
  data: { source?: string; session_id?: string | null }
}

function alertResponse(response: {
  notification: { request: { identifier: string; content: { data: Record<string, unknown> } } }
}): AlertResponse {
  const { identifier, content } = response.notification.request
  return {
    identifier,
    data: {
      source: typeof content.data.source === 'string' ? content.data.source : undefined,
      session_id: typeof content.data.session_id === 'string' ? content.data.session_id : null,
    },
  }
}
type AlertResponseState = {
  handled: Set<string>
  opening: Map<string, Promise<void>>
  subscription?: { remove(): void }
}

const notificationState: AlertResponseState = ((globalThis as {
  __teamMachineAlertResponses?: AlertResponseState
}).__teamMachineAlertResponses ??= { handled: new Set(), opening: new Map() })

// initial-response reads and live callbacks can see the same tap concurrently.
// retain the pending native response until overview consumes the exact chat intent.
function handleNotificationResponse(response: AlertResponse): Promise<void> {
  if (response.data.source !== 'team-machine-alert') return Promise.resolve()
  const id = response.identifier
  if (notificationState.handled.has(id)) {
    One.Notifications.acknowledgeResponse(id)
    return Promise.resolve()
  }
  const opening = notificationState.opening.get(id)
  if (opening) return opening
  const pending = openSession(response.data.session_id).then((navigated) => {
    if (navigated) {
      notificationState.handled.add(id)
      One.Notifications.acknowledgeResponse(id)
    }
  }).finally(() => notificationState.opening.delete(id))
  notificationState.opening.set(id, pending)
  return pending
}

// fast refresh must replace its listener rather than accumulating navigations.
notificationState.subscription?.remove()
notificationState.subscription = One.Notifications.addResponseReceivedListener((response) => {
  void handleNotificationResponse(alertResponse(response))
})

// the native launch subscriber retains taps received before javascript exists.
// called by the mounted root; failed chat consumption leaves the tap available.
export async function consumeInitialAlertNotification() {
  await Promise.all(One.Notifications.getPendingResponses().map((response) =>
    handleNotificationResponse(alertResponse(response))
  ))
}

async function primeNotificationPermission(): Promise<void> {
  if (getConformanceScenario() || FIXTURE_ONLY) return
  const permission = await One.Notifications.getPermissions()
  if (permission.status === 'undetermined' && One.AppState.current() === 'active') {
    await One.Notifications.requestPermissions({ ios: { allowAlert: true, allowSound: true, allowBadge: false } })
  }
}

async function deliverSystemNotification(
  title: string,
  message: string,
  origin: { id?: string | null; text?: string },
) {
  if (getConformanceScenario() || FIXTURE_ONLY) return
  // native delivery checks authorization without ever prompting in the background.
  if (!(await One.Notifications.getPermissions()).granted) return
  await One.Notifications.schedule({
    content: {
      title,
      subtitle: origin.text ?? '',
      body: message,
      soundName: 'alert-strong.wav',
      data: { source: 'team-machine-alert', ...(origin.id ? { session_id: origin.id } : {}) },
    },
    trigger: null,
  })
}

const ALERT_HAPTIC_FALLBACK_MS = 2_000
const pendingItemHaptics = new Map<string, ReturnType<typeof setTimeout>>()

function deferItemAlertHaptic(itemId: string) {
  const existing = pendingItemHaptics.get(itemId)
  if (existing) clearTimeout(existing)
  // if ShareAutoPipBridge deals this item into the PiP within the window, it
  // claims and fires the haptic in sync with the card opening. otherwise (e.g.
  // auto_open=false, already-read update, or failed seen hydration) this
  // fallback guarantees no foreground alert goes silent.
  pendingItemHaptics.set(
    itemId,
    setTimeout(() => {
      pendingItemHaptics.delete(itemId)
      if (One.AppState.current() === 'active' && !isScreenCaptured()) {
        void One.Haptics.impact('soft')
      }
    }, ALERT_HAPTIC_FALLBACK_MS),
  )
}

export function consumePendingItemAlertHaptic(ids: readonly (string | undefined)[]): boolean {
  let matched = false
  for (const id of ids) {
    if (!id) continue
    const timer = pendingItemHaptics.get(id)
    if (!timer) continue
    clearTimeout(timer)
    pendingItemHaptics.delete(id)
    matched = true
  }
  return matched
}

export function handleTeamMachineAlertFrame(frame: ApiWsEvent) {
  if (!('type' in frame) || frame.type !== 'alert') return
  // frame is now narrowed to the generated WsEvent alert member, which carries
  // the session fields (regenerated from the Rust schema).
  const alert = frame

  const sessionId = alert.session_id ?? undefined
  // machine included: a fleet-loop probe or supervisor has no session at all,
  // and the machine is then the only thing that names the sender.
  const origin = alertOrigin(alert)
  // Dedup: show exactly one surface. Foreground → the in-app banner only;
  // backgrounded → the OS notification only. Never both at once.
  const active = One.AppState.current() === 'active'

  if (active) {
    // a share or question opens in the pip, which is the one surface for it.
    // defer its haptic briefly so ShareAutoPipBridge fires it on the exact
    // frame the pip deals the card, with a fallback timer if nothing deals it.
    if (alert.item_id) {
      deferItemAlertHaptic(alert.item_id)
      void primeNotificationPermission()
      return
    }
    if (!isScreenCaptured()) showMobileAlertChip({
      title: alert.title,
      message: alert.message,
      tier: alert.tier,
      origin: origin || undefined,
      sessionId,
      onPress: sessionId ? () => openSession(sessionId) : undefined,
    })

    if (alert.tier === 'strong') {
      void One.Haptics.impact('soft')
      // prime notification permission now, while foregrounded, so a later
      // backgrounded strong alert can actually deliver its OS notification.
      // only prompts once (when undetermined), so calling it on every foreground
      // strong alert is a no-op after the first.
      void primeNotificationPermission()
    } else {
      void playSubtleSound()
      void One.Haptics.impact('soft')
    }
    return
  }

  // backgrounded: only strong alerts escalate to a system notification; subtle
  // alerts are in-app by design and stay silent when the app is not on screen.
  if (alert.tier === 'strong') {
    void deliverSystemNotification(alert.title, alert.message, { id: sessionId, text: origin })
  }
}
