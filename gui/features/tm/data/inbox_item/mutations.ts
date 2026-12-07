import { mutations, serverWhere } from 'limesync/data'
import type { ShareAnswerData } from '~/interface/tm/interactiveMarkdown/types'
import { zql } from '../queryBuilder'

const writePermission = serverWhere('inbox_item', () => true)

// Inbox actions the user takes on what agents sent them. The daemon owns the
// durable item store (`src/inbox.rs`); its sync engine runs these by name
// (`src/sync/mutation.rs`) and the resulting row flows back through the read
// path.
//
// Read state is deliberately a mutation rather than local device state. The
// user reads on their phone and expects the desktop to agree, and the item is
// the one place both are already looking.
export const mutate = mutations('inbox_item', writePermission, {
  // `read: false` marks it unread again — read state is user intent, so both
  // directions are real. optimistic: matches `src/sync/mutation.rs::seed_rows`.
  read: async (ctx, input: { ids: string[]; read?: boolean }) => {
    const markRead = input.read !== false
    const now = Date.now()
    for (const id of input.ids) {
      const row = await ctx.tx.run(zql.inbox_item.where('item_id', id).one())
      if (!row) continue
      const nextReadAt = markRead ? (row.read_at_ms ?? now) : null
      if ((row.read_at_ms ?? null) === nextReadAt) continue
      await ctx.tx.mutate.inbox_item.update({ item_id: id, read_at_ms: nextReadAt })
    }
  },
  // Answer a question item, which unblocks the `tm session inbox ask` that is parked on it.
  // Exactly one of `text` / `optionIndex`: the index is the inline-pill path
  // (one tap from the list row), the text is what a chat reply carries back.
  // optimistic: the row reads answered on the tap, and the daemon seeds the
  // same write in the push transaction so the rebase keeps it.
  answer: async (
    ctx,
    input: { id: string; text?: string; optionIndex?: number; answerData?: ShareAnswerData },
  ) => {
    const row = await ctx.tx.run(zql.inbox_item.where('item_id', input.id).one())
    if (!row || row.answered_at_ms != null) return
    const answer = input.text ?? (input.optionIndex == null ? undefined : row.payload?.options?.[input.optionIndex]?.label)
    if (answer == null) return
    const now = Date.now()
    await ctx.tx.mutate.inbox_item.update({
      item_id: input.id,
      answered_at_ms: now,
      answer,
      ...(input.answerData ? { answer_data: input.answerData } : {}),
      read_at_ms: row.read_at_ms ?? now,
    })
    // the answer reaches the asking agent as mail keyed `inbox-answer:<id>`, which
    // can wait out the agent's turn; the chat draws it now and the delivered
    // message replaces this row by that id.
    if (!row.session_id || row.payload?.secret_request) return
    const latest = await ctx.tx.run(
      zql.message.where('session_id', row.session_id).orderBy('seq', 'desc').one()
    )
    await ctx.tx.mutate.message.upsert({
      id: `inbox-answer:${input.id}`,
      session_id: row.session_id,
      seq: (latest?.seq ?? 0) + 1,
      kind: 'message',
      title: 'user',
      body: `inbox answer ${input.id} (${row.title}): ${answer}`,
      status: 'sending',
      ts_ms: now,
    })
  },
  // Muting is about the badge. A muted thread still collects items and its
  // escalation rules still fire, because escalation is about the work.
  mute: async (ctx, input: { threadKey: string; muted?: boolean }) => {
    const muted = input.muted !== false
    const rows = await ctx.tx.run(zql.inbox_item.where('thread_key', input.threadKey))
    for (const row of rows) {
      if (row.muted === muted) continue
      await ctx.tx.mutate.inbox_item.update({ item_id: row.item_id, muted })
    }
  },
})
