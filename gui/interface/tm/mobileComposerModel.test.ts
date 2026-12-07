import assert from 'node:assert/strict'
import { fakeSession } from '~/features/tm/testRows'
import { TEXTAREA_LINE_HEIGHT } from './composerModel'
import {
  MOBILE_TEXTAREA_MAX_HEIGHT,
  MOBILE_TEXTAREA_MIN_HEIGHT,
  MOBILE_TEXTAREA_SINGLE_LINE_MAX_HEIGHT,
  clampTextAreaHeight,
  mobileComposerBlockedSendReason,
  mobileComposerSendSwipeOffset,
  mobileComposerSendSwipeReleaseAction,
  mobileComposerSendSwipeShouldClaim,
  mobileComposerSendSwipeShouldNavigate,
  mobileComposerControlAvailable,
  mobileComposerExactInput,
  mobileComposerMode,
  mobileComposerPlaceholder,
  mobileComposerTextInputBehavior,
  plusMenuNewSessionTarget,
} from './mobileComposerModel'

const missingSessionMode = mobileComposerMode(undefined, 'hello')
assert.equal(missingSessionMode, 'Send')
assert.equal(
  mobileComposerControlAvailable(undefined, missingSessionMode),
  true,
  'free-form sends stay available when only the selected route id is known'
)
assert.equal(
  mobileComposerPlaceholder({
    connectionStatus: 'live',
    hasSendTarget: true,
    textControlAvailable: true,
    mode: missingSessionMode,
  }),
  'Message the agent...'
)
assert.equal(
  mobileComposerPlaceholder({
    connectionStatus: 'error',
    hasSendTarget: true,
    textControlAvailable: true,
    mode: missingSessionMode,
  }),
  'Message the agent...'
)
assert.equal(
  mobileComposerPlaceholder({
    connectionStatus: 'fixture',
    hasSendTarget: true,
    textControlAvailable: true,
    mode: missingSessionMode,
  }),
  'Demo mode - sending is disabled'
)

// a terminal runner does not accept slash commands, independently of its
// adapter or executable name, so '/status' falls back to a plain send.
const commandDisabled = fakeSession('s1', {
  harness: 'custom',
  runner_mode: 'terminal',
  state: 'running',
})
const slashMode = mobileComposerMode(commandDisabled, '/status')
assert.equal(slashMode, 'Send', 'slash text falls back to a regular send when commands are unavailable')
assert.equal(mobileComposerControlAvailable(commandDisabled, slashMode), true)

const answering = fakeSession('s2', { awaiting_answer: true, state: 'running' })
const answerMode = mobileComposerMode(answering, 'yes')
assert.equal(answerMode, 'Answer')
assert.equal(mobileComposerControlAvailable(answering, answerMode), true)

// the send action remains reachable in this state.
const stoppedSession = fakeSession('s5', { state: 'exited', exited_at_ms: 1 })
const sendMode = mobileComposerMode(stoppedSession, 'hello')
assert.equal(sendMode, 'Send')
assert.equal(
  mobileComposerControlAvailable(stoppedSession, sendMode),
  true,
  'a plain send stays available regardless of the lagging row state — the daemon socket is the real gate'
)

const workerSendEnabled = fakeSession('s6', { harness: 'claude', state: 'running' })
assert.equal(
  mobileComposerControlAvailable(workerSendEnabled, 'Send'),
  true,
  'live worker sessions must show the send button as enabled'
)

// a plain live worker row (default state) sends.
const sessionWithoutControls = fakeSession('s7')
assert.equal(
  mobileComposerControlAvailable(sessionWithoutControls, 'Send'),
  true,
  'a live worker row defaults to send enabled'
)

const chatSession = fakeSession('s3', { harness: 'custom', runner_mode: 'control' })
assert.equal(mobileComposerExactInput(chatSession, 'normal chat'), false)
assert.deepEqual(
  mobileComposerTextInputBehavior(chatSession, 'normal chat'),
  { autoCapitalize: 'sentences', autoCorrect: true, spellCheck: true },
  'normal chat should keep native autocorrect and sentence capitalization'
)
assert.equal(mobileComposerExactInput(chatSession, '/stop'), true)
assert.deepEqual(
  mobileComposerTextInputBehavior(chatSession, '/stop'),
  { autoCapitalize: 'none', autoCorrect: false, spellCheck: false },
  'slash commands must not be autocorrected or capitalized'
)

const terminalSession = fakeSession('s4', { harness: 'custom', runner_mode: 'terminal' })
assert.equal(mobileComposerExactInput(terminalSession, 'pwd'), true)
assert.deepEqual(
  mobileComposerTextInputBehavior(terminalSession, 'pwd'),
  { autoCapitalize: 'none', autoCorrect: false, spellCheck: false },
  'raw shell targets must keep exact input'
)

// the input auto-grows natively (multiline + minHeight/maxHeight, no explicit
// height); onLayout reads the rendered height only to flip single↔multi styling.
// verify the clamp utility (used to bound that read) and the styling threshold hold.
const HEIGHT_MAX = 400
assert.equal(clampTextAreaHeight(5, HEIGHT_MAX), MOBILE_TEXTAREA_MIN_HEIGHT, 'clamp floors at the one-line minimum')
assert.equal(clampTextAreaHeight(HEIGHT_MAX + 100, HEIGHT_MAX), HEIGHT_MAX, 'clamp ceilings at max height')
assert.equal(
  clampTextAreaHeight(800, MOBILE_TEXTAREA_MAX_HEIGHT),
  MOBILE_TEXTAREA_MAX_HEIGHT,
  'composer height stops at four lines'
)
assert.ok(
  MOBILE_TEXTAREA_MIN_HEIGHT < MOBILE_TEXTAREA_SINGLE_LINE_MAX_HEIGHT,
  'the single-line styling threshold is above the minimum height'
)

// the send button pulls LEFT (negative translationX) to open the focused chat.
assert.equal(
  mobileComposerSendSwipeShouldClaim({ dx: -1.9, dy: 0 }),
  false,
  'tiny movement must stay a normal press and not start the swipe responder'
)
assert.equal(
  mobileComposerSendSwipeShouldClaim({ dx: -10.1, dy: 0 }),
  true,
  'early leftward movement must claim so the send button visibly pulls'
)
assert.equal(
  mobileComposerSendSwipeShouldNavigate({ dx: -10.1, dy: 0 }),
  false,
  'small leftward send-button wiggles must not navigate'
)
assert.equal(
  mobileComposerSendSwipeShouldNavigate({ dx: -79.9, dy: 0 }),
  false,
  'the pre-navigation band must not claim and swallow send taps'
)
assert.equal(
  mobileComposerSendSwipeShouldNavigate({ dx: -80, dy: 0 }),
  true,
  'the send-button swipe threshold must navigate at 80px left'
)
assert.equal(
  mobileComposerSendSwipeShouldNavigate({ dx: -88, dy: 29 }),
  true,
  'mostly-horizontal leftward send-button swipes must navigate'
)
assert.equal(
  mobileComposerSendSwipeShouldNavigate({ dx: -88, dy: 30 }),
  false,
  'vertical movement at the guard threshold must not navigate'
)
assert.equal(
  mobileComposerSendSwipeShouldNavigate({ dx: 48, dy: 0 }),
  false,
  'rightward movement must not trigger the left-swipe navigation'
)
assert.equal(
  mobileComposerSendSwipeReleaseAction({ dx: -10.1, dy: 0, canSubmit: true }),
  'submit',
  'sub-threshold claimed pulls must submit instead of swallowing the tap'
)
assert.equal(
  mobileComposerSendSwipeReleaseAction({ dx: -10.1, dy: 0, canSubmit: false }),
  'none',
  'sub-threshold pulls must not submit when sending is disabled'
)
assert.equal(
  mobileComposerSendSwipeReleaseAction({ dx: -80, dy: 0, canSubmit: true }),
  'navigate',
  'threshold release must navigate instead of submitting'
)
assert.equal(
  mobileComposerSendSwipeOffset(20),
  0,
  'rightward drags must not move the send button'
)
assert.ok(
  mobileComposerSendSwipeOffset(-12) < 0 && mobileComposerSendSwipeOffset(-12) > -12,
  'send-button pull must visibly move left with resistance'
)
assert.ok(
  mobileComposerSendSwipeOffset(-80) > -25 && mobileComposerSendSwipeOffset(-80) < -23,
  'send-button visual pull must move about half as far at the navigation threshold'
)
assert.ok(
  mobileComposerSendSwipeOffset(-160) > -36,
  'send-button pull must stay bounded to the resisted visual range even for long drags'
)

// blocked-send reason: a Send press with content must never silently no-op.
assert.equal(
  mobileComposerBlockedSendReason({
    hasContent: true,
    hasSendTarget: false,
    connectionStatus: 'live',
    sending: false,
    textControlAvailable: true,
    mode: 'Send',
  }),
  'No session selected to send to',
  'a dropped send target must be named, not silently swallowed'
)
assert.equal(
  mobileComposerBlockedSendReason({
    hasContent: false,
    hasSendTarget: false,
    connectionStatus: 'live',
    sending: false,
    textControlAvailable: true,
    mode: 'Send',
  }),
  undefined,
  'no content to lose means stay silent'
)
assert.equal(
  mobileComposerBlockedSendReason({
    hasContent: true,
    hasSendTarget: true,
    connectionStatus: 'live',
    sending: true,
    textControlAvailable: true,
    mode: 'Send',
  }),
  undefined,
  'an in-flight send is not an error'
)
assert.equal(
  mobileComposerBlockedSendReason({
    hasContent: true,
    hasSendTarget: true,
    connectionStatus: 'fixture',
    sending: false,
    textControlAvailable: true,
    mode: 'Send',
  }),
  'Demo mode - sending is disabled'
)
assert.equal(
  mobileComposerBlockedSendReason({
    hasContent: true,
    hasSendTarget: true,
    connectionStatus: 'live',
    sending: false,
    textControlAvailable: false,
    mode: 'Answer',
  }),
  "This session isn't accepting answers"
)
assert.equal(
  mobileComposerBlockedSendReason({
    hasContent: true,
    hasSendTarget: true,
    connectionStatus: 'live',
    sending: false,
    textControlAvailable: true,
    mode: 'Send',
  }),
  'Message not sent',
  'unenumerated blocks still surface a generic failure'
)

assert.deepEqual(
  plusMenuNewSessionTarget(true, [{ id: 'workspace-a' }]),
  { kind: 'sheet' },
  'plus menu new session always opens the full create sheet when one is available'
)
assert.deepEqual(
  plusMenuNewSessionTarget(false, [
    { id: 'workspace-a', disabled: true },
    { id: 'workspace-b' },
  ]),
  { kind: 'item', id: 'workspace-b' },
  'without a sheet it fires the first launchable workspace target'
)
assert.equal(
  plusMenuNewSessionTarget(false, [{ id: 'workspace-a', disabled: true }]),
  undefined,
  'without a sheet and no launchable target the shortcut is dead'
)
assert.equal(plusMenuNewSessionTarget(false, []), undefined)
assert.equal(plusMenuNewSessionTarget(false, undefined), undefined)

console.log('mobileComposerModel.test passed')

const groupingShell = fakeSession('shell-group', { harness: 'shell', state: 'running' })
assert.equal(mobileComposerControlAvailable(groupingShell, 'Send'), false, 'shell grouping cannot receive ordinary chat')
