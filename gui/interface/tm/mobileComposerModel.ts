import type { ConnectionStatus } from '~/features/tm/types'
import type { SessionRow } from '~/features/tm/zeroSchema'
import type { GesturePlan } from 'one'
import { isLive, isWorker } from '~/features/tm/sessionView'
import { TEXTAREA_LINE_HEIGHT } from './composerModel'

export type MobileComposerGesture = GesturePlan

// the composer-relevant controls, derived from the row (no daemon `controls`
// object). send/command/answer don't depend on the local machine id (only
// `terminal` does, which the composer never uses), so they're pure row functions.
function canSend(session: SessionRow | undefined): boolean {
  return !!session && isLive(session) && isWorker(session)
}
function canCommand(session: SessionRow | undefined): boolean {
  return canSend(session) && session?.runner_mode === 'control'
}

// shared id linking the composer's text input to keyboard-controller's ios
// input-accessory offset area. textInputNativeID must equal the input nativeID.
export const COMPOSER_INPUT_NATIVE_ID = 'team-machine-composer-input'

// rightward composer/screen pulls share one navigation contract. history only
// wins once the finger is clearly travelling sideways: a thumb reaching down to
// dismiss the keyboard naturally traces a diagonal, and a shallow horizontal
// offset must not steal that vertical gesture.
export const MOBILE_COMPOSER_BACK_ACTIVATE_OFFSET = 16
export const MOBILE_COMPOSER_HORIZONTAL_DIRECTION_RATIO = 1.5
export const MOBILE_COMPOSER_BACK_THRESHOLD = 60
export const MOBILE_COMPOSER_BACK_VELOCITY_THRESHOLD = 350
export const MOBILE_COMPOSER_BACK_VISUAL_RESISTANCE = 0.5

// input height is native-driven by a multiline TextInput with min/max bounds. no
// character-width estimate is used: proportional fonts make any such estimate
// wrong. these padding constants are still needed for the TextInput style and
// for the single→multi-line style switch threshold.
export const MOBILE_TEXTAREA_PADDING_TOP = 4
export const MOBILE_TEXTAREA_SINGLE_BOTTOM_PADDING = 4
export const MOBILE_TEXTAREA_MULTILINE_BOTTOM_PADDING = 10
// the expanded glass card centers one line in its 38pt row and keeps that
// padding at every line count, so a new line only ever adds its own height.
export const MOBILE_TEXTAREA_GLASS_PADDING = 9
export const MOBILE_TEXTAREA_MIN_HEIGHT =
  TEXTAREA_LINE_HEIGHT + MOBILE_TEXTAREA_PADDING_TOP + MOBILE_TEXTAREA_SINGLE_BOTTOM_PADDING
// any height under ~two lines still reads as one visual line.
export const MOBILE_TEXTAREA_SINGLE_LINE_MAX_HEIGHT = MOBILE_TEXTAREA_MIN_HEIGHT + TEXTAREA_LINE_HEIGHT
// grow with content, then stop. past this the input scrolls instead of covering
// the chat. four lines is the cap we actually want on a phone.
export const MOBILE_TEXTAREA_MAX_LINES = 4
export const MOBILE_TEXTAREA_MAX_HEIGHT =
  TEXTAREA_LINE_HEIGHT * MOBILE_TEXTAREA_MAX_LINES
  + MOBILE_TEXTAREA_PADDING_TOP
  + MOBILE_TEXTAREA_MULTILINE_BOTTOM_PADDING

export function clampTextAreaHeight(height: number, maxHeight: number) {
  return Math.max(MOBILE_TEXTAREA_MIN_HEIGHT, Math.min(Math.ceil(height), maxHeight))
}

export const MOBILE_SEND_SWIPE_THRESHOLD = 80
export const MOBILE_SEND_SWIPE_START_THRESHOLD = 2
export const MOBILE_SEND_SWIPE_MAX_VERTICAL = 30
export const MOBILE_SEND_SWIPE_MAX_PULL = 72
export const MOBILE_SEND_SWIPE_VISUAL_RESISTANCE = 2

// the send button sits at the right edge of the composer; the user pulls it LEFT
// (into the row, toward the text) to open the focused chat/terminal. all the swipe
// math is therefore in terms of a NEGATIVE translationX — a leftward drag. a rightward
// drag never claims, so it can't swallow a send tap.
export function mobileComposerSendSwipeShouldClaim({
  dx,
  dy,
}: {
  dx: number
  dy: number
}) {
  return dx < -MOBILE_SEND_SWIPE_START_THRESHOLD && Math.abs(dy) < MOBILE_SEND_SWIPE_MAX_VERTICAL
}

export function mobileComposerSendSwipeShouldNavigate({
  dx,
  dy,
}: {
  dx: number
  dy: number
}) {
  return dx <= -MOBILE_SEND_SWIPE_THRESHOLD && Math.abs(dy) < MOBILE_SEND_SWIPE_MAX_VERTICAL
}

export function mobileComposerSendSwipeOffset(dx: number) {
  // only leftward drags pull the button; rightward does nothing. bounded with
  // exponential resistance so a long pull never runs the button off-screen.
  if (dx >= 0) return 0
  return -(MOBILE_SEND_SWIPE_MAX_PULL / MOBILE_SEND_SWIPE_VISUAL_RESISTANCE) *
    (1 - Math.exp(dx / MOBILE_SEND_SWIPE_MAX_PULL))
}

export function mobileComposerSendSwipeReleaseAction({
  dx,
  dy,
  canSubmit,
}: {
  dx: number
  dy: number
  canSubmit: boolean
}): 'navigate' | 'submit' | 'none' {
  if (mobileComposerSendSwipeShouldNavigate({ dx, dy })) return 'navigate'
  if (canSubmit && mobileComposerSendSwipeShouldClaim({ dx, dy })) return 'submit'
  return 'none'
}

export type MobileComposerMode = 'Answer' | 'Command' | 'Send'

export type AttachSource = 'photos' | 'files'

export function mobileComposerMode(session: SessionRow | undefined, draft: string): MobileComposerMode {
  if (session?.awaiting_answer) return 'Answer'
  if (session && draft.startsWith('/') && canCommand(session)) return 'Command'
  return 'Send'
}

export function mobileComposerExactInput(session: SessionRow | undefined, draft: string) {
  return session?.runner_mode === 'terminal' || draft.trimStart().startsWith('/')
}

// NEVER feed this into a React `key`. These traits flip mid-draft — the instant the
// user types a leading "/" a chat session becomes exact — and keying the TextInput on
// them remounts it, which resigns first responder and drops the keyboard on the very
// first keystroke of every slash command (the bug: "i type / and it closes the
// keyboard every time"). No remount is needed: RN applies autocapitalizationType /
// autocorrectionType / spellCheckingType straight onto the live UITextView on prop
// change (RCTTextInputComponentView.mm updateProps), so passing them as plain props
// switches the traits with the keyboard still up.
export function mobileComposerTextInputBehavior(session: SessionRow | undefined, draft: string) {
  const exact = mobileComposerExactInput(session, draft)
  return {
    autoCapitalize: exact ? 'none' as const : 'sentences' as const,
    autoCorrect: !exact,
    spellCheck: !exact,
  }
}

export function mobileComposerControlAvailable(session: SessionRow | undefined, mode: MobileComposerMode) {
  if (session?.harness === 'shell') return false
  // a plain message hits the daemon's safe_send, which gates on the LIVE control
  // socket (the documented source of truth), not the Zero row's state/kind — those
  // columns are a lagging projection that can read exited/non-live for a beat
  // (right after spawn, or on any flap) while the socket is up. gating Send on
  // canSend(session) here silently dropped messages the daemon — and the terminal,
  // which only checks its own ws — would happily accept (the bug: typed a message
  // into a fresh chat, hit send, nothing happened, but the same text sent fine via
  // the terminal). so Send is always available; the daemon returns a clean Offline
  // if the socket truly isn't reachable. Answer/Command stay gated because those
  // ARE daemon-enforced semantics (awaiting-answer state; slash-command harness).
  if (mode === 'Send') return true
  if (!session) return true
  if (mode === 'Answer') return !!session.awaiting_answer
  if (mode === 'Command') return canCommand(session)
  return true
}

export function mobileComposerPlaceholder({
  connectionStatus,
  hasSendTarget,
  session,
  textControlAvailable,
  mode,
}: {
  connectionStatus: ConnectionStatus
  hasSendTarget: boolean
  session?: SessionRow
  textControlAvailable: boolean
  mode: MobileComposerMode
}) {
  if (!hasSendTarget) return 'Select a session'
  if (connectionStatus === 'fixture') return 'Demo mode - sending is disabled'
  if (!session) return 'Message the agent...'
  if (session.harness === 'shell') return 'Use the terminal to run commands'
  if (!textControlAvailable) {
    if (mode === 'Answer') return "This session isn't accepting answers"
    if (mode === 'Command') return "This session isn't accepting commands"
    return "This session isn't accepting messages"
  }
  if (session.awaiting_answer) return 'Answer the agent...'
  return 'Message the agent...'
}

// why a Send press with content did nothing — surfaced as a controlError + error
// haptic instead of the old silent no-op (a dropped coordinator target once made
// the send button look live while every tap silently discarded the message).
// undefined means "stay silent": no content to lose, or a send already in flight.
export function mobileComposerBlockedSendReason({
  hasContent,
  hasSendTarget,
  connectionStatus,
  sending,
  textControlAvailable,
  mode,
}: {
  hasContent: boolean
  hasSendTarget: boolean
  connectionStatus: ConnectionStatus
  sending: boolean
  textControlAvailable: boolean
  mode: MobileComposerMode
}): string | undefined {
  if (!hasContent || sending) return undefined
  if (!hasSendTarget) return 'No session selected to send to'
  if (connectionStatus === 'fixture') return 'Demo mode - sending is disabled'
  if (!textControlAvailable) {
    if (mode === 'Answer') return "This session isn't accepting answers"
    if (mode === 'Command') return "This session isn't accepting commands"
    return "This session isn't accepting messages"
  }
  return 'Message not sent'
}

export type PlusMenuNewSessionTarget =
  | { kind: 'sheet' }
  | { kind: 'item'; id: string }

// the composer "+" menu's New Session always opens the full create sheet
// (machine picker, provider, model, effort) when one is available; firing a
// sibling id instead opened the sibling sheet scoped to the current workspace.
// without a sheet it fires the first launchable workspace target, the same id
// the send button's target list sends.
export function plusMenuNewSessionTarget(
  hasCreateSheet: boolean,
  items: readonly { id: string; disabled?: boolean }[] | undefined
): PlusMenuNewSessionTarget | undefined {
  if (hasCreateSheet) return { kind: 'sheet' }
  const id = items?.find((item) => !item.disabled)?.id
  return id === undefined ? undefined : { kind: 'item', id }
}
