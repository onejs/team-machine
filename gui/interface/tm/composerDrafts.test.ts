import type { Attachment } from './composerModel'
import {
  getComposerDraft,
  isPersistableDraft,
  shouldRestorePersistedDraft,
  shouldRetryHydration,
  stashComposerDraft,
  subscribeComposerDraft,
} from './composerDrafts'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

const sessionId = 'composer-drafts-test-session'
const otherSessionId = 'composer-drafts-test-other'
let firstNotifications = 0
let secondNotifications = 0
let otherNotifications = 0
let firstSeenDraft = ''
let secondSeenDraft = ''

const unsubscribeFirst = subscribeComposerDraft(sessionId, () => {
  firstNotifications += 1
  firstSeenDraft = getComposerDraft(sessionId).draft
})
const unsubscribeSecond = subscribeComposerDraft(sessionId, () => {
  secondNotifications += 1
  secondSeenDraft = getComposerDraft(sessionId).draft
})
const unsubscribeOther = subscribeComposerDraft(otherSessionId, () => {
  otherNotifications += 1
})

const attachments: Attachment[] = [{ kind: 'file', path: '/tmp/one.txt' }]
stashComposerDraft(sessionId, { draft: 'from first composer', attachments })

assert(firstNotifications === 1, 'first composer subscriber notified')
assert(secondNotifications === 1, 'second composer subscriber notified')
assert(firstSeenDraft === 'from first composer', 'first subscriber sees latest draft')
assert(secondSeenDraft === 'from first composer', 'second subscriber sees latest draft')
assert(getComposerDraft(sessionId).attachments === attachments, 'attachments preserved in snapshot')
assert(otherNotifications === 0, 'other session subscriber not notified')

unsubscribeFirst()
stashComposerDraft(sessionId, { draft: 'from second composer', attachments: [] })

assert(firstNotifications === 1, 'unsubscribed composer not notified again')
assert(secondNotifications === 2, 'remaining composer subscriber notified again')
assert(secondSeenDraft === 'from second composer', 'remaining subscriber sees newer draft')

stashComposerDraft(sessionId, {
  draft: 'spoken draft',
  attachments: [],
  dictatedViaVoice: true,
})
assert(getComposerDraft(sessionId).dictatedViaVoice === true, 'voice metadata is preserved for non-empty drafts')

stashComposerDraft(sessionId, {
  draft: '',
  attachments: [],
  dictatedViaVoice: true,
})
assert(getComposerDraft(sessionId).dictatedViaVoice === false, 'voice metadata clears when the draft is empty')

unsubscribeSecond()
unsubscribeOther()

// --- durable-persistence decision contract (pure; the sqlite round-trip itself is
// validated on-device per the mobile HARD RULE, not here) ---

// a draft is worth persisting iff it has real text or attachments — an empty or
// whitespace-only draft (sent/cleared) must be removed from durable storage so it
// can't resurrect a just-sent message after a relaunch.
assert(isPersistableDraft({ draft: 'hello', attachments: [] }), 'text draft is persistable')
assert(
  isPersistableDraft({ draft: '', attachments: [{ kind: 'file', path: '/tmp/a.txt' }] }),
  'attachment-only draft is persistable'
)
assert(!isPersistableDraft({ draft: '   ', attachments: [] }), 'whitespace-only draft is not persistable')
assert(!isPersistableDraft({ draft: '', attachments: [] }), 'empty draft is not persistable')

// hydration must NEVER clobber a session the user already started typing this
// launch (live value wins over stale disk), and never restores an empty draft.
const persistable: Attachment[] = []
assert(
  shouldRestorePersistedDraft(false, { draft: 'unsent thoughts', attachments: persistable }),
  'untouched session restores a persistable draft'
)
assert(
  !shouldRestorePersistedDraft(true, { draft: 'unsent thoughts', attachments: persistable }),
  'a session the user already touched is NOT overwritten by disk'
)
assert(
  !shouldRestorePersistedDraft(false, { draft: '', attachments: persistable }),
  'an empty persisted draft is never restored'
)

// hydration-retry contract: a failed read must reschedule when a mount overlapped
// the in-flight read (retryRequested) or a composer is mounted waiting, but stop
// once hydrated or after the attempt cap (so a broken store can't loop forever).
const RETRY_BASE = { hydrated: false, attempts: 1, maxAttempts: 5, retryRequested: false, listenerCount: 0 }
assert(
  shouldRetryHydration({ ...RETRY_BASE, retryRequested: true }),
  'retry when a mount overlapped the in-flight read (dropped trigger)'
)
assert(
  shouldRetryHydration({ ...RETRY_BASE, listenerCount: 1 }),
  'retry when a composer is mounted waiting for its draft'
)
assert(
  !shouldRetryHydration({ ...RETRY_BASE }),
  'no retry when nothing is waiting and no drop occurred'
)
assert(
  !shouldRetryHydration({ ...RETRY_BASE, hydrated: true, listenerCount: 1 }),
  'never retry once hydrated'
)
assert(
  !shouldRetryHydration({ ...RETRY_BASE, attempts: 5, listenerCount: 1 }),
  'stop retrying at the attempt cap so a broken store cannot loop'
)

console.log('composerDrafts.test passed')
