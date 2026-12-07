import { spawn, type ChildProcess } from 'node:child_process'
import type { components, TeamMachine } from './client.js'
import type { ScriptState, StandingEvent, StandingScriptInput } from './contracts.js'

type Schema = components['schemas']
export type SidecarSession = Schema['SessionView']
export type TranscriptItem = Schema['ConversationItem']
export type SessionEvent = Extract<StandingEvent, { session: { id: string } }>
export type NotesWrite = Schema['SessionNotesWrite']

export interface ModelRequest {
  /** a runner or runner shorthand from the engine config, e.g. `luna-medium` */
  runner: string
  /** use this configured login for the runner's provider */
  account?: string
  input: string
  instructions?: string
  /** continue the conversation a previous reply returned */
  conversation?: string
}

export interface ModelReply {
  text: string
  conversation: string
  /** the account that served the reply, as `provider:name` */
  account: string | null
  usage: { input: number; cached: number; output: number }
}

export interface SidecarContext<S> {
  event: SessionEvent
  session: SidecarSession
  /** durable state for this session in this sidecar, saved after each call */
  state: S
  transcript: {
    /** conversation items after `cursor` (an event seq), redacted, and the cursor to save next */
    since(cursor: number, options?: { maxEvents?: number }): Promise<{ items: TranscriptItem[]; through: number }>
  }
  /** a reply naming an expired `conversation` throws an error whose `code` is `conversation_gone` */
  model: { respond(request: ModelRequest): Promise<ModelReply> }
  quota: {
    /** true when the best account for `provider`, or the reply `account` given, has under `percent` available */
    below(percent: number, provider: string, account?: string | null): Promise<boolean>
  }
  /** write a title and/or summary into the session's summary store */
  write(notes: NotesWrite): Promise<Schema['SessionNotesWritten']>
  tm: TeamMachine
  args: string[]
}

export interface SidecarDefinition<S> {
  /** the session events to handle; others are dropped before any work (default: all) */
  events?: readonly SessionEvent['event'][]
  match?: (session: SidecarSession) => boolean
  onEvent: (ctx: SidecarContext<S>) => unknown
  /** most event handlers running at once across sessions (default 2) */
  concurrency?: number
}


const PAGE_EVENTS = 512
const STATE_TTL_MS = 14 * 24 * 60 * 60_000

export async function runSidecar<S extends object>(
  definition: SidecarDefinition<S>,
  { tm, state, events, args }: StandingScriptInput,
): Promise<void> {
  const model = modelApi()
  const index = new SessionIndex(state)
  index.prune(Date.now() - STATE_TTL_MS)
  const limit = semaphore(definition.concurrency ?? 2)
  const queues = new Map<string, SessionEvent[]>()

  async function handle(event: SessionEvent) {
    const id = event.session.id
    const session = await tm.sessions.show(id)
    if (definition.match && !definition.match(session)) return
    const key = `sidecar:${id}`
    const sessionState = (state.get<S>(key) ?? {}) as S
    try {
      await definition.onEvent({
        event,
        session,
        state: sessionState,
        transcript: { since: (cursor, options) => readSince(tm, id, cursor, options?.maxEvents) },
        model,
        quota: { below: (percent, provider, account) => quotaBelow(tm, percent, provider, account) },
        write: (notes) => tm.sessions.writeChunk(id, notes),
        tm,
        args,
      })
    } finally {
      // keep what the handler recorded before a failure, such as an attempt count
      state.put(key, sessionState)
      index.touch(id)
    }
  }

  async function drain(id: string) {
    const queue = queues.get(id)!
    while (queue.length) {
      const event = queue[0]!
      await limit(() => handle(event)).catch((error) => console.error(`sidecar ${id} ${event.event}:`, error))
      queue.shift()
    }
    queues.delete(id)
  }

  try {
    for await (const event of events) {
      if (!event.session) continue
      const sessionEvent = event as SessionEvent
      if (definition.events && !definition.events.includes(sessionEvent.event)) continue
      const id = sessionEvent.session.id
      const queue = queues.get(id)
      if (!queue) {
        queues.set(id, [sessionEvent])
        void drain(id)
      } else if (queue.at(-1)?.event !== sessionEvent.event || queue.length === 1) {
        // a burst of the same event while one is handled collapses to one more pass
        queue.push(sessionEvent)
      }
    }
  } finally {
    model.close()
  }
}

async function readSince(tm: TeamMachine, id: string, cursor: number, maxEvents = 8 * PAGE_EVENTS) {
  const items: TranscriptItem[] = []
  let through = cursor
  while (through - cursor < maxEvents) {
    const page = await tm.sessions.transcript(id, {
      source_first_seq: through + 1,
      source_last_seq: through + PAGE_EVENTS,
    })
    items.push(...page.items)
    const next = page.through_seq ?? through
    if (next <= through) break
    through = next
    if (through < page.source_last_seq && !page.truncated) break
  }
  return { items, through }
}

async function quotaBelow(tm: TeamMachine, percent: number, provider: string, account?: string | null) {
  const { providers } = await tm.accounts.list()
  const name = account?.slice(account.indexOf(':') + 1)
  const rows = (providers.find((entry) => entry.provider === provider)?.accounts ?? [])
    .filter((row) => !name || row.account === name)
  const usable = (row: (typeof rows)[number]) =>
    row.status === 'active' || row.status === 'low' || row.status === 'unknown' || row.status === undefined
  const available = rows
    .filter(usable)
    .map((row) => Math.min(row.available_primary_percent ?? 100, row.available_secondary_percent ?? 100))
  return !available.length || Math.max(...available) < percent
}

function modelApi() {
  const servers = new Map<string | undefined, Promise<{ child: ChildProcess; base: string }>>()

  function start(account?: string) {
    const running = servers.get(account)
    if (running) return running
    const args = ['daemon', 'api', '--bind', '127.0.0.1', '--port', '0']
    if (account) args.push('--account', account, '--account-strategy', 'fixed')
    const server = new Promise<{ child: ChildProcess; base: string }>((resolve, reject) => {
      const child = spawn('tm', args, { stdio: ['ignore', 'ignore', 'pipe'] })
      let seen = ''
      child.stderr!.setEncoding('utf8').on('data', (chunk: string) => {
        seen = (seen + chunk).slice(-2000)
        const address = /model-api on (http:\/\/\S+\/v1)/.exec(seen)?.[1]
        if (address) resolve({ child, base: address })
      })
      child.once('error', (error) => {
        servers.delete(account)
        reject(error)
      })
      child.once('exit', (code) => {
        if (servers.get(account) === server) servers.delete(account)
        reject(new Error(`tm daemon api exited ${code}: ${seen.slice(-500)}`))
      })
    })
    servers.set(account, server)
    return server
  }

  return {
    async respond(request: ModelRequest): Promise<ModelReply> {
      const { base } = await start(request.account)
      const response = await fetch(`${base}/responses`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          model: `runner:${request.runner}`,
          input: request.input,
          instructions: request.instructions,
          previous_response_id: request.conversation,
        }),
      })
      const body = (await response.json()) as any
      if (!response.ok) {
        if (request.conversation && body?.error?.param === 'previous_response_id') {
          throw Object.assign(new Error(body.error.message), { code: 'conversation_gone' })
        }
        throw new Error(`model api ${response.status}: ${JSON.stringify(body?.error ?? body)}`)
      }
      const text = (body.output ?? [])
        .flatMap((item: any) => item.content ?? [])
        .map((part: any) => part.text ?? '')
        .join('')
      return {
        text,
        conversation: body.id,
        account: response.headers.get('x-team-machine-account'),
        usage: {
          input: body.usage?.input_tokens ?? 0,
          cached: body.usage?.input_tokens_details?.cached_tokens ?? 0,
          output: body.usage?.output_tokens ?? 0,
        },
      }
    },
    close() {
      for (const server of servers.values()) {
        void server.then(({ child }) => child.kill('SIGTERM')).catch(() => {})
      }
    },
  }
}

class SessionIndex {
  constructor(private state: ScriptState) {}
  private read() {
    return this.state.get<Record<string, number>>('sidecar:index') ?? {}
  }
  touch(id: string) {
    this.state.put('sidecar:index', { ...this.read(), [id]: Date.now() })
  }
  prune(beforeMs: number) {
    const index = this.read()
    for (const [id, at] of Object.entries(index)) {
      if (at >= beforeMs) continue
      this.state.delete(`sidecar:${id}`)
      delete index[id]
    }
    this.state.put('sidecar:index', index)
  }
}

function semaphore(size: number) {
  let active = 0
  const waiting: (() => void)[] = []
  return async <T>(run: () => Promise<T>): Promise<T> => {
    if (active >= size) await new Promise<void>((resolve) => waiting.push(resolve))
    active++
    try {
      return await run()
    } finally {
      active--
      waiting.shift()?.()
    }
  }
}
