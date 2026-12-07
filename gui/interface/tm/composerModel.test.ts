// Behavior tests for the pure composer helpers (text + attachments + submit
// gating + keyboard intent). These run on every keystroke in every shell, so a
// regression that lets the composer submit when it shouldn't (or refuses to
// when it should) is immediately visible.
// Run: bun interface/tm/composerModel.test.ts

import {
  VOICE_DICTATION_NOTE,
  appendVoiceDictationNote,
  attachmentMarker,
  assignAttachmentMarkers,
  canSubmitComposer,
  composerKeyIntent,
  composerTextEdit,
  extractInsertedImagePaths,
  imagePath,
  mergeComposerDrafts,
  messageWithAttachments,
  pathToFileUri,
  removeAttachmentMarker,
  textFromSubmitEvent,
  type Attachment,
  type ComposerSubmitState,
} from './composerModel'

let failures = 0
function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) console.log(`ok   ${name}`)
  else {
    failures++
    console.error(`FAIL ${name}`, detail ?? '')
  }
}

function file(path: string, marker?: string): Attachment {
  return { kind: 'file', path, marker }
}

function image(path: string, marker?: string): Attachment {
  return { kind: 'image', path, marker }
}

// ── messageWithAttachments: no attachments → text passthrough ────────────────
check('passthrough when no attachments', messageWithAttachments('hi', []) === 'hi')

// ── appendVoiceDictationNote: voice provenance is appended once ──────────────
check(
  'dictated voice note appends as a final paragraph',
  appendVoiceDictationNote('hello') === `hello\n\n${VOICE_DICTATION_NOTE}`
)
check(
  'dictated voice note trims trailing whitespace before appending',
  appendVoiceDictationNote('hello  \n') === `hello\n\n${VOICE_DICTATION_NOTE}`
)
check(
  'dictated voice note is not duplicated',
  appendVoiceDictationNote(`hello\n\n${VOICE_DICTATION_NOTE}`) === `hello\n\n${VOICE_DICTATION_NOTE}`
)
check('blank dictated text stays blank', appendVoiceDictationNote(' \n') === '')

// markers in text are expanded in place; unreferenced attachments are
// PREPENDED with a blank line of separation.
{
  const text = 'see [file 1] for context'
  const out = messageWithAttachments(text, [file('src/main.rs')])
  check(
    'in-text marker is replaced with marker + path',
    out === 'see [file 1] src/main.rs for context',
    out
  )
}

{
  // marker NOT referenced in text → prepend "marker path" block + blank line
  const out = messageWithAttachments('what about this?', [file('src/main.rs')])
  check(
    'unreferenced attachment is prepended with blank-line gap',
    out === '[file 1] src/main.rs\n\nwhat about this?',
    out
  )
}

{
  // empty text + unreferenced → just the attachment block, no leading newline
  const out = messageWithAttachments('', [file('a'), file('b')])
  check(
    'empty text + unreferenced: just the attachment block',
    out === '[file 1] a\n[file 2] b',
    out
  )
}

// ── imagePath: extension-based recognition ───────────────────────────────────
check('.png is image', imagePath('foo.png') === true)
check('.JPG (case-insensitive) is image', imagePath('foo.JPG') === true)
check('.webp is image', imagePath('foo.webp') === true)
check('.txt is NOT image', imagePath('foo.txt') === false)
check('no extension is NOT image', imagePath('foo') === false)
check('query string stripped before extension check', imagePath('foo.png?cache=1') === true)
check('hash stripped before extension check', imagePath('foo.jpg#frag') === true)

// ── attachmentMarker / assignAttachmentMarkers ───────────────────────────────
check('default file marker', attachmentMarker(file('x'), 0) === '[file 1]')
check('default image marker is image, not file', attachmentMarker(image('x'), 2) === '[image 3]')
check('explicit marker wins', attachmentMarker(file('x', '[custom]'), 0) === '[custom]')

{
  const assigned = assignAttachmentMarkers([file('a'), image('b')])
  check(
    'assignAttachmentMarkers fills missing markers',
    assigned[0].marker === '[file 1]' && assigned[1].marker === '[image 2]',
    assigned
  )
}
{
  const assigned = assignAttachmentMarkers([file('a', '[keep me]'), file('b')], 4)
  check(
    'assignAttachmentMarkers preserves explicit + uses startIndex for the rest',
    assigned[0].marker === '[keep me]' && assigned[1].marker === '[file 6]',
    assigned
  )
}
{
  // removing a middle attachment frees its array position while a later one
  // still holds that number, so a newly appended attachment must skip past it.
  const attached = assignAttachmentMarkers([image('a'), image('b'), image('c')])
  const kept = attached.filter((attachment) => attachment.path !== 'b')
  const assigned = assignAttachmentMarkers([...kept, image('d')])
  const markers = assigned.map((attachment) => attachment.marker)
  check(
    'assignAttachmentMarkers never reuses a marker held by a surviving attachment',
    new Set(markers).size === markers.length && assigned[2].marker === '[image 4]',
    markers
  )
}

// ── removeAttachmentMarker: also tightens whitespace it leaves behind ────────
{
  const out = removeAttachmentMarker('see [file 1] and the rest', '[file 1]')
  check('removes marker and collapses extra spaces', out === 'see and the rest', out)
}
check('no marker → text passthrough', removeAttachmentMarker('plain', undefined) === 'plain')
check('marker not present → passthrough', removeAttachmentMarker('plain', '[nope]') === 'plain')

// ── canSubmitComposer gating: must satisfy ALL four guards + non-empty content
const base: ComposerSubmitState = {
  connected: true,
  disabled: false,
  sending: false,
  textControlAvailable: true,
  text: 'hi',
  attachments: [],
}
check('all green + text → submit', canSubmitComposer(base) === true)
check('not connected → block', canSubmitComposer({ ...base, connected: false }) === false)
check('disabled → block', canSubmitComposer({ ...base, disabled: true }) === false)
check('sending → block', canSubmitComposer({ ...base, sending: true }) === false)
check(
  'text control unavailable → block',
  canSubmitComposer({ ...base, textControlAvailable: false }) === false
)
check('empty text + no attachments → block', canSubmitComposer({ ...base, text: '' }) === false)
check('empty text but attachments → submit', canSubmitComposer({ ...base, text: '', attachments: [file('a')] }) === true)
check('whitespace-only text + no attachments → block', canSubmitComposer({ ...base, text: '   \n' }) === false)

// ── composerKeyIntent: Esc blurs, Enter submits on web (no shift, not IME)
check('Escape → blur', composerKeyIntent({ key: 'Escape', web: true }) === 'blur')
check('web + Enter + no shift + not composing → submit',
  composerKeyIntent({ key: 'Enter', web: true, shiftKey: false, isComposing: false }) === 'submit')
check('Enter + shift → allow (newline)',
  composerKeyIntent({ key: 'Enter', web: true, shiftKey: true, isComposing: false }) === 'allow')
check('Enter while composing (IME open) → allow',
  composerKeyIntent({ key: 'Enter', web: true, shiftKey: false, isComposing: true }) === 'allow')
check('Enter on native (web=false) → allow', composerKeyIntent({ key: 'Enter', web: false }) === 'allow')
check('Enter on desktop (desktop=true) → allow', composerKeyIntent({ key: 'Enter', desktop: true }) === 'allow')
check('Shift+Enter on desktop (desktop=true) → allow', composerKeyIntent({ key: 'Enter', desktop: true, shiftKey: true }) === 'allow')
check('cmd+enter submits on native', composerKeyIntent({ key: 'Enter', web: false, metaKey: true }) === 'submit')
check('cmd+enter submits on desktop', composerKeyIntent({ key: 'Enter', desktop: true, metaKey: true }) === 'submit')
check('cmd+enter submits on web', composerKeyIntent({ key: 'Enter', web: true, metaKey: true }) === 'submit')
check('letter key → allow', composerKeyIntent({ key: 'a', web: true }) === 'allow')

// ── textFromSubmitEvent: accepts string OR a synthetic event-like shape ──────
check('string input passes through', textFromSubmitEvent('hi') === 'hi')
check('nativeEvent.text wins', textFromSubmitEvent({ nativeEvent: { text: 'from text' } }) === 'from text')
check('falls back to nativeEvent.value', textFromSubmitEvent({ nativeEvent: { value: 'from value' } }) === 'from value')
check('non-string event → undefined', textFromSubmitEvent({}) === undefined)
check('undefined → undefined', textFromSubmitEvent(undefined) === undefined)

// ── mergeComposerDrafts: deduplication, marker collision resolution, and draft joining ──
{
  const oldAtt = assignAttachmentMarkers([image('/old.jpg')])
  const freshAtt = assignAttachmentMarkers([image('/new.jpg')])
  const { mergedDraft, mergedAttachments } = mergeComposerDrafts(
    'old [image 1]',
    oldAtt,
    'new [image 1]',
    freshAtt
  )
  check('merged draft renumbers colliding marker in current text', mergedDraft === 'old [image 1]\nnew [image 2]')
  check('merged attachments has 2 distinct items', mergedAttachments.length === 2)
  check('first attachment retains marker [image 1]', mergedAttachments[0]?.marker === '[image 1]')
  check('second attachment gets renumbered to [image 2]', mergedAttachments[1]?.marker === '[image 2]')
  const expanded = messageWithAttachments(mergedDraft, mergedAttachments)
  check(
    'messageWithAttachments resolves both markers to their respective paths',
    expanded === 'old [image 1] /old.jpg\nnew [image 2] /new.jpg',
    expanded
  )
}

{
  // Deduplicate identical attachment keys
  const oldAtt = [image('/same.jpg', '[image 1]')]
  const freshAtt = [image('/same.jpg', '[image 1]'), image('/distinct.jpg', '[image 2]')]
  const { mergedDraft, mergedAttachments } = mergeComposerDrafts('prev', oldAtt, 'curr', freshAtt)
  check('deduplicates attachments sharing the same key', mergedAttachments.length === 2)
  check('merged draft joins lines cleanly', mergedDraft === 'prev\ncurr')
}

{
  // Remap duplicate attachment marker when current draft used a different marker number
  // e.g. previously numbered [image 2], but in current draft numbered [image 1]
  const oldAtt = [image('/img1.jpg', '[image 1]'), image('/duplicate.jpg', '[image 2]')]
  const freshAtt = [image('/duplicate.jpg', '[image 1]')]
  const { mergedDraft, mergedAttachments } = mergeComposerDrafts(
    'prev referencing [image 2]',
    oldAtt,
    'curr referencing [image 1]',
    freshAtt
  )
  check('deduplicates attachment and preserves length 2', mergedAttachments.length === 2)
  check('remaps [image 1] in current text to [image 2]', mergedDraft === 'prev referencing [image 2]\ncurr referencing [image 2]')
  const expanded = messageWithAttachments(mergedDraft, mergedAttachments)
  check(
    'both references expand to /duplicate.jpg without mismatch',
    expanded.includes('curr referencing [image 2] /duplicate.jpg') &&
      expanded.includes('prev referencing [image 2] /duplicate.jpg'),
    expanded
  )
}

{
  // Whitespace preservation: A failed send with no new draft preserves exact whitespace
  const raw = '  keep leading and trailing  \n'
  const { mergedDraft } = mergeComposerDrafts(raw, [], '', [])
  check('preserves leading and trailing whitespace exactly without trim', mergedDraft === raw, JSON.stringify(mergedDraft))
}

{
  // Reservation of unaffected fresh markers:
  // Previous has [image 1], fresh has [image 1] (collides) and [image 2] (unaffected).
  // Fresh [image 2] should be reserved so colliding fresh [image 1] gets [image 3],
  // avoiding a cascading collision that would make both resolve to [image 3].
  const prevAtt = [image('/img1.jpg', '[image 1]')]
  const freshAtt = [image('/img2.jpg', '[image 1]'), image('/img3.jpg', '[image 2]')]
  const { mergedDraft, mergedAttachments } = mergeComposerDrafts(
    'prev with [image 1]',
    prevAtt,
    'freshA with [image 1] and freshB with [image 2]',
    freshAtt
  )
  check('mergedAttachments has 3 distinct items', mergedAttachments.length === 3)
  const markers = mergedAttachments.map((a) => a.marker)
  check('markers contain [image 1], [image 3], [image 2]', markers.includes('[image 1]') && markers.includes('[image 3]') && markers.includes('[image 2]'), JSON.stringify(markers))
  check('mergedDraft replaces fresh [image 1] with [image 3] and keeps [image 2]', mergedDraft === 'prev with [image 1]\nfreshA with [image 3] and freshB with [image 2]', mergedDraft)
  const expanded = messageWithAttachments(mergedDraft, mergedAttachments)
  check('all 3 references resolve unambiguously to their distinct paths',
    expanded.includes('prev with [image 1] /img1.jpg') &&
    expanded.includes('freshA with [image 3] /img2.jpg') &&
    expanded.includes('freshB with [image 2] /img3.jpg'),
    expanded
  )
}

{
  const pasted = '日本語\n'.repeat(1_100)
  const previous = 'before selected after'
  const next = `before ${pasted} after`
  const edit = composerTextEdit(previous, next)
  check('large replacement extracts only pasted text', edit.inserted === pasted, edit)
  check('edit retains surrounding text', previous.slice(0, edit.start) + edit.inserted + previous.slice(edit.end) === next)
  const deletion = composerTextEdit('abc', 'ac')
  check('deletion has no inserted span', deletion.start === 1 && deletion.end === 2 && deletion.inserted === '')
  const typing = composerTextEdit('message', 'messages')
  check('typing inserts only the new character', typing.start === 7 && typing.end === 7 && typing.inserted === 's')
}

{
  // Mac drag-and-drop / pasted local image paths convert cleanly into attachments
  check(
    'pathToFileUri encodes spaces and special characters cleanly',
    pathToFileUri('/Users/alice/Desktop/CleanShot 2026-12-07 at 1.01.57 AM@2x.png') ===
      'file:///Users/alice/Desktop/CleanShot%202026-12-07%20at%201.01.57%20AM%402x.png',
  )
  const single = extractInsertedImagePaths('Check this ', 'Check this /Users/alice/Desktop/CleanShot 2026-12-07 at 1.01.57 AM@2x.png')
  check(
    'extracts unescaped Finder image path with spaces',
    single?.draft === 'Check this ' &&
      single.paths.length === 1 &&
      single.paths[0] === '/Users/alice/Desktop/CleanShot 2026-12-07 at 1.01.57 AM@2x.png',
    single,
  )
  const escaped = extractInsertedImagePaths('', '/Users/alice/Desktop/shot\\ 1.png /Users/alice/Desktop/shot\\ 2.jpg')
  check(
    'extracts multiple shell-escaped image paths on one line',
    escaped?.draft === '' &&
      escaped.paths.length === 2 &&
      escaped.paths[0] === '/Users/alice/Desktop/shot 1.png' &&
      escaped.paths[1] === '/Users/alice/Desktop/shot 2.jpg',
    escaped,
  )
  const fileUrl = extractInsertedImagePaths('Look: ', 'Look: file:///Users/alice/Desktop/CleanShot%201.png')
  check(
    'extracts file:// image URL',
    fileUrl?.draft === 'Look: ' && fileUrl.paths[0] === '/Users/alice/Desktop/CleanShot 1.png',
    fileUrl,
  )
  check(
    'ignores prose mentioning an image path',
    extractInsertedImagePaths('', 'See /Users/alice/Desktop/shot.png for details') === null,
  )
  check(
    'ignores non-image file path',
    extractInsertedImagePaths('', '/Users/alice/Desktop/notes.txt') === null,
  )
  check(
    'ignores single-character typing',
    extractInsertedImagePaths('/Users/alice/a.pn', '/Users/alice/a.png') === null,
  )
}

if (failures) {
  console.error(`${failures} failure(s)`)
  process.exit(1)
}
console.log('composerModel.test passed')
