import type { components, paths } from './api-types.js'

export type { components, paths } from './api-types.js'

export interface TeamMachineOptions {
  baseUrl: string
  token?: string
  actor?: { id: string; token: string }
  fetch?: typeof fetch
}

export class TeamMachineError extends Error {
  constructor(
    public readonly status: number,
    public readonly body: unknown,
  ) {
    const detail = typeof body === 'object' && body !== null && 'error' in body
      ? body.error
      : body
    super(typeof detail === 'string' && detail ? detail : `Team Machine returned HTTP ${status}`)
    this.name = 'TeamMachineError'
  }
}

type Schema = components['schemas']
export type Session = Schema['SessionView']
export type SendDelivery = Schema['SendDelivery']
export type Task = Schema['TaskRecord']
export type InboxThread = Schema['InboxThread']
export type Share = Schema['ShareItem']
export type Turn = Schema['Turn']
// the daemon defaults the flattened launch options when callers omit them.
export type Respawn = Omit<Schema['RespawnDaemonRequest'], keyof Schema['LaunchSpec']>
  & Partial<Schema['LaunchSpec']>
export type TaskDetails = Schema['TaskGetResponse'] & {
  task: Task & { body: string; blocked_by: string[] }
}

type SessionsQuery = Pick<NonNullable<paths['/api/sessions']['get']['parameters']['query']>,
  'scope' | 'all' | 'ended' | 'recent_exited' | 'recent_exited_since_ms' | 'kind'>
type TasksQuery = Pick<NonNullable<paths['/api/tasks']['get']['parameters']['query']>,
  'id' | 'title' | 'label' | 'open' | 'parent_id' | 'field_marks'>
type InboxQuery = NonNullable<paths['/api/inbox']['get']['parameters']['query']>
type TaskWaitQuery = NonNullable<paths['/api/tasks/{id}/wait']['get']['parameters']['query']>
type TaskLocation = { cwd: string; cwd_bytes?: never } | { cwd?: never; cwd_bytes: string }
type AccountsQuery = NonNullable<paths['/api/accounts']['get']['parameters']['query']>

export interface TranscriptQuery {
  source_first_seq: number
  source_last_seq: number
  max_bytes?: number
}

export interface MailSend {
  from: string
  body: string
  client_message_id?: string
  notice?: 'normal' | 'routine' | 'next_wake'
}

export type MailDelivery = { task: string } | {
  seq: number
  from: string
  to: string
  ts_ms: number
  body: string
  client_message_id?: string
}

type Send = Omit<Schema['ControlBody'], 'cloud_service_sender' | 'bypass_attached_human'>
type Answer = Pick<Schema['AnswerBody'], 'enter'> & (
  | { text: string; option_index?: never; option_label?: never }
  | { text?: never; option_index: number; option_label?: never }
  | { text?: never; option_index?: never; option_label: string }
)
type InboxAnswer = Pick<Schema['InboxAnswer'], 'id'> & (
  | { text: string; optionIndex?: never }
  | { text?: never; optionIndex: number }
)

export function createTeamMachine(options: TeamMachineOptions) {
  const headers = new Headers()
  if (options.token) headers.set('Authorization', `Bearer ${options.token}`)
  if (options.actor) {
    headers.set('x-team-machine-actor-id', options.actor.id)
    headers.set('x-team-machine-actor-token', options.actor.token)
  }
  async function request<T>(path: string, init: {
    query?: object; body?: unknown; signal?: AbortSignal
  } = {}): Promise<T> {
    const url = new URL(options.baseUrl.replace(/\/$/, '') + path)
    for (const [key, value] of Object.entries(init.query ?? {})) {
      if (value != null) {
        for (const item of Array.isArray(value) ? value : [value]) url.searchParams.append(key, String(item))
      }
    }
    const requestHeaders = new Headers(headers)
    if (init.body !== undefined) requestHeaders.set('Content-Type', 'application/json')
    const response = await (options.fetch ?? fetch)(new Request(url.href, {
      method: init.body === undefined ? 'GET' : 'POST',
      headers: requestHeaders,
      body: init.body === undefined ? undefined : JSON.stringify(init.body),
      signal: init.signal,
      redirect: 'error',
    }))
    const text = await response.text()
    if (!response.ok) {
      let body: unknown = text
      try { body = JSON.parse(text) } catch { /* retain non-JSON errors */ }
      throw new TeamMachineError(response.status, body)
    }
    if (!text) throw new TeamMachineError(response.status, 'Empty daemon response')
    return JSON.parse(text) as T
  }

  return {
    sessions: {
      async list(query: SessionsQuery = {}, signal?: AbortSignal): Promise<Session[]> {
        return request('/api/sessions', { query: { ...query, lineage: false }, signal })
      },
      async show(id: string, signal?: AbortSignal): Promise<Session> {
        return request(`/api/sessions/${encodeURIComponent(id)}`, { signal })
      },
      async turns(id: string, query: { last?: number; limit?: number } = {}, signal?: AbortSignal): Promise<Turn[]> {
        return request(`/api/sessions/${encodeURIComponent(id)}/turns`, { query, signal })
      },
      async transcript(id: string, query: TranscriptQuery, signal?: AbortSignal): Promise<Schema['TranscriptDetailResponse']> {
        return request(`/api/sessions/${encodeURIComponent(id)}/transcript-detail`, { query, signal })
      },
      async writeChunk(id: string, body: Schema['SessionNotesWrite'], signal?: AbortSignal): Promise<Schema['SessionNotesWritten']> {
        return request(`/api/sessions/${encodeURIComponent(id)}/chunks`, { body, signal })
      },
      async respawn(id: string, body: Respawn, signal?: AbortSignal): Promise<Schema['RespawnResult']> {
        return request(`/api/sessions/${encodeURIComponent(id)}/respawn`, { body, signal })
      },
      async send(id: string, body: Send, signal?: AbortSignal): Promise<SendDelivery> {
        return request(`/api/sessions/${encodeURIComponent(id)}/send`, { body, signal })
      },
      async answer(id: string, body: Answer, signal?: AbortSignal): Promise<Schema['ControlResponse']> {
        return request(`/api/sessions/${encodeURIComponent(id)}/answer`, { body, signal })
      },
    },
    mail: {
      async send(id: string, body: MailSend, signal?: AbortSignal): Promise<MailDelivery> {
        return request(`/api/sessions/${encodeURIComponent(id)}/mail/send`, { body, signal })
      },
      /** Withdraw the session's unread mail whose client_message_id starts with prefix (local sessions). */
      async withdraw(id: string, prefix: string, signal?: AbortSignal): Promise<{ withdrawn: number }> {
        return request(`/api/sessions/${encodeURIComponent(id)}/mail/withdraw`, { body: { prefix }, signal })
      },
    },
    accounts: {
      async list(query: AccountsQuery = {}, signal?: AbortSignal): Promise<Schema['AccountsResponse']> {
        return request('/api/accounts', { query, signal })
      },
    },
    share: {
      async list(signal?: AbortSignal): Promise<Share[]> {
        return request('/api/share', { signal })
      },
      async url(body: Schema['ShareUrlBody'], signal?: AbortSignal): Promise<Share> {
        return request('/api/share', { body, signal })
      },
    },
    inbox: {
      async list(query: InboxQuery = {}, signal?: AbortSignal): Promise<InboxThread[]> {
        return request('/api/inbox', { query, signal })
      },
      async answer(body: InboxAnswer, signal?: AbortSignal): Promise<Schema['InboxItem']> {
        return request('/api/inbox/answer', { body, signal })
      },
    },
    tasks: {
      async list(query: TasksQuery = {}, signal?: AbortSignal): Promise<Task[]> {
        return request('/api/tasks', { query, signal })
      },
      async show(id: string, query: TaskLocation & { notes?: boolean }, signal?: AbortSignal): Promise<TaskDetails> {
        return request(`/api/tasks/${encodeURIComponent(id)}`, { query, signal })
      },
      async create(body: Omit<Schema['TaskCreateBody'], 'receipt' | 'creator_origin'>, signal?: AbortSignal): Promise<Task> {
        return request('/api/tasks', { body: { ...body, receipt: false }, signal })
      },
      async update(id: string, body: Omit<Schema['TaskUpdateBody'], 'receipt'>, signal?: AbortSignal): Promise<Task> {
        return request(`/api/tasks/${encodeURIComponent(id)}`, { body: { ...body, receipt: false }, signal })
      },
    },
    wait: {
      async open(session: string, signal?: AbortSignal): Promise<Schema['FleetWaitsOpenResponse']> {
        return request('/api/fleet/waits-open', { query: { session }, signal })
      },
      async task(id: string, query: TaskWaitQuery, signal?: AbortSignal): Promise<Schema['TaskWaitResponse']> {
        return request(`/api/tasks/${encodeURIComponent(id)}/wait`, { query, signal })
      },
    },
  }
}

export type TeamMachine = ReturnType<typeof createTeamMachine>
