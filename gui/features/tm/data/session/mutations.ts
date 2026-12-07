import { mutations, serverWhere } from 'limesync/data'
import { SESSION_STOPPING } from '../../sessionView'
import type { ChatControls, RestartPolicy } from '../../zeroSchema'
import { zql } from '../queryBuilder'

const writePermission = serverWhere('session', () => true)

type SetChatControlsInput = {
  id: string
  throttleMs?: number
  restartPolicy?: RestartPolicy
  finalUpdates?: boolean
  attentionSettledMs?: number
  attentionSnoozeUntilMs?: number
}

function patchChatControls(
  current: ChatControls | null | undefined,
  input: SetChatControlsInput,
): ChatControls | null {
  if (!current) return null
  return {
    ...current,
    ...(input.throttleMs !== undefined ? { throttle_ms: input.throttleMs, next_wake: false } : {}),
    ...(input.restartPolicy !== undefined ? { restart_policy: input.restartPolicy } : {}),
    ...(input.finalUpdates !== undefined ? { final_updates: input.finalUpdates } : {}),
    ...(input.attentionSettledMs !== undefined ? { attention_settled_ms: input.attentionSettledMs } : {}),
    ...(input.attentionSnoozeUntilMs !== undefined ? { attention_snooze_until_ms: input.attentionSnoozeUntilMs } : {}),
  }
}

// Session controls. The daemon's sync engine runs each one by name
// (`src/sync/mutation.rs`) and hands it to the daemon handler after the push
// commits; a handler failure comes back as a `mutation.failed` frame.
//
// `stop` is optimistic: the row goes to `stopping` here and the daemon seeds
// the same write inside the push transaction, so the card leaves the live board
// the instant the user asks. A successful stop then deletes the row, a failed
// one restores the recorded state. both session readers update on the tap.
export const mutate = mutations('session', writePermission, {
  stop: async (ctx, input: { id: string }) => {
    const row = await ctx.tx.run(zql.session.where('id', input.id).one())
    const roster = await ctx.tx.run(zql.session_roster.where('id', input.id).one())
    const session = row ?? roster?.metadata
    if (!session || session.state === 'exited' || session.exited_at_ms) return
    const change = { state: SESSION_STOPPING, last_state_change_ms: Date.now() }
    if (row) await ctx.tx.mutate.session.update({ id: input.id, ...change })
    if (roster) {
      await ctx.tx.mutate.session_roster.update({
        id: input.id,
        ...change,
        metadata: { ...roster.metadata, ...change },
      })
    }
  },
  setChatControls: async (ctx, input: SetChatControlsInput) => {
    const row = await ctx.tx.run(zql.session.where('id', input.id).one())
    const updatedRowControls = patchChatControls(row?.chat_controls, input)
    if (updatedRowControls) {
      await ctx.tx.mutate.session.update({
        id: input.id,
        chat_controls: updatedRowControls,
      })
    }
    const roster = await ctx.tx.run(zql.session_roster.where('id', input.id).one())
    const updatedRosterControls = patchChatControls(roster?.metadata?.chat_controls, input)
    if (roster && updatedRosterControls) {
      await ctx.tx.mutate.session_roster.update({
        id: input.id,
        metadata: {
          ...roster.metadata,
          chat_controls: updatedRosterControls,
        },
      })
    }
  },
  summarize: async (_ctx, _input: { id: string }) => {},
  // free-text reply or option pick for a pending question. exactly one of
  // `text` / `optionLabel` / `optionIndex` carries the answer.
  answer: async (
    ctx,
    input: { id: string; text?: string; optionLabel?: string; optionIndex?: number }
  ) => {
    const question = await ctx.tx.run(
      zql.message.where('session_id', input.id).where('kind', 'question').orderBy('seq', 'desc').one()
    )
    if (question) await ctx.tx.mutate.message.update({ id: question.id, status: 'queued' })
  },
  // slash-command input (text begins with `/`).
  command: async (_ctx, _input: { id: string; text: string }) => {},
})
