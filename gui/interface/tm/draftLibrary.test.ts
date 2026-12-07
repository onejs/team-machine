import {
  createLibraryDraft,
  saveComposerLibraryDraft,
  getComposerLibraryDraft,
  removeComposerLibraryDraft,
  deleteLibraryDraft,
  draftListTitle,
  draftSlug,
  getLibraryDraft,
  getRecentMessages,
  rememberRecentMessage,
  reconcileHydration,
  reconcileRecentMessages,
  updateLibraryDraftBody,
  type LibraryDraft,
  type RecentMessage,
} from './draftLibrary'

function assert(condition: unknown, message: string) {
  if (!condition) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

// --- slug from the first four words (the "as you type" draft title) ---
assert(draftSlug('') === '', 'empty body → empty slug')
assert(draftSlug('   \n\t ') === '', 'whitespace-only body → empty slug')
assert(draftSlug('hello') === 'hello', 'single word slug')
assert(
  draftSlug('fix the flaky login test now') === 'fix the flaky login',
  'slug is the first four words'
)
assert(
  draftSlug('  trim   collapse\tinner  whitespace  here ') === 'trim collapse inner whitespace',
  'slug trims ends and collapses inner whitespace'
)

assert(
  draftSlug('  one\u00a0two\nthree\tfour ' + 'later words '.repeat(2000)) === 'one two three four',
  'a long transcript keeps the same four-word title across unicode whitespace'
)

// --- draftListTitle: slug, or "Draft N" before any text ---
const emptyDraft: LibraryDraft = { id: 'x', seq: 7, slug: '', body: '', updatedAt: 0 }
assert(draftListTitle(emptyDraft) === 'Draft 7', 'a bodyless draft lists as "Draft N"')
assert(
  draftListTitle({ ...emptyDraft, slug: 'ship the release' }) === 'ship the release',
  'a draft with text lists by its slug'
)

// --- reducer contract: monotonic seq, slug recompute on edit, delete removes ---
const first = createLibraryDraft('')
const second = createLibraryDraft('write the changelog entry')
assert(second.seq === first.seq + 1, 'each new draft increments the seq')
assert(first.slug === '', 'a draft created from empty text has no slug')
assert(second.slug === 'write the changelog entry', 'a draft created with text gets a slug')

updateLibraryDraftBody(first.id, 'now it has some words')
assert(getLibraryDraft(first.id)?.body === 'now it has some words', 'body updates')
assert(getLibraryDraft(first.id)?.slug === 'now it has some', 'slug recomputes from the first four words on edit')

const seqBeforeDelete = second.seq
deleteLibraryDraft(second.id)
assert(getLibraryDraft(second.id) === undefined, 'a deleted draft is gone')

// a deleted draft's number is never reused — the label always increments.
const third = createLibraryDraft('another one')
assert(third.seq === seqBeforeDelete + 1, 'seq keeps climbing after a delete (never reused)')

// clean up so the test leaves no residue in the module singleton.
deleteLibraryDraft(first.id)
deleteLibraryDraft(third.id)

// --- reconcileHydration: the pre-hydration race the review flagged ---
// a draft created in memory BEFORE the async disk read finishes must never (a) drop a
// persisted draft, nor (b) reuse a "Draft N" number that disk already used.
const persistedLib = {
  seqCounter: 5,
  drafts: [
    { id: 'draft-old-a', seq: 4, slug: 'keep me a', body: 'keep me a', updatedAt: 100 },
    { id: 'draft-old-b', seq: 5, slug: 'keep me b', body: 'keep me b', updatedAt: 200 },
  ] as LibraryDraft[],
}
// a live draft created pre-hydration: session-unique id, but seq 1 (counter was still 0).
const preHydrationLive: LibraryDraft[] = [
  { id: 'draft-live-xyz-1', seq: 1, slug: 'made too early', body: 'made too early', updatedAt: 300 },
]
const reconciled = reconcileHydration(persistedLib, preHydrationLive)
// no persisted draft is dropped (the original data-loss bug).
assert(reconciled.drafts.length === 3, 'reconcile keeps both persisted drafts + the live one')
assert(
  reconciled.drafts.some((d) => d.id === 'draft-old-a') &&
    reconciled.drafts.some((d) => d.id === 'draft-old-b'),
  'persisted drafts survive a pre-hydration create'
)
const live = reconciled.drafts.find((d) => d.id === 'draft-live-xyz-1')!
// the live draft is renumbered to continue AFTER the persisted counter (monotonic).
assert(live.seq === 6, 'a pre-hydration draft is renumbered after the persisted counter (5 → 6)')
assert(live.id === 'draft-live-xyz-1', 'the renumber keeps the id stable so a bound composer survives')
assert(reconciled.seqCounter === 6, 'seqCounter continues from the renumbered max')

// with no live drafts (the normal restart path) the library is exactly what was on disk.
const noLive = reconcileHydration(persistedLib, [])
assert(noLive.drafts.length === 2 && noLive.seqCounter === 5, 'no pre-hydration drafts → disk restored verbatim')

// an empty disk + a pre-hydration draft numbers from 1 (first-ever use).
const freshDisk = reconcileHydration({ seqCounter: 0, drafts: [] }, [
  { id: 'draft-live-1', seq: 1, slug: '', body: '', updatedAt: 1 },
])
assert(freshDisk.drafts.length === 1 && freshDisk.drafts[0].seq === 1 && freshDisk.seqCounter === 1,
  'empty disk + one pre-hydration draft numbers from 1')

// --- recent sends: bounded local recovery cache, newest first ---
for (let i = 1; i <= 32; i++) rememberRecentMessage(`message ${i}`)
const recent = getRecentMessages()
assert(recent.length === 30, 'the local recent-send cache is bounded to 30 messages')
assert(recent[0].body === 'message 32', 'the newest attempted send is first')
assert(recent[29].body === 'message 3', 'the oldest retained send is the thirtieth newest')
const newestRecentId = recent[0].id
rememberRecentMessage(' message 32 ')
assert(
  getRecentMessages().length === 30 && getRecentMessages()[0].id === newestRecentId,
  'consecutive duplicate sends share one recent entry',
)
rememberRecentMessage('message 5', { sessionSlug: 'tm-one-design' })
assert(getRecentMessages()[0].body === 'message 5', 're-remembering an older message promotes it to the top')
assert(getRecentMessages()[0].sessionSlug === 'tm-one-design', 'a recent message keeps the chat it was sent to')
assert(
  getRecentMessages().filter((item) => item.body === 'message 5').length === 1,
  'promoting an existing recent message removes its earlier duplicate'
)
rememberRecentMessage('  keep cleared spaces  ', { preserveWhitespace: true })
assert(
  getRecentMessages()[0].body === '  keep cleared spaces  ',
  'cleared drafts preserve their whitespace in recent recovery'
)

const persistedRecent: RecentMessage[] = [
  { id: 'recent-disk', body: 'Read [file 1] before [image 2]', sentAt: 100 },
]
const liveRecent: RecentMessage[] = [
  { id: 'recent-live', body: 'sent while loading', sentAt: 200 },
]
const mergedRecent = reconcileRecentMessages(persistedRecent, liveRecent)
assert(
  mergedRecent.map((message) => message.id).join(',') === 'recent-live,recent-disk',
  'a send attempted before hydration is merged with the persisted cache'
)
rememberRecentMessage('Review the crash log [file 1]')
assert(
  getRecentMessages()[0]?.body === 'Review the crash log'
    && mergedRecent[1]?.body === 'Read before',
  'recent text and legacy entries cannot carry attachment markers into another draft',
)


// autosaved compose buffers have one recoverable entry per session.
saveComposerLibraryDraft('voice-a', 'first words')
const voiceA = getComposerLibraryDraft('voice-a')!
saveComposerLibraryDraft('voice-a', 'first words edited')
assert(getComposerLibraryDraft('voice-a')?.id === voiceA.id, 'interims update one autosaved entry')
saveComposerLibraryDraft('voice-b', 'other session')
assert(getComposerLibraryDraft('voice-b')?.body === 'other session', 'owners have separate drafts')
saveComposerLibraryDraft('voice-a', '')
assert(getComposerLibraryDraft('voice-a')?.body === 'first words edited', 'dismiss or optimistic empty cannot delete autosave')
removeComposerLibraryDraft('voice-a', 'first words')
assert(!!getComposerLibraryDraft('voice-a'), 'older send success cannot erase newer edits')
removeComposerLibraryDraft('voice-a', 'first words edited')
assert(!getComposerLibraryDraft('voice-a'), 'successful send removes the matching autosave')
const autosavedOnDisk: LibraryDraft = { id: 'disk-autosave', seq: 8, slug: 'old', body: 'old', updatedAt: 1, composerSessionId: 'restore-a' }
const autosavedLive: LibraryDraft = { id: 'live-autosave', seq: 1, slug: 'new', body: 'new', updatedAt: 2, composerSessionId: 'restore-a' }
const autosaveMerge = reconcileHydration({ drafts: [autosavedOnDisk], seqCounter: 8 }, [autosavedLive])
assert(autosaveMerge.drafts.length === 1 && autosaveMerge.drafts[0].body === 'new', 'hydration merges a live autosave with its owner entry')
assert(autosaveMerge.drafts[0].seq === 8, 'hydration retains the existing autosave number')

console.log('draftLibrary.test passed')
