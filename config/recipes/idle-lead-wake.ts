import type { Session, TeamMachine } from 'team-machine'
import type { StandingEvent, StandingScript } from 'team-machine'

// example standing script: mails the lead of an agent-started session once per
// idle stretch when it has sat idle past a threshold, so a stuck child or an
// unanswered question does not wait silently. a child waiting on its own armed
// wait is left alone unless it asked a question.
// enable through schedules/idle-lead-wake.ts; pass the threshold in minutes.

const minute = 60_000

const idleSince = (s: Session) =>
  Math.max(s.started_at_ms ?? 0, s.last_state_change_ms ?? 0, s.last_action_ts_ms ?? 0, s.last_agent_message_ts_ms ?? 0)

async function wakeBody(tm: TeamMachine, s: Session, afterMs: number): Promise<string | undefined> {
  const lead = s.parent_id ?? s.spawner_id
  if (!lead || !s.local || !s.live || s.state !== 'idle' || s.finished_at_ms || s.lifecycle_managed || s.paused) return
  const idle = Date.now() - idleSince(s)
  if (idle < afterMs) return
  const [turn] = await tm.sessions.turns(s.id, { last: 1 })
  if (turn && !turn.ended_ms) return
  const asked = s.awaiting_answer || !!s.pending_question
  if (!asked && (await tm.wait.open(s.id)).open) return
  const question = s.pending_question
    ? ` It is waiting on an answer to: "${s.pending_question.prompt}".`
    : asked ? ' It is waiting on an answer to a question.' : ''
  return `${s.id} has been idle for ${Math.floor(idle / minute)} minutes.${question} Check whether it is stuck. If you can answer its question, answer it with \`tm send ${s.id} "<answer>"\`; otherwise unblock it.`
}

export default (async ({ tm, state, events, args }) => {
  const afterMs = Number(args[0] ?? 45) * minute
  const timers = new Map<string, ReturnType<typeof setTimeout>>()

  async function check(id: string) {
    const s = await tm.sessions.show(id)
    const body = await wakeBody(tm, s, afterMs)
    if (!body) return
    const lead = (s.parent_id ?? s.spawner_id)!
    await state.once(`idle-lead-wake:${id}:${idleSince(s)}`, (key) =>
      tm.mail.send(lead, { from: id, body, client_message_id: key }))
  }

  const schedule = (id: string, delay: number) => {
    clearTimeout(timers.get(id))
    timers.set(id, setTimeout(() => {
      timers.delete(id)
      check(id).catch((error) => console.error(id, error))
    }, Math.max(0, delay)))
  }

  for (const s of await tm.sessions.list()) {
    if (s.state === 'idle' && (s.parent_id || s.spawner_id)) schedule(s.id, idleSince(s) + afterMs - Date.now())
  }
  state.prune(Date.now() - 7 * 24 * 60 * minute)

  const handle = (event: StandingEvent) => {
    if (event.event !== 'session.state') return
    if (event.payload.state === 'idle') schedule(event.session.id, afterMs)
    else clearTimeout(timers.get(event.session.id))
  }

  try {
    for await (const event of events) handle(event)
  } finally {
    for (const timer of timers.values()) clearTimeout(timer)
  }
}) satisfies StandingScript
