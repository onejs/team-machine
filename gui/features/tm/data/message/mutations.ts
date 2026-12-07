import { mutations, serverWhere } from 'limesync/data'
import type { components } from '../../../../../packages/client/src/api-types'
import { zql } from '../queryBuilder'

const writePermission = serverWhere('message', () => true)

type SendMessageInput = {
  id: string
  sessionId: string
  text: string
  tsMs: number
  priority?: components['schemas']['SendPriority']
  // hold it in the mailbox until the turn ends, the agent next wakes, or a deadline
  hold?: SendHold
}

export type SendHold = { until: 'turn_end' } | { until: 'next_wake' } | { until: 'deadline'; at_ms: number }

// message.send is the one composer send path, and Zero owns the outgoing row.
//
// On the client the mutator writes the row itself, so the feed's ordinary
// `messagesBySession` query renders the bubble the instant the user hits send:
// no React overlay, no REST call, nothing awaited. The daemon's sync engine
// seeds the same row inside the push transaction (`sync::mutation::seed_rows`)
// so it survives Zero's rebase, then settles it from the durable event log:
// the wrapper's injection row replaces it at PTY delivery, a held or rejected
// outcome folds onto it as `queued`/`failed`, and a daemon failure after the
// ack marks it `failed` (`sync_mutation_loop`). Resending a failed row is this
// same mutation with the same id.
export const mutate = mutations('message', writePermission, {
  send: async (ctx, input: SendMessageInput) => {
    // one past the newest row keeps the bubble at the bottom of the window
    // until the daemon's real seq replaces it. `upsert`, not `insert`: a resend
    // reuses the failed row's id and flips it back to `sending`.
    const latest = await ctx.tx.run(
      zql.message.where('session_id', input.sessionId).orderBy('seq', 'desc').one()
    )
    await ctx.tx.mutate.message.upsert({
      id: input.id,
      session_id: input.sessionId,
      seq: (latest?.seq ?? 0) + 1,
      kind: 'message',
      title: 'user',
      body: input.text,
      status: 'sending',
      ts_ms: input.tsMs,
    })
  },
  // drop a failed send, or take back a queued one still waiting in the
  // session's mailbox. the daemon deletes the row only while it is `failed`
  // or `queued`, and withdraws the waiting copy.
  discard: async (ctx, input: { id: string; sessionId?: string }) => {
    await ctx.tx.mutate.message.delete({ id: input.id })
  },
})
