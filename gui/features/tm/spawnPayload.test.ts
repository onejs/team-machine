import { expect, test } from 'bun:test'
import { apiRespawnSessionBody, apiSpawnBody, TeamMachineClient } from './api'

test('canonical agent spawn preserves structured runner overrides', () => {
  expect(apiSpawnBody({
    agent: 'project:reviewer',
    runner: 'codex-sol',
    options: { effort: 'high', fast: false, note: '' },
    account: 'work',
  })).toEqual({
    command: [],
    agent: 'project:reviewer',
    runner: 'codex-sol',
    options: { effort: 'high', fast: false, note: '' },
    account: 'work',
  })
})

test('inline permissions are sent only when the caller supplies them', () => {
  expect(apiSpawnBody({})).toEqual({ command: [] })
  expect(apiSpawnBody({ permissions: 'project:review' })).toEqual({
    command: [],
    permissions: 'project:review',
  })
})

test('worktree spawn carries a stable retry identity', () => {
  expect(apiSpawnBody({ requestId: 'mobile-spawn-1' })).toEqual({
    command: [],
    request_id: 'mobile-spawn-1',
  })
})

test('worktree spawn carries an explicit session slug', () => {
  expect(apiSpawnBody({ slug: 'source-handoff' })).toEqual({
    command: [],
    slug: 'source-handoff',
  })
})

test('worktree spawn carries the parent so children nest instead of landing top-level', () => {
  expect(apiSpawnBody({ parentId: 's16874' })).toEqual({
    command: [],
    parent_id: 's16874',
  })
  expect(apiSpawnBody({ parentId: null })).toEqual({ command: [] })
  expect(apiSpawnBody({})).toEqual({ command: [] })
})

test('worktree spawn retries a lost response with the same request id', async () => {
  const originalFetch = globalThis.fetch
  const bodies: Record<string, unknown>[] = []
  globalThis.fetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
    bodies.push(JSON.parse(String(init?.body)) as Record<string, unknown>)
    if (bodies.length === 1) throw new Error('carrier closed before response')
    return Response.json({ session_id: 'p-created-on-first-request' })
  }) as typeof fetch

  try {
    const result = await new TeamMachineClient({
      baseUrl: 'https://working-tunnel.example.com',
      pin: '123456',
    }).spawnWorktree('tree-1')
    expect(result.session_id).toBe('p-created-on-first-request')
    expect(bodies).toHaveLength(2)
    expect(typeof bodies[0]?.request_id).toBe('string')
    expect(bodies[1]?.request_id).toBe(bodies[0]?.request_id)
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('session send retries a lost response through the direct daemon path', async () => {
  const originalFetch = globalThis.fetch
  const requests: { url: string; body: Record<string, unknown> }[] = []
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    requests.push({
      url: String(input),
      body: JSON.parse(String(init?.body)) as Record<string, unknown>,
    })
    if (requests.length === 1) throw new Error('carrier closed before response')
    return Response.json({ status: 'delivered' })
  }) as typeof fetch

  try {
    const delivery = await new TeamMachineClient({
      baseUrl: 'https://working-tunnel.example.com',
      pin: '123456',
    }).send('p-new', 'first message', true, 'local:p-new:1:1')
    expect(delivery.status).toBe('delivered')
    expect(requests).toHaveLength(2)
    expect(requests[0]?.url).toBe('https://working-tunnel.example.com/api/sessions/p-new/send')
    expect(requests[0]?.body).toEqual({
      text: 'first message',
      enter: true,
      client_message_id: 'local:p-new:1:1',
      bypass_attached_human: true,
    })
    expect(requests[1]?.body).toEqual(requests[0]?.body)
  } finally {
    globalThis.fetch = originalFetch
  }
})

test('respawn uses the same structured runner body as local and cloud callers', () => {
  expect(apiRespawnSessionBody({
    requestId: 'respawn-1',
    resume: true,
    promptOverride: 'continue',
    agent: 'project:reviewer',
    runner: 'codex-sol',
    options: { effort: 'high', fast: false, note: '' },
    account: 'work',
  })).toEqual({
    request_id: 'respawn-1',
    resume: true,
    prompt_override: 'continue',
    agent: 'project:reviewer',
    runner: 'codex-sol',
    options: { effort: 'high', fast: false, note: '' },
    account: 'work',
  })
})

test('a fresh respawn carries its handoff and selected model', () => {
  expect(apiRespawnSessionBody({
    requestId: 'replace-1',
    resume: false,
    handoff: 'continue the work',
    runner: 'codex',
    options: { model: 'gpt-6.1-sol', effort: 'high' },
  })).toEqual({
    request_id: 'replace-1',
    resume: false,
    handoff: 'continue the work',
    runner: 'codex',
    options: { model: 'gpt-6.1-sol', effort: 'high' },
  })
  expect(apiRespawnSessionBody({ resume: false, idle: true })).toEqual({
    resume: false,
    idle: true,
  })
  expect(apiRespawnSessionBody({ resume: false })).toEqual({ resume: false })
})

test('a cross-machine replace carries its target machine', () => {
  expect(apiRespawnSessionBody({
    requestId: 'replace-cross-1',
    resume: false,
    handoff: 'continue the work',
    runner: 'codex',
    targetMachine: 'mc-target',
  })).toEqual({
    request_id: 'replace-cross-1',
    resume: false,
    handoff: 'continue the work',
    runner: 'codex',
    target_machine: 'mc-target',
  })
  expect(apiRespawnSessionBody({ resume: false })).not.toHaveProperty('target_machine')
})

test('a confirmed resume carries confirm_resume instead of a summary mode', () => {
  expect(apiRespawnSessionBody({ resume: true, confirmResume: true })).toEqual({
    resume: true,
    confirm_resume: true,
  })
})
