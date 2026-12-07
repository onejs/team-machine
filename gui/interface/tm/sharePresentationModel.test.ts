import {
  AUTO_SHARE_PRESENTATION,
  shouldHoldAutoPipForComposer,
  shouldRecordAutoShareSuppressed,
  shouldSuppressAutoShare,
} from './sharePresentationModel'

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}

// Auto-opened shares are always the small docked PiP — never a full-screen
// takeover that covers the composer with small content floating inside.
assert(
  AUTO_SHARE_PRESENTATION === 'minimized',
  'an auto-opened share must come up as the small docked PiP, not full-screen'
)

assert(
  shouldSuppressAutoShare({ hasDraft: false, hasContent: false, voiceActive: false, engaged: false }) === false,
  'at rest, an auto-share opens'
)
assert(
  shouldSuppressAutoShare({ hasDraft: false, hasContent: false, voiceActive: false, engaged: true }) === false,
  'an empty focused composer still auto-opens'
)
assert(
  shouldSuppressAutoShare({ hasDraft: true, hasContent: false, voiceActive: false, engaged: true }) === true,
  'a typed draft defers the auto-open'
)
assert(
  shouldSuppressAutoShare({ hasDraft: false, hasContent: true, voiceActive: false, engaged: true }) === true,
  'an attachment defers the auto-open'
)
assert(
  shouldSuppressAutoShare({ hasDraft: false, hasContent: false, voiceActive: true, engaged: true }) === true,
  'an active recording defers the auto-open'
)

// an ask is a blocked agent, not FYI content: it opens even mid-composition.
const composing = { hasDraft: true, hasContent: true, voiceActive: false, engaged: true }
const idle = { hasDraft: false, hasContent: false, voiceActive: false, engaged: false }
assert(
  shouldHoldAutoPipForComposer(composing, true) === false,
  'an ask opens the pip even while the user is composing'
)
assert(
  shouldHoldAutoPipForComposer(idle, true) === false,
  'an ask opens the pip at rest'
)
assert(
  shouldHoldAutoPipForComposer(composing, false) === true,
  'shares without an ask still wait for the draft to end'
)
assert(
  shouldHoldAutoPipForComposer(idle, false) === false,
  'shares at rest still open'
)

let lastKey: string | null = null
let records = 0
for (let i = 0; i < 200; i++) {
  const decision = shouldRecordAutoShareSuppressed(lastKey, ['share-a', 'share-b'])
  lastKey = decision.key
  if (decision.record) records += 1
}
assert(records === 1, 'identical suppress ticks must record once, not once per effect')
const grown = shouldRecordAutoShareSuppressed(lastKey, ['share-a', 'share-b', 'share-c'])
assert(grown.record, 'a new deferred set still records')
assert(
  shouldRecordAutoShareSuppressed(grown.key, ['share-a', 'share-b', 'share-c']).record === false,
  'the current deferred set stays latched'
)

console.log('SHARE_PRESENTATION_MODEL_PASS')
