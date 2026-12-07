import type { ApiWsEvent } from './api'
import { applyFrames } from './wsModel'
import { EMPTY_MODEL } from './storeRuntime'
import type { TeamMachineViewModel } from './types'

// The daemon acknowledges a sync push before the work is attempted — the sync
// engine's mutator is synchronous and runs inside the push transaction, so it
// can only queue the work. A `mutation.failed` frame is therefore the ONLY
// signal that contradicts an ack the client already committed against. Drop it
// and a rejected send leaves its optimistic row queued forever, which is what
// made a real message look like the app had eaten it.

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`MUTATION_FAILED_FRAME_FAIL ${message}`)
    process.exitCode = 1
  }
}

function modelWithPendingSend(): TeamMachineViewModel {
  return {
    ...EMPTY_MODEL,
    activityBySession: {
      s1: [
        {
          id: 'local:s1:100:1',
          kind: 'user',
          title: 'user',
          body: 'the long considered message',
          status: 'queued',
          statusDetail: 'waiting for agent',
          tsMs: 100,
        },
      ],
    },
  } as TeamMachineViewModel
}

function frame(extra: Record<string, unknown>): ApiWsEvent {
  return { type: 'mutation.failed', seq: 7, ...extra } as ApiWsEvent
}

// a rejected send is settled on its Zero row by the daemon, so the frame must
// not paint a second failure over it: the feed already shows the failed row.
{
  const model = modelWithPendingSend()
  const next = applyFrames(model, [
    frame({
      session_id: 's1',
      client_message_id: 'local:s1:100:1',
      mutation: 'message|send',
      message: 'cloud command target does not match the synchronized session route',
    }),
  ])
  const row = next.activityBySession.s1[0]
  assert(row.status === 'queued' && row.statusDetail === 'waiting for agent', 'the React row is left as the Zero row will settle it')
  assert(next.activityBySession.s1.every((item) => item.kind !== 'notice'), 'and no duplicate notice is added')
}

// a session mutation with no addressable row still surfaces in that session.
{
  const next = applyFrames(modelWithPendingSend(), [
    frame({ session_id: 's1', mutation: 'session|summarize', message: 'summarizer unavailable' }),
  ])
  const notice = next.activityBySession.s1.find((item) => item.kind === 'notice')
  assert(notice != null, 'a session mutation with no client id reports into its session feed')
  assert(
    notice?.body?.includes('session|summarize') === true &&
      notice?.body?.includes('summarizer unavailable') === true,
    'the notice names the mutation and the reason'
  )
  const send = next.activityBySession.s1.find((item) => item.id === 'local:s1:100:1')
  assert(
    send?.status === 'queued',
    'reporting an unrelated mutation does not disturb a queued send'
  )
}

// a task mutation carries no session and must not crash or leak into one.
{
  const next = applyFrames(modelWithPendingSend(), [
    frame({ mutation: 'task|update', client_message_id: 't-1', message: 'task ref locked' }),
  ])
  assert(
    next.activityBySession.s1.every((item) => item.kind !== 'notice'),
    'a session-less mutation failure does not spray into an unrelated session'
  )
  const untouched = next.activityBySession.s1.find((item) => item.id === 'local:s1:100:1')
  assert(untouched?.status === 'queued', 'and leaves queued sends alone')
}

console.log(`mutationFailedFrame.test passed (${cases} cases)`)
