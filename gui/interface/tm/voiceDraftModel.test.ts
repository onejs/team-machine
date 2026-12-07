import { strict as assert } from 'node:assert'
import {
  appendVoiceTranscript,
  applyVoiceCaptureAgentTap,
  applyVoiceCaptureManualEdit,
  applyVoiceCaptureTranscript,
  createVoiceCaptureSession,
  removeVoiceTranscript,
  revertVoiceCaptureDoubleTap,
  sliceTranscriptAfterCheckpoint,
} from './voiceDraftModel'

// Restored live-streaming contract: interim transcripts render onto the FIXED
// recording-start base, so a growing transcript REPLACES the previous interim
// (`base + transcript`) rather than accumulating. This is the real-time display
// the redesign dropped. Text typed while dictating is overwritten by the stream
// — the intended, restored pre-redesign behavior.
const base = 'typed before dictation'
assert.equal(
  appendVoiceTranscript(base, 'hello'),
  'typed before dictation hello',
  'first interim renders onto the base'
)
assert.equal(
  appendVoiceTranscript(base, 'hello world'),
  'typed before dictation hello world',
  'a growing interim replaces the prior one (fixed base, not accumulated)'
)
assert.equal(
  appendVoiceTranscript('', 'first dictated words'),
  'first dictated words',
  'voice-only input has no leading whitespace'
)
assert.equal(
  appendVoiceTranscript('kept', ''),
  'kept',
  'an empty transcript leaves the base untouched'
)
assert.equal(
  removeVoiceTranscript(
    'typed before dictation hello world',
    'typed before dictation',
    'typed before dictation hello world'
  ),
  'typed before dictation',
  'clearing a stopped recording restores the exact pre-recording draft'
)
assert.equal(
  removeVoiceTranscript(
    'typed before dictation hello world plus a later edit',
    'typed before dictation',
    'typed before dictation hello world'
  ),
  'typed before dictation plus a later edit',
  'clearing removes the recording while preserving text appended after it stopped'
)
assert.equal(
  removeVoiceTranscript(
    'the user rewrote the result',
    'typed before dictation',
    'typed before dictation hello world'
  ),
  'the user rewrote the result',
  'clearing never guesses when the stopped transcript is no longer present'
)

assert.equal(
  sliceTranscriptAfterCheckpoint('Check with, the build lead!', 'check with'),
  'the build lead!',
  'slices cumulative STT transcript after the checkpoint words even when punctuation/case changes'
)
assert.equal(
  sliceTranscriptAfterCheckpoint('Check with.', 'check with'),
  '',
  'returns empty string when STT only punctuates already-consumed words'
)

{
  const session = createVoiceCaptureSession('s-coord', '')
  let draft = applyVoiceCaptureTranscript(session, 'please ask')
  assert.equal(draft, 'please ask')

  const tap1 = applyVoiceCaptureAgentTap(session, draft, 'r105958')
  assert.equal(tap1.action, 'inserted')
  assert.equal(tap1.draft, 'please ask [ID: r105958]')
  draft = tap1.draft

  // STT emits a punctuation refinement on the already-spoken words before new speech
  draft = applyVoiceCaptureTranscript(session, 'Please ask.')
  assert.equal(draft, 'please ask [ID: r105958]', 'punctuation refinement does not overwrite inserted agent id')

  // Continuing to talk goes past the inserted agent id
  draft = applyVoiceCaptureTranscript(session, 'Please ask. to check the build')
  assert.equal(
    draft,
    'please ask [ID: r105958] to check the build',
    'new speech continues after the inserted agent id'
  )

  // Tapping another agent after more speech inserts the second agent id rather than undoing the first
  const tap2 = applyVoiceCaptureAgentTap(session, draft, 'p95264')
  assert.equal(tap2.action, 'inserted')
  assert.equal(tap2.draft, 'please ask [ID: r105958] to check the build [ID: p95264]')
  draft = tap2.draft

  // Tapping again when the last action was a tap undoes the last insert
  const tap3 = applyVoiceCaptureAgentTap(session, draft, 'p95264')
  assert.equal(tap3.action, 'undone')
  assert.equal(tap3.draft, 'please ask [ID: r105958] to check the build')
  draft = tap3.draft

  // Continuing to speak after undo appends onto the restored draft
  draft = applyVoiceCaptureTranscript(session, 'Please ask. to check the build right now')
  assert.equal(draft, 'please ask [ID: r105958] to check the build right now')
}

{
  // Double-tap reverts the single-tap action from the first tap of the double-tap
  const session = createVoiceCaptureSession('s-coord', 'initial')
  let draft = applyVoiceCaptureTranscript(session, 'hello')
  assert.equal(draft, 'initial hello')

  const firstTap = applyVoiceCaptureAgentTap(session, draft, 's-other')
  assert.equal(firstTap.draft, 'initial hello [ID: s-other]')
  draft = firstTap.draft

  const reverted = revertVoiceCaptureDoubleTap(session)
  assert.equal(reverted, 'initial hello', 'double-tap restores exact draft before tap 1')
  draft = reverted!

  draft = applyVoiceCaptureTranscript(session, 'hello world')
  assert.equal(draft, 'initial hello world', 'speech after double-tap continues cleanly')
}

{
  // Manual edit after a tap clears tap-undo and rebases subsequent speech
  const session = createVoiceCaptureSession('s-coord', '')
  let draft = applyVoiceCaptureTranscript(session, 'talk to')
  draft = applyVoiceCaptureAgentTap(session, draft, 's-1').draft
  assert.equal(draft, 'talk to [ID: s-1]')

  applyVoiceCaptureManualEdit(session, 'talk to [ID: s-1] manually edited')
  draft = 'talk to [ID: s-1] manually edited'

  const nextTap = applyVoiceCaptureAgentTap(session, draft, 's-2')
  assert.equal(nextTap.action, 'inserted')
  assert.equal(nextTap.draft, 'talk to [ID: s-1] manually edited [ID: s-2]')
}

console.info('voice draft model tests passed')

