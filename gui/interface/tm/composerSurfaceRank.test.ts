import { selectComposerSurface, topSurface, type RankableComposerSurface } from './composerSurfaceRank'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`COMPOSER_RANK_FAIL ${message}`)
    process.exit(1)
  }
}

function surface(overrides: Partial<RankableComposerSurface> & { order: number }): RankableComposerSurface {
  return { active: true, id: `surface-${overrides.order}`, ...overrides }
}

// the three real registrants: the overview band (home), the floating voice
// overlay (dictation retargets the band in place), the pip reply field (an
// expanded card brings its own composer).
const overview = (order: number, voiceActive = false, sessionId = 'session-a') =>
  surface({ order, priority: 0, voiceActive, sessionId })
const voiceOverlay = (order: number, voiceActive = true, sessionId = 'session-a') =>
  surface({ order, priority: 100, overlay: true, voiceActive, sessionId })
const pipReply = (order: number, voiceActive = false, sessionId = 'session-a') =>
  surface({ order, priority: 100, overlay: true, placed: true, voiceActive, sessionId })

// opening a card mid-dictation must not steal the composer: the voice hook
// stops the recording on a session/owner change.
// the steal direction: voice registered first (recording), card opened after.
{
  const voice = voiceOverlay(1)
  const reply = pipReply(2)
  assert(topSurface({ voice, reply }, false) === voice, 'active voice keeps the chair over a newer pip reply')
}
// the reverse registration order: dictation started while the card is open.
{
  const reply = pipReply(1)
  const voice = voiceOverlay(2)
  assert(topSurface({ reply, voice }, false) === voice, 'voice wins regardless of registration order')
}
// no recording: the expanded card still takes the composer from the band.
{
  const home = overview(1)
  const reply = pipReply(2)
  assert(topSurface({ home, reply }, false) === reply, 'pip reply still outranks the overview band')
}
// dictation over the band, no card: unchanged.
{
  const home = overview(1)
  const voice = voiceOverlay(2)
  assert(topSurface({ home, voice }, false) === voice, 'voice still outranks the overview band')
}
// closed voice overlay is skipped, card takes it.
{
  const voice = { ...voiceOverlay(2), active: false }
  const reply = pipReply(1)
  const home = overview(0)
  assert(topSurface({ voice, reply, home }, false) === reply, 'inactive voice yields to the pip reply')
}
// base-surface pass skips every overlay.
{
  const home = overview(1)
  const voice = voiceOverlay(2)
  const reply = pipReply(3)
  assert(topSurface({ home, voice, reply }, true) === home, 'underlay pass still picks the band')
}
// recency still breaks ties within the same placement class (a dictation
// for another session explicitly takes over).
{
  const first = voiceOverlay(1, true, 'session-a')
  const second = voiceOverlay(2, true, 'session-b')
  assert(topSurface({ first, second }, false) === second, 'newer voice overlay wins among voices')
}
// the regression: the overview band's own mic recording (priority 0, no
// overlay) must keep the composer when an expanded share card registers its
// reply field (priority 100). the old rule picked by priority alone and the
// session/owner change finished the recording.
{
  const home = overview(1, true)
  const reply = pipReply(2)
  assert(topSurface({ home, reply }, false, { surfaceId: home.id!, sessionId: home.sessionId! }) === home, 'recording overview band keeps the chair over a newer pip reply')
}
// same steal, reverse registration order.
{
  const reply = pipReply(1)
  const home = overview(2, true)
  assert(topSurface({ reply, home }, false, { surfaceId: home.id!, sessionId: home.sessionId! }) === home, 'recording overview band wins regardless of registration order')
}
// a recording pip reply keeps the chair over the idle band.
{
  const home = overview(1)
  const reply = pipReply(2, true)
  assert(topSurface({ home, reply }, false) === reply, 'recording pip reply keeps the chair over the idle band')
}
// a new dictation for a different session started mid-reply: fall back to
// the placement rule so the newer voice overlay still takes over explicitly.
{
  const reply = pipReply(1, true, 'session-a')
  const voice = voiceOverlay(2, true, 'session-b')
  assert(topSurface({ reply, voice }, false) === voice, 'a newer voice overlay takes over an older recording explicitly')
}

// run the ownership transitions, including the session-wide recording flags
// that both the overview and a reply for that session receive.
for (const card of ['card', 'share']) {
  const home = { ...overview(1), id: 'overview' }
  const reply = { ...pipReply(2), id: `${card}-reply` }
  const idle = { home, reply }
  assert(topSurface(idle, false) === reply, `${card}: idle reply owns the composer`)
  const replyOwner = { surfaceId: reply.id, sessionId: reply.sessionId! }
  assert(topSurface(idle, false, replyOwner) === reply, `${card}: reply keeps ownership during mic startup`)
  const recording = {
    home: { ...home, voiceActive: true },
    reply: { ...reply, voiceActive: true },
  }
  assert(topSurface(recording, false, replyOwner) === recording.reply, `${card}: recording in the reply does not move to the overview`)
  assert(topSurface({ reply: recording.reply, home: recording.home }, false, replyOwner) === recording.reply, `${card}: the recording owner survives reversed registry insertion`)
  const homeOwner = { surfaceId: home.id, sessionId: home.sessionId! }
  assert(topSurface(recording, false, homeOwner) === recording.home, `${card}: opening a reply does not interrupt overview recording`)
  const presented = selectComposerSurface(recording, homeOwner)
  assert(presented.surface === recording.reply, `${card}: the same session's reply presents the live draft inside the card`)
  assert(presented.voiceOwnerKey === home.id, `${card}: presenting the reply retains the capture identity`)
  const otherSession = { ...recording.reply, sessionId: 'session-b' }
  const unrelated = selectComposerSurface({ ...recording, reply: otherSession }, homeOwner)
  assert(unrelated.surface === recording.home, `${card}: another session's card cannot show the captured draft`)
  const replyCapture = selectComposerSurface(recording, replyOwner)
  assert(replyCapture.surface === recording.reply && replyCapture.voiceOwnerKey === reply.id, `${card}: capture started in the reply retains both its presentation and owner`)
  const minimized = selectComposerSurface({ home: recording.home }, homeOwner)
  assert(minimized.surface === recording.home && minimized.voiceOwnerKey === home.id, `${card}: minimizing the card returns the live draft without changing capture`)
  const floating = { ...voiceOverlay(3), id: 'floating-voice' }
  const floatingCapture = selectComposerSurface({ ...recording, floating }, { surfaceId: floating.id, sessionId: floating.sessionId! })
  assert(floatingCapture.surface === recording.reply && floatingCapture.voiceOwnerKey === floating.id, `${card}: floating dictation presents inside its session's card without changing capture`)
  assert(topSurface(idle, false) === reply, `${card}: finishing capture releases ownership to the open reply`)
  assert(topSurface({ home }, false, replyOwner) === home, `${card}: closing the recording surface releases its owner`)
  const retargetedHome = { ...home, sessionId: 'session-b' }
  assert(topSurface({ home: retargetedHome, reply }, false, homeOwner) === reply, `${card}: changing session releases the old recording owner`)
  const voice = { ...voiceOverlay(3, true, 'session-b'), id: 'voice' }
  assert(topSurface({ ...recording, voice }, false, replyOwner) === voice, `${card}: explicit dictation to another session still takes over`)
}

console.log(`COMPOSER_RANK_PASS cases=${cases}`)
