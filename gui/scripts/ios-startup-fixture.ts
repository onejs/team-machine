import { parseArgs } from 'node:util'
import { buildDemoFixture, demoTaskRows } from '../features/tm/demoFixture'
import { buildFixtureRows } from '../features/tm/fixtureRows'
import { FIXTURE_NOW_MS } from '../features/tm/mock'
import type { MessageRow, SessionRosterRow, TeamMachineSchema } from '../features/tm/zeroSchema'
import { teamMachineZeroSchemaFingerprint } from '../features/tm/zeroSchemaFingerprint'

const { values } = parseArgs({
  options: {
    port: { type: 'string' },
    time: { type: 'string' },
    replay: { type: 'boolean' },
  },
})
const port = Number(values.port)
const time = Number(values.time)
if (
  !Number.isInteger(port) ||
  port < 1024 ||
  port > 65535 ||
  !Number.isSafeInteger(time) ||
  time <= 0
) {
  throw new Error(
    'usage: bun scripts/ios-startup-fixture.ts --port <port> --time <epoch-ms> [--replay]',
  )
}

const demo = buildDemoFixture()
const sessionIDs = Object.keys(demo.mock.SESSIONS).slice(0, 24)
const selected = new Set(sessionIDs)
const offset = time - FIXTURE_NOW_MS
const shift = (value: number | null) => (value === null ? null : value + offset)
const rows = buildFixtureRows(demo.mock)
const sessions = rows.sessions
  .filter((row) => selected.has(row.id))
  .map((row, index) => ({
    ...row,
    state: index < 18 ? row.state : 'exited',
    live: index < 18,
    started_at_ms: shift(row.started_at_ms),
    last_state_change_ms: shift(row.last_state_change_ms),
    exited_at_ms: index < 18 ? null : shift(row.last_state_change_ms),
    last_agent_message_ts_ms: shift(row.last_agent_message_ts_ms),
    latest_summary_ts_ms: shift(row.latest_summary_ts_ms),
  }))
const roster: SessionRosterRow[] = sessions.map((row) => ({
  id: row.id,
  machine_id: row.machine_id,
  state: row.state,
  kind: row.kind,
  agent: row.agent,
  last_state_change_ms: row.last_state_change_ms ?? time,
  metadata: {
    ...row,
    activity_status: null,
    last_action: null,
    runner_schema: null,
    agent_commands: null,
    launch_receipt: null,
  },
}))
const messages: MessageRow[] = sessionIDs.flatMap((id) =>
  (demo.mock.ACTIVITY_BY_SESSION[id] ?? []).map((entry, index) => ({
    id: `${id}-${index + 1}`,
    session_id: id,
    seq: index + 1,
    kind: entry.kind === 'tool' ? 'tool_call' : 'message',
    title: entry.title,
    body:
      entry.kind === 'tool' && entry.title === 'exec_command'
        ? [
            '$ ' + entry.body,
            ...Array.from(
              { length: 32 + (index % 32) },
              (_, line) =>
                `[${line + 1}] ${id} replay event ${index + line}: applied saved workspace update and checked cursor continuity`,
            ),
            'Replay finished successfully.',
          ].join('\n')
        : entry.body,
    sender: null,
    status: entry.status ?? null,
    options: null,
    ts_ms: entry.tsMs + offset,
  })),
)
const tasks = demoTaskRows().map((row) => ({
  ...row,
  created_at: row.created_at + offset,
  updated_at: row.updated_at + offset,
}))
const shares = demo.shareItems
  .filter((row) => row.session_id && selected.has(row.session_id))
  .map((row) => ({ ...row, created_at_ms: row.created_at_ms + offset }))
const inboxItems = demo.inboxItems
  .filter((row) => row.session_id && selected.has(row.session_id))
  .map((row) => ({
    ...row,
    created_at_ms: row.created_at_ms + offset,
    last_repeat_ms: row.last_repeat_ms + offset,
  }))

const rowsByTable = {
  session: sessions,
  session_roster: roster,
  message: messages,
  project: rows.projects,
  worktree: rows.worktrees,
  machine: rows.machines,
  machine_config_catalog: rows.machineConfigCatalogs,
  task: tasks,
  share_item: shares,
  inbox_item: inboxItems,
} satisfies Partial<Record<keyof TeamMachineSchema['tables'], object[]>>

const snapshot = [
  { op: 'clear' },
  ...Object.entries(rowsByTable).flatMap(([tableName, rows]) =>
    rows.map((value) => ({ op: 'put', tableName, value })),
  ),
]
const cookie = 1
type PullPatchOp = { op: 'clear' } | { op: 'put' | 'del'; hash: string }
type PullRequestBody = {
  cookie: 1 | null
  queries?: { version: number; patch: PullPatchOp[] }
}

function parsePullRequest(value: unknown): PullRequestBody {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error('invalid pull request')
  const record = value as Record<string, unknown>
  const requestCookie = record.cookie
  if (requestCookie !== null && requestCookie !== cookie) throw new Error('invalid pull cookie')
  let queries: PullRequestBody['queries']
  if (record.queries !== undefined) {
    if (!record.queries || typeof record.queries !== 'object' || Array.isArray(record.queries)) {
      throw new Error('invalid pull queries')
    }
    const q = record.queries as Record<string, unknown>
    if (typeof q.version !== 'number' || !Number.isInteger(q.version) || !Array.isArray(q.patch)) {
      throw new Error('invalid pull queries payload')
    }
    const patch: PullPatchOp[] = q.patch.map((entry) => {
      if (!entry || typeof entry !== 'object' || Array.isArray(entry)) throw new Error('invalid pull patch op')
      const op = (entry as Record<string, unknown>).op
      if (op === 'clear') return { op: 'clear' }
      const hash = (entry as Record<string, unknown>).hash
      if ((op === 'put' || op === 'del') && typeof hash === 'string') return { op, hash }
      throw new Error('invalid pull patch entry')
    })
    queries = { version: q.version, patch }
  }
  return { cookie: requestCookie, queries }
}

const server = Bun.serve({
  hostname: '127.0.0.1',
  port,
  routes: {
    '/health': Response.json({ ok: true }),
    '/api/version': Response.json({ version: '0.0.0-startup-fixture' }),
    '/api/zero/health': Response.json({
      ok: true,
      schema: { fingerprint: teamMachineZeroSchemaFingerprint, publication: { compatible: true } },
    }),
    '/api/accounts': Response.json({ providers: [] }),
    '/api/fleet/endpoints': Response.json({ version: 1, refreshed_at: time, machines: [] }),
  },
  async fetch(request, server) {
    const pathname = new URL(request.url).pathname
    if (pathname === '/ws' || pathname.endsWith('/wake')) {
      return server.upgrade(request) ? undefined : new Response(null, { status: 426 })
    }
    if (
      !pathname.startsWith('/zero/') ||
      !pathname.endsWith('/pull') ||
      request.method !== 'POST'
    ) {
      return new Response(null, { status: 404 })
    }
    const body = parsePullRequest(await request.json())
    const deliver = body.cookie === null && !values.replay
    console.log(
      JSON.stringify({
        event: 'pull',
        cookie: body.cookie,
        rows: deliver ? snapshot.length - 1 : 0,
        queries: body.queries?.patch.length ?? 0,
      }),
    )
    return Response.json({
      cookie,
      lastMutationIDChanges: {},
      rowsPatch: deliver ? snapshot : [],
      ...(body.queries ? { gotQueries: body.queries } : {}),
    })
  },
  websocket: { message() {} },
})
console.log(
  JSON.stringify({
    origin: server.url.origin,
    time,
    replay: !!values.replay,
    rows: Object.fromEntries(
      Object.entries(rowsByTable).map(([name, values]) => [name, values.length]),
    ),
    snapshotBytes: Buffer.byteLength(JSON.stringify(snapshot)),
    firstTitle: sessions[0]?.title,
  }),
)
