import { Zero } from 'limesync/zero'
import { createMutators } from 'limesync/data'
import { spawn } from 'node:child_process'
import { teamMachineZeroSchema } from '../features/tm/zeroSchema'
import { models } from 'limesync:app'
import { readOptionalServeToken } from './lib/daemon'

type TimelineEntry = {
  id: string
  role?: string
  kind?: string
  text?: string
}

type ChaosZero = Zero<typeof teamMachineZeroSchema, ReturnType<typeof clientMutators>>

const root = new URL('../..', import.meta.url).pathname.replace(/\/$/, '')
const baseUrl = process.env.TM_URL ?? 'http://127.0.0.1:7777'
const zeroUrl = process.env.TM_ZERO_URL ?? `${baseUrl.replace(/\/+$/, '')}/zero`
const runId = `zero-chaos-${Date.now().toString(36)}`
const spawnedSessions: string[] = []
const sentMarkers: Array<{ sessionId: string; marker: string; clientMessageId: string }> = []
const SERVER_MUTATION_TIMEOUT_MS = 12_000
const serverMutationDiagnostics: string[] = []

function clientMutators() {
  return createMutators({
    models,
    environment: 'client',
    asyncTasks: [],
  } as never)
}

function daemonToken() {
  return readOptionalServeToken()
}

function headers() {
  const token = daemonToken()
  return token ? { authorization: `Bearer ${token}` } : undefined
}

async function json<T>(path: string, init: RequestInit = {}): Promise<T> {
  const response = await fetch(`${baseUrl}${path}`, {
    ...init,
    headers: { ...headers(), ...(init.headers as Record<string, string> | undefined) },
  })
  if (!response.ok) {
    throw new Error(`${init.method ?? 'GET'} ${path} failed ${response.status}: ${await response.text()}`)
  }
  return response.json() as Promise<T>
}

function run(command: string, args: string[], opts: { allowFail?: boolean } = {}) {
  return new Promise<{ stdout: string; stderr: string }>((resolve, reject) => {
    const child = spawn(command, args, { cwd: root, stdio: ['ignore', 'pipe', 'pipe'] })
    let stdout = ''
    let stderr = ''
    child.stdout.on('data', (chunk) => {
      stdout += String(chunk)
    })
    child.stderr.on('data', (chunk) => {
      stderr += String(chunk)
    })
    child.on('error', reject)
    child.on('close', (code) => {
      if (code === 0 || opts.allowFail) resolve({ stdout, stderr })
      else reject(new Error(`${command} ${args.join(' ')} failed ${code}\n${stderr || stdout}`))
    })
  })
}

async function spawnFakeAgent(name: string) {
  const script = [
    `printf '${name} ready\\n'`,
    'while IFS= read -r line; do',
    `  printf '${name} saw: %s\\n' "$line"`,
    'done',
  ].join('\n')
  const { stdout } = await run('tm', [
    'run',
    '--quiet',
    '--permissions',
    'global:worker',
    '--no-sidecars',
    '--cwd',
    root,
    '--inline-mode',
    'terminal',
    '--inline-capture-provider-raw',
    'false',
    '--',
    'bash',
    '-lc',
    script,
  ])
  const sessionId = stdout.trim().split(/\s+/).at(-1)
  if (!sessionId) throw new Error(`tm run returned no session id: ${stdout}`)
  spawnedSessions.push(sessionId)
  await eventually(async () => {
    const record = await json<{ id: string; live: boolean }>(`/api/sessions/${sessionId}`)
    if (!record.live) throw new Error(`${sessionId} not live yet`)
  }, 15_000)
  return sessionId
}

function createZero(label: string): ChaosZero {
  const zero = new Zero({
    server: zeroUrl,
    userID: 'team-machine',
    auth: daemonToken(),
    schema: teamMachineZeroSchema,
    mutators: clientMutators(),
    kvStore: 'mem',
    storageKey: `${runId}-${label}`,
  })
  return zero
}

async function zeroSend(zero: ChaosZero, sessionId: string, marker: string) {
  const clientMessageId = `local:${sessionId}:${Date.now()}:${Math.random().toString(36).slice(2)}`
  sentMarkers.push({ sessionId, marker, clientMessageId })
  const result = zero.mutate.message.send({
    id: clientMessageId,
    sessionId,
    text: marker,
    tsMs: Date.now(),
  })
  await result.client
  watchMutationServer(result.server, marker)
  return clientMessageId
}

function watchMutationServer(server: Promise<unknown>, marker: string) {
  let settled = false
  const timeout = setTimeout(() => {
    if (settled) return
    serverMutationDiagnostics.push(`message.send server promise timed out for ${marker}`)
  }, SERVER_MUTATION_TIMEOUT_MS)
  server
    .catch((error: unknown) => {
      serverMutationDiagnostics.push(
        `message.send server promise rejected for ${marker}: ${String(
          error instanceof Error ? error.message : error
        )}`
      )
    })
    .finally(() => {
      settled = true
      clearTimeout(timeout)
    })
}

async function closeZero(zero: ChaosZero, label: string) {
  await Promise.race([
    zero.close(),
    new Promise((resolve) =>
      setTimeout(() => {
        serverMutationDiagnostics.push(`zero.close timed out for ${label}`)
        resolve(undefined)
      }, 3_000)
    ),
  ])
}

async function assertTimelineHas(sessionId: string, marker: string, clientMessageId?: string) {
  await eventually(async () => {
    const timeline = await json<{ entries: TimelineEntry[] }>(
      `/api/sessions/${encodeURIComponent(sessionId)}/timeline?since_seq=0`
    )
    const match = timeline.entries.find((entry) => entry.role === 'user' && entry.text === marker)
    if (!match) throw new Error(`${sessionId} missing marker ${marker}`)
    if (clientMessageId && match.id !== clientMessageId) {
      throw new Error(`${marker} landed with id ${match.id}, expected ${clientMessageId}`)
    }
  }, 30_000)
}

async function eventually(assertion: () => Promise<void>, timeoutMs: number) {
  const started = Date.now()
  let lastError: unknown
  while (Date.now() - started < timeoutMs) {
    try {
      await assertion()
      return
    } catch (error) {
      lastError = error
      await new Promise((resolve) => setTimeout(resolve, 500))
    }
  }
  throw lastError instanceof Error ? lastError : new Error(String(lastError))
}

async function restartDaemon() {
  await run('tm', ['daemon', 'restart'])
  await eventually(async () => {
    const response = await fetch(`${baseUrl}/health`)
    if (!response.ok) throw new Error(`daemon health failed ${response.status}`)
  }, 30_000)
}

async function scenarioNormalBurst(sessions: string[]) {
  console.log('[zero-chaos] scenario: normal burst across chats')
  const zero = createZero('normal')
  try {
    for (let i = 0; i < 8; i++) {
      const sessionId = sessions[i % sessions.length]!
      const marker = `${runId}:normal:${i}`
      const id = await zeroSend(zero, sessionId, marker)
      await assertTimelineHas(sessionId, marker, id)
    }
  } finally {
    await closeZero(zero, 'normal')
  }
}

async function scenarioClientRestart(sessions: string[]) {
  console.log('[zero-chaos] scenario: close app / reopen app')
  let zero = createZero('restart-a')
  const markerA = `${runId}:restart:first`
  const idA = await zeroSend(zero, sessions[0]!, markerA)
  await assertTimelineHas(sessions[0]!, markerA, idA)
  await closeZero(zero, 'restart-a')

  zero = createZero('restart-b')
  const markerB = `${runId}:restart:followup`
  const idB = await zeroSend(zero, sessions[0]!, markerB)
  await assertTimelineHas(sessions[0]!, markerB, idB)
  await closeZero(zero, 'restart-b')
}

async function scenarioDaemonRestart(sessions: string[]) {
  console.log('[zero-chaos] scenario: daemon restart between follow-up sends')
  let zero = createZero('daemon-a')
  const before = `${runId}:daemon:before`
  const beforeId = await zeroSend(zero, sessions[1]!, before)
  await assertTimelineHas(sessions[1]!, before, beforeId)
  await restartDaemon()
  await closeZero(zero, 'daemon-a')
  zero = createZero('daemon-b')
  const after = `${runId}:daemon:after`
  const afterId = await zeroSend(zero, sessions[1]!, after)
  await assertTimelineHas(sessions[1]!, after, afterId)
  await closeZero(zero, 'daemon-b')
}

async function scenarioHighTraffic(sessions: string[]) {
  console.log('[zero-chaos] scenario: interleaved user sends and fake agent output')
  const zero = createZero('traffic')
  try {
    for (let i = 0; i < 12; i++) {
      const sessionId = sessions[i % sessions.length]!
      const marker = `${runId}:traffic:${i}`
      const id = await zeroSend(zero, sessionId, marker)
      await assertTimelineHas(sessionId, marker, id)
    }
  } finally {
    await closeZero(zero, 'traffic')
  }
}

async function cleanup() {
  for (const sessionId of spawnedSessions) {
    await run('tm', ['stop', sessionId], { allowFail: true }).catch(() => {})
  }
}

async function main() {
  console.log(`[zero-chaos] run ${runId}`)
  const sessions = [await spawnFakeAgent(`${runId}-a`), await spawnFakeAgent(`${runId}-b`)]
  try {
    await scenarioNormalBurst(sessions)
    await scenarioClientRestart(sessions)
    await scenarioDaemonRestart(sessions)
    await scenarioHighTraffic(sessions)
  } finally {
    await cleanup()
  }
  for (const diagnostic of serverMutationDiagnostics) {
    console.warn(`[zero-chaos] diagnostic: ${diagnostic}`)
  }
  console.log(`[zero-chaos] PASS markers=${sentMarkers.length}`)
}

main()
  .then(() => process.exit(0))
  .catch(async (error) => {
    console.error('[zero-chaos] FAIL', error)
    await cleanup()
    process.exit(1)
  })
