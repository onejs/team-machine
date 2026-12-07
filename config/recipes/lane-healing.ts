import type { Session, TeamMachine } from 'team-machine'
import type { StandingEvent, StandingScript } from 'team-machine'

// example standing script: keeps headless workers moving without ever changing
// their model. capacity errors continue in place with backoff, quota moves the
// conversation to another account on the same model or waits for the reset, an
// overflowed context restarts fresh, and any other error tells the parent once.
// enable through schedules/lane-healing.ts.

const minute = 60_000
const sender = 'lane-healing'

type Trouble = 'capacity' | 'quota' | 'overflow' | 'other'
type Episode = { kind: Trouble; since: number; attempts: number; due: number; told: boolean }

function troubleOf(text: string): Exclude<Trouble, 'other'> | undefined {
  if (/prompt is too long|context (window|length) exceeded/i.test(text)) return 'overflow'
  if (/quota|usage limit|insufficient_quota|credit balance/i.test(text)) return 'quota'
  if (/capacity|overloaded|server_error|\b(429|500|502|503|504|529)\b|rate.?limit/i.test(text)) return 'capacity'
}

const oneLine = (text: string) => text.replace(/\s+/g, ' ').trim().slice(0, 200)
const label = (session: Session) => `${session.slug ?? session.id} (${session.id})`
const recoverable = (session: Session) =>
  session.local && session.live && session.headless && session.harness !== 'shell' && !session.finished_at_ms
  && !session.successor_id && session.chat_controls?.restart_policy !== 'off'

async function spareAccount(tm: TeamMachine, session: Session) {
  const current = session.launch_account
  if (!current?.name) return
  const { providers } = await tm.accounts.list()
  const usable = new Set(['active', 'low'])
  return providers.find((p) => p.provider === current.provider)?.accounts.find((account) =>
    account.account !== current.name && usable.has(account.status ?? '')
    && (!current.pool?.length || current.pool.includes(account.account))
    && !account.model_quota_refusals?.some((refusal) => refusal.model === session.model))?.account
}

export default (async ({ tm, state, events }) => {
  const timers = new Map<string, ReturnType<typeof setTimeout>>()
  const later = (id: string, delay: number) => {
    clearTimeout(timers.get(id))
    timers.set(id, setTimeout(() => {
      timers.delete(id)
      recover(id).catch((error) => console.error(id, error))
    }, delay))
  }
  const tellParent = (session: Session, text: string, key: string) => session.parent_id
    ? state.once(key, (id) => tm.mail.send(session.parent_id!, { from: sender, body: `[team-machine] ${text}`, client_message_id: id }))
    : Promise.resolve(false)

  async function recover(id: string): Promise<void> {
    const key = `episode:${id}`
    const session = await tm.sessions.show(id)
    if (!recoverable(session)) return state.delete(key)
    const [turn] = await tm.sessions.turns(id, { last: 1 })
    const reply = (turn?.activities ?? []).flatMap((a) => a.type === 'assistant_message' ? [a.text] : []).at(-1) ?? ''
    const wedge = session.provider_limit_wedge
    const kind: Trouble | undefined = troubleOf(reply) === 'overflow' ? 'overflow'
      : wedge ? 'quota'
      : session.state === 'errored' ? troubleOf(turn?.error ?? '') ?? troubleOf(reply) ?? 'other'
      : undefined
    if (!kind) return state.delete(key)
    const now = Date.now()
    const prior = state.get<Episode>(key)
    const episode = prior?.kind === kind ? prior : { kind, since: now, attempts: 0, due: now, told: false }
    const tag = `${id}:${episode.since}`

    switch (kind) {
      case 'overflow':
        await state.once(`overflow:${tag}`, (request_id) => tm.sessions.respawn(id, {
          request_id,
          handoff: `Your previous context overflowed. Continue the assigned work; recover it with tm show turns ${id} --all.`,
        }))
        await tellParent(session, `${label(session)} ran out of context and was restarted fresh.`, `told:${tag}`)
        return state.put(key, episode)

      case 'other':
        await tellParent(session, `${label(session)} stopped on an error: ${oneLine(turn?.error || session.exit_reason || 'no reason reported')}`, `told:${tag}`)
        return state.put(key, episode)

      case 'quota': {
        const account = await spareAccount(tm, session)
        if (account) {
          await state.once(`quota:${tag}:${account}`, (request_id) => tm.sessions.respawn(id, {
            request_id, resume: true, confirm_resume: true, account,
            prompt_override: '[team-machine] Your account ran out of quota, so this conversation moved to another account on the same model. Continue from your last turn.',
          }))
          return state.put(key, episode)
        }
        const reset = wedge?.reset_at_ms ?? 0
        if (reset && now >= reset) {
          await tm.sessions.send(id, { text: 'continue', client_message_id: `continue:${tag}:${reset}` })
        } else if (!episode.told && now - episode.since >= 60 * minute) {
          episode.told = await tellParent(session, `${label(session)} has been out of quota for an hour and no other account has ${session.model}; it continues at the reset.`, `told:${tag}`)
        }
        state.put(key, episode)
        return later(id, Math.max(minute, Math.min(30 * minute, reset - now)))
      }

      case 'capacity':
        if (now < episode.due) return later(id, episode.due - now)
        await tm.sessions.send(id, { text: 'continue', client_message_id: `continue:${tag}:${episode.attempts}` })
        if (!episode.told && now - episode.since >= 90 * minute) {
          episode.told = await tellParent(session, `${label(session)} has hit provider capacity for 90 minutes and is still retrying.`, `told:${tag}`)
        }
        episode.attempts++
        episode.due = now + Math.min(10 * minute, minute * 2 ** episode.attempts)
        state.put(key, episode)
        return later(id, episode.due - now)
    }
  }

  for (const session of await tm.sessions.list()) {
    if (recoverable(session)) later(session.id, 0)
  }

  const handle = (event: StandingEvent) => {
    if (!('session' in event) || !event.session) return
    const id = event.session.id
    // an overflow ends its turn normally, so every turn end is looked at once its grace passes.
    if (event.event === 'turn.ended' || (event.event === 'session.state' && event.payload.state === 'limit_wedged')) {
      later(id, 2 * minute)
    }
  }

  try {
    for await (const event of events) handle(event)
  } finally {
    for (const timer of timers.values()) clearTimeout(timer)
  }
}) satisfies StandingScript
