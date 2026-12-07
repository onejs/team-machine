#!/usr/bin/env bun
import { readOptionalServeToken } from './lib/daemon'
import { spawn } from 'node:child_process'
import { launchChromium } from './playwright-launch.ts'

type Args = {
  baseUrl: string
  webUrl?: string
  cwd: string
  timeoutMs: number
  keep: boolean
  json: boolean
}

type TimelineEntry = {
  id: string
  role?: string
  text?: string
}

const root = new URL('../..', import.meta.url).pathname.replace(/\/$/, '')
const args = parseArgs(process.argv.slice(2))
const runId = `create-send-probe-${Date.now().toString(36)}`
const marker = `${runId}:${Math.random().toString(36).slice(2)}`
const clientMessageId = `local:${runId}`
const startedAt = Date.now()
let sessionId = ''

try {
  const createStart = Date.now()
  sessionId = await spawnProbeSession()
  const createReturnedMs = Date.now() - createStart
  await eventually(async () => {
    const record = await daemonJson<{ live?: boolean }>(`/api/sessions/${encodeURIComponent(sessionId)}`)
    if (!record.live) throw new Error(`${sessionId} is not live yet`)
  }, args.timeoutMs)
  const liveMs = Date.now() - createStart

  const sendStart = Date.now()
  if (args.webUrl) {
    await sendViaWebComposer()
  } else {
    await daemonJson(`/api/sessions/${encodeURIComponent(sessionId)}/send`, {
      method: 'POST',
      body: JSON.stringify({
        text: marker,
        enter: true,
        client_message_id: clientMessageId,
      }),
    })
  }
  const sendAcceptedMs = Date.now() - sendStart

  await eventually(async () => {
    const timeline = await daemonJson<{ entries: TimelineEntry[] }>(
      `/api/sessions/${encodeURIComponent(sessionId)}/timeline?since_seq=0`
    )
    const match = timeline.entries.find((entry) => entry.role === 'user' && entry.text === marker)
    if (!match) throw new Error('timeline marker not observed yet')
    if (match.id !== clientMessageId && !args.webUrl) {
      throw new Error(`timeline id ${match.id} did not match ${clientMessageId}`)
    }
  }, args.timeoutMs)
  const timelineObservedMs = Date.now() - sendStart

  await eventually(async () => {
    const terminal = await daemonJson<{ screen_text?: string }>(
      `/api/sessions/${encodeURIComponent(sessionId)}/terminal`
    )
    if (!terminal.screen_text?.includes(marker)) {
      throw new Error('terminal echo not observed yet')
    }
  }, args.timeoutMs)
  const terminalEchoMs = Date.now() - sendStart

  const result = {
    ok: true,
    mode: args.webUrl ? 'web-composer' : 'rest',
    runId,
    marker,
    sessionId,
    timingsMs: {
      createReturned: createReturnedMs,
      live: liveMs,
      sendAccepted: sendAcceptedMs,
      timelineObserved: timelineObservedMs,
      terminalEcho: terminalEchoMs,
      total: Date.now() - startedAt,
    },
  }
  printResult(result)
} finally {
  if (sessionId && !args.keep) {
    await run('tm', ['stop', sessionId], { allowFail: true })
  }
}

async function spawnProbeSession() {
  const script = [
    `printf '${runId} ready\\n'`,
    'while IFS= read -r line; do',
    `  printf 'probe saw: %s\\n' "$line"`,
    'done',
  ].join('\n')
  const { stdout } = await run('tm', [
    'run',
    '--quiet',
    '--permissions',
    'global:worker',
    '--no-sidecars',
    '--cwd',
    args.cwd,
    '--inline-mode',
    'terminal',
    '--inline-capture-provider-raw',
    'false',
    '--',
    'bash',
    '-lc',
    script,
  ])
  const id = stdout.trim().split(/\s+/).at(-1)
  if (!id) throw new Error(`tm run returned no session id: ${stdout}`)
  return id
}

async function sendViaWebComposer() {
  const browser = await launchChromium()
  try {
    const context = await browser.newContext({ viewport: { width: 1400, height: 950 } })
    await context.addInitScript(
      ({ baseUrl, token }) => {
        localStorage.setItem('agentbus:url', baseUrl)
        if (token) localStorage.setItem('agentbus:token', token)
      },
      { baseUrl: args.baseUrl, token: daemonToken() }
    )
    const page = await context.newPage()
    await page.goto(`${args.webUrl!.replace(/\/+$/, '')}/session/${encodeURIComponent(sessionId)}`, {
      waitUntil: 'domcontentloaded',
    })
    const input = page.locator('#team-machine-focus-composer\\:input, textarea').first()
    await input.waitFor({ state: 'visible', timeout: args.timeoutMs })
    await input.click()
    await input.fill(marker)
    await page.keyboard.press('Enter')
    await page.waitForTimeout(250)
  } finally {
    await browser.close()
  }
}

function daemonToken() {
  return readOptionalServeToken()
}

function daemonHeaders(initHeaders?: HeadersInit) {
  const headers = new Headers(initHeaders)
  headers.set('accept', 'application/json')
  if (!headers.has('content-type')) headers.set('content-type', 'application/json')
  const token = daemonToken()
  if (token) headers.set('authorization', `Bearer ${token}`)
  return headers
}

async function daemonJson<T>(path: string, init: RequestInit = {}): Promise<T> {
  const response = await fetch(`${args.baseUrl}${path}`, {
    ...init,
    headers: daemonHeaders(init.headers),
  })
  if (!response.ok) {
    throw new Error(`${init.method ?? 'GET'} ${path} failed ${response.status}: ${await response.text()}`)
  }
  return response.json() as Promise<T>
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

function run(command: string, commandArgs: string[], opts: { allowFail?: boolean } = {}) {
  return new Promise<{ stdout: string; stderr: string }>((resolve, reject) => {
    const child = spawn(command, commandArgs, { cwd: root, stdio: ['ignore', 'pipe', 'pipe'] })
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
      else reject(new Error(`${command} ${commandArgs.join(' ')} failed ${code}\n${stderr || stdout}`))
    })
  })
}

function parseArgs(argv: string[]): Args {
  const parsed: Args = {
    baseUrl: process.env.TM_URL || 'http://127.0.0.1:7777',
    cwd: root,
    timeoutMs: 30_000,
    keep: false,
    json: false,
  }
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]
    switch (arg) {
      case '--base-url':
        parsed.baseUrl = requiredValue(argv, ++i, arg).replace(/\/+$/, '')
        break
      case '--web-url':
        parsed.webUrl = requiredValue(argv, ++i, arg)
        break
      case '--cwd':
        parsed.cwd = requiredValue(argv, ++i, arg)
        break
      case '--timeout-ms':
        parsed.timeoutMs = Number(requiredValue(argv, ++i, arg))
        break
      case '--keep':
        parsed.keep = true
        break
      case '--json':
        parsed.json = true
        break
      case '-h':
      case '--help':
        printHelp()
        process.exit(0)
      default:
        throw new Error(`unknown arg: ${arg}`)
    }
  }
  return parsed
}

function requiredValue(argv: string[], index: number, flag: string) {
  const value = argv[index]
  if (!value) throw new Error(`${flag} requires a value`)
  return value
}

function printResult(result: unknown) {
  if (args.json) {
    console.log(JSON.stringify(result, null, 2))
    return
  }
  console.log('CREATE_SEND_PROBE_RESULT')
  console.log(JSON.stringify(result, null, 2))
}

function printHelp() {
  console.log(`Usage: bun scripts/create-send-probe.ts [options]

Spawns a throwaway bash session, sends a unique marker, and verifies daemon
timeline plus terminal echo. With --web-url, drives the web composer instead of
POST /api/sessions/:id/send.

Options:
  --base-url URL     Daemon URL (default: TM_URL or http://127.0.0.1:7777)
  --web-url URL      Web GUI URL for composer-path validation, e.g. http://localhost:4280
  --cwd PATH         CWD for the throwaway session (default: repo root)
  --timeout-ms N     Per-phase timeout (default: 30000)
  --keep             Do not stop the throwaway session on exit
  --json             Print only JSON
`)
}
