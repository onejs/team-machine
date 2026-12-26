import { writeAtomicPrivate } from './lib/claude-home'
import { spawn, spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import {
  accessSync,
  closeSync,
  constants as fsConstants,
  existsSync,
  fstatSync,
  lstatSync,
  mkdirSync,
  openSync,
  readFileSync,
  realpathSync,
  rmdirSync,
  rmSync,
  statSync,
} from 'node:fs'
import { basename, delimiter, dirname, isAbsolute, join, resolve } from 'node:path'
import {
  defineHarness,
  type HarnessAccountIdentity,
  type HarnessCredentialsInput,
  type HarnessCredentialsResult,
  type HarnessInstallInput,
  type HarnessInstallResult,
  type HarnessLoginInput,
  type HarnessLoginResult,
  type HarnessPrepareHomeInput,
  type HarnessPrepareHomeResult,
  type HarnessSignedInInput,
  type HarnessSignedInResult,
  type HarnessUpdateInput,
  type HarnessUpdateResult,
  type HarnessUsageInput,
  type HarnessUsageResult,
  type HarnessVersionInput,
  type HarnessVersionResult,
  type ScriptContext,
} from 'team-machine'

const OAUTH_TOKEN_FILE = '.oauth-token'
const CREDENTIALS_FILE = '.credentials.json'
const KEYCHAIN_BASE = 'Claude Code-credentials'
const MAX_CREDENTIAL_BYTES = 1024 * 1024
const CONFIG_LOCK_STALE_MS = 10_000

function isExecutable(path: string): boolean {
  try {
    accessSync(path, fsConstants.X_OK)
    return !lstatSync(path).isDirectory()
  } catch {
    return false
  }
}

function isWrapperDir(dir: string, stateDir: string): boolean {
  return resolve(dir) === resolve(stateDir, 'bin')
}

function resolveClaudeBinary(ctx: ScriptContext): string | null {
  const pathEnv = process.env.PATH ?? ''
  for (const dir of pathEnv.split(delimiter)) {
    if (!dir || isWrapperDir(dir, ctx.stateDir)) continue
    const candidate = join(dir, 'claude')
    if (isExecutable(candidate)) return candidate
  }
  const fallback = join(ctx.loginHome, '.local/bin/claude')
  return isExecutable(fallback) ? fallback : null
}

// a timed-out probe (for example claude auth status blocked on a locked keychain) must reap its whole
// process group so child security helpers do not survive reparented to pid 1.
export async function runProcess(
  bin: string,
  args: string[],
  env: Record<string, string | undefined> = {},
  cwd?: string,
  timeout = 60_000,
): Promise<{ ok: boolean; status: number | null; out: string; err: string; error?: string }> {
  return await new Promise((resolvePromise) => {
    const child = spawn(bin, args, {
      cwd,
      detached: process.platform !== 'win32',
      env: { ...process.env, TM_NO_WRAP: '1', ...env },
      stdio: ['ignore', 'pipe', 'pipe'],
    })
    let out = ''
    let err = ''
    let error: string | undefined
    let settled = false
    let killGrace: ReturnType<typeof setTimeout> | undefined
    const killGroup = (signal: NodeJS.Signals) => {
      if (child.pid === undefined) return
      if (process.platform !== 'win32') {
        try {
          process.kill(-child.pid, signal)
          return
        } catch {}
      }
      try {
        child.kill(signal)
      } catch {}
    }
    const timer = setTimeout(() => {
      error = `timed out after ${timeout}ms`
      killGroup('SIGTERM')
      killGrace = setTimeout(() => killGroup('SIGKILL'), 1_000)
    }, timeout)
    const finish = (status: number | null) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      if (killGrace) clearTimeout(killGrace)
      resolvePromise({ ok: status === 0 && !error, status, out: out.trim(), err: err.trim(), error })
    }
    child.stdout?.setEncoding('utf8')
    child.stderr?.setEncoding('utf8')
    child.stdout?.on('data', (chunk) => {
      out += chunk
    })
    child.stderr?.on('data', (chunk) => {
      err += chunk
    })
    child.on('error', (caught) => {
      error = caught.message
      finish(null)
    })
    child.on('close', (code) => {
      if (process.platform !== 'win32') killGroup('SIGKILL')
      finish(code)
    })
  })
}

async function readBinaryVersion(bin: string): Promise<string | null> {
  const result = await runProcess(bin, ['--version'], {}, undefined, 4_000)
  if (!result.ok) return null
  const first = (result.out || result.err)
    .split('\n')
    .map((line) => line.trim())
    .find(Boolean)
  return first ?? 'version unavailable'
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function normalizeHome(home?: string): string | null {
  const trimmed = home?.trim()
  return trimmed && trimmed.length > 0 ? trimmed : null
}

function configPath(home: string | null, ctx: ScriptContext): string {
  return home ? join(home, '.claude.json') : join(ctx.home, '.claude.json')
}

function settingsPath(home: string | null, ctx: ScriptContext): string {
  return home ? join(home, 'settings.json') : join(ctx.home, '.claude', 'settings.json')
}

function keychainService(home: string | null): string {
  if (!home) return KEYCHAIN_BASE
  const hex = createHash('sha256').update(home).digest('hex').slice(0, 8)
  return `${KEYCHAIN_BASE}-${hex}`
}

function readKeychainCredentials(home: string | null, ctx: ScriptContext): Buffer | null {
  if (!ctx.useKeychain || ctx.platform !== 'darwin') return null
  const service = keychainService(home)
  const result = spawnSync(
    '/usr/bin/security',
    ['find-generic-password', '-s', service, '-w'],
    { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], timeout: 5_000 },
  )
  if (result.status !== 0) return null
  const creds = (result.stdout ?? '').trim()
  if (!creds.startsWith('{') || !creds.includes('claudeAiOauth')) return null
  return Buffer.from(creds, 'utf8')
}

function deleteKeychainCredentials(
  home: string | null,
  ctx: ScriptContext,
  strict: boolean,
): void {
  if (!ctx.useKeychain || ctx.platform !== 'darwin') return
  const service = keychainService(home)
  const result = spawnSync(
    '/usr/bin/security',
    ['delete-generic-password', '-s', service],
    { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], timeout: 5_000 },
  )
  if (strict && result.status !== 0) {
    throw new Error(
      `delete Claude Keychain item ${service}: ${(result.stderr ?? '').trim()}`,
    )
  }
}

const MAX_CONFIG_BYTES = 16 * 1024 * 1024

function readRegularFile(path: string, maxBytes = MAX_CREDENTIAL_BYTES): Buffer | null {
  let fd: number
  try {
    fd = openSync(path, fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW ?? 0))
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code
    if (code === 'ENOENT') return null
    if (code === 'ELOOP') throw new Error(`${path} must be a regular file, not a symlink`)
    throw error
  }
  try {
    const stat = fstatSync(fd)
    if (!stat.isFile()) {
      throw new Error(`${path} must be a regular file`)
    }
    if (stat.size > maxBytes) {
      throw new Error(`${path} exceeds maximum credential size`)
    }
    return readFileSync(fd)
  } finally {
    closeSync(fd)
  }
}

function readOauthToken(home: string | null): string | null {
  if (!home) return null
  try {
    const bytes = readRegularFile(join(home, OAUTH_TOKEN_FILE))
    if (!bytes) return null
    const raw = bytes.toString('utf8').trim()
    return raw.length > 0 ? raw : null
  } catch {
    return null
  }
}

function decodeClaudeIdentity(path: string): HarnessAccountIdentity | null {
  let parsed: unknown
  try {
    const bytes = readRegularFile(path, MAX_CONFIG_BYTES)
    if (!bytes) return null
    parsed = JSON.parse(bytes.toString('utf8'))
  } catch {
    return null
  }
  if (!isObject(parsed) || !isObject(parsed.oauthAccount)) return null
  const account = parsed.oauthAccount
  return {
    email: typeof account.emailAddress === 'string' ? account.emailAddress : undefined,
    accountId: typeof account.accountUuid === 'string' ? account.accountUuid : undefined,
    subject: typeof parsed.userID === 'string' ? parsed.userID : undefined,
  }
}

async function withConfigLock<T>(path: string, fn: () => T): Promise<T> {
  let target = path
  try {
    target = realpathSync(path)
  } catch {
    // file may not exist yet
  }
  const lockDir = `${target}.lock`
  let delay = 20
  let acquired = false
  for (let attempt = 0; attempt < 12; attempt++) {
    try {
      mkdirSync(lockDir)
      acquired = true
      break
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'EEXIST') {
        throw new Error(`lock ${lockDir}: ${error instanceof Error ? error.message : String(error)}`)
      }
      try {
        const ageMs = Date.now() - statSync(lockDir).mtimeMs
        if (ageMs > CONFIG_LOCK_STALE_MS) {
          try {
            rmdirSync(lockDir)
          } catch {
            // raced another process
          }
          continue
        }
      } catch {
        continue
      }
      await new Promise((done) => setTimeout(done, delay))
      delay = Math.min(delay * 2, 500)
    }
  }
  if (!acquired) {
    throw new Error(`config lock ${lockDir} is held by another process`)
  }
  try {
    return fn()
  } finally {
    try {
      rmdirSync(lockDir)
    } catch {
      // best effort
    }
  }
}

async function updateJson(
  path: string,
  edit: (doc: Record<string, unknown>) => boolean,
): Promise<void> {
  const parent = dirname(path)
  if (parent && parent !== '.') {
    mkdirSync(parent, { recursive: true })
  }
  await withConfigLock(path, () => {
    let doc: unknown
    if (existsSync(path)) {
      const bytes = readRegularFile(path, MAX_CONFIG_BYTES)
      try {
        doc = JSON.parse((bytes ?? Buffer.from('{}')).toString('utf8'))
      } catch {
        throw new Error(`parse ${path}: invalid JSON`)
      }
    } else {
      doc = {}
    }
    if (!isObject(doc)) {
      throw new Error(`claude settings at ${path} must be an object`)
    }
    if (!edit(doc)) return
    writeAtomicPrivate(path, Buffer.from(JSON.stringify(doc), 'utf8'))
  })
}

function trustKey(cwd: string): string {
  try {
    return realpathSync(cwd)
  } catch {
    return cwd
  }
}

function linkedWorktreeMainRoot(cwd: string): string | null {
  let current = resolve(cwd)
  let dotgit: string | null = null
  while (true) {
    const candidate = join(current, '.git')
    if (existsSync(candidate)) {
      dotgit = candidate
      break
    }
    const parent = dirname(current)
    if (parent === current) break
    current = parent
  }
  if (!dotgit) return null
  try {
    if (!statSync(dotgit).isFile()) return null
    const raw = readFileSync(dotgit, 'utf8').trim()
    if (!raw.startsWith('gitdir:')) return null
    const gitdirRaw = raw.slice('gitdir:'.length).trim()
    const gitdir = isAbsolute(gitdirRaw) ? gitdirRaw : join(dirname(dotgit), gitdirRaw)
    const commondir = readFileSync(join(gitdir, 'commondir'), 'utf8').trim()
    const common = realpathSync(join(gitdir, commondir))
    if (basename(common) !== '.git') return null
    return dirname(common)
  } catch {
    return null
  }
}

function setTrusted(doc: Record<string, unknown>, key: string): boolean {
  let projects = doc.projects
  if (projects === undefined) {
    projects = {}
    doc.projects = projects
  }
  if (!isObject(projects)) return false
  let entry = projects[key]
  if (entry === undefined) {
    entry = {}
    projects[key] = entry
  }
  if (!isObject(entry)) return false
  if (entry.hasTrustDialogAccepted === true) return false
  entry.hasTrustDialogAccepted = true
  return true
}

function seedKeys(
  doc: Record<string, unknown>,
  entries: Array<[string, unknown]>,
  preserveExisting: boolean,
): boolean {
  let modified = false
  for (const [key, value] of entries) {
    if (preserveExisting && Object.prototype.hasOwnProperty.call(doc, key)) continue
    if (JSON.stringify(doc[key]) !== JSON.stringify(value)) {
      doc[key] = value
      modified = true
    }
  }
  return modified
}

function trimProbeError(stderr: string): string {
  const first = stderr
    .split('\n')
    .map((line) => line.trim())
    .find(Boolean)
  if (!first) return 'claude auth status failed'
  return first.length > 240 ? `${first.slice(0, 237)}...` : first
}

async function claudeSignedIn({
  ctx,
  home: rawHome,
  env,
  probeCli,
}: HarnessSignedInInput): Promise<HarnessSignedInResult> {
  const home = normalizeHome(rawHome)
  const cfgPath = configPath(home, ctx)
  const identity = decodeClaudeIdentity(cfgPath)
  const cacheFiles = [cfgPath]
  if (!probeCli) {
    return { signedIn: null, identity, cacheFiles }
  }
  const bin = resolveClaudeBinary(ctx) ?? 'claude'
  const probeEnv: Record<string, string | undefined> = {
    CLAUDE_CODE_SANDBOXED: '1',
    ...(env ?? {}),
  }
  if (home && !probeEnv.CLAUDE_CONFIG_DIR) {
    probeEnv.CLAUDE_CONFIG_DIR = home
  }
  const result = await runProcess(bin, ['auth', 'status', '--json'], probeEnv, ctx.cwd, 15_000)
  let parsed: unknown = null
  try {
    parsed = JSON.parse(result.out)
  } catch {
    parsed = null
  }
  if (isObject(parsed) && typeof parsed.loggedIn === 'boolean') {
    return {
      signedIn: parsed.loggedIn,
      reason: parsed.loggedIn
        ? undefined
        : 'claude auth status reported loggedIn=false',
      identity,
      source: 'claude_auth_status',
      cacheFiles,
    }
  }
  if (!result.ok) {
    return {
      signedIn: null,
      reason: trimProbeError(result.err || result.error || ''),
      identity,
      source: 'claude_auth_status',
      cacheFiles,
    }
  }
  throw new Error('parse claude auth status: unrecognized output')
}

const WEEK_MS = 7 * 24 * 3_600_000

/**
 * Read the newest status line render that carries `rate_limits` from a
 * capture (one JSON render per line, earliest first; earlier renders and a
 * torn trailing line are skipped). The reset shown is the tighter window's:
 * at the five-hour reset only that window frees while a spent week stays
 * spent, so ties go to the week.
 */
export function claudeUsageFromCapture(capture: string): HarnessUsageResult | undefined {
  let found: HarnessUsageResult | undefined
  for (const line of capture.split('\n')) {
    let limits: any
    try {
      limits = JSON.parse(line.trim())?.rate_limits
    } catch {
      continue
    }
    const number = (value: unknown) => (typeof value === 'number' && Number.isFinite(value) ? value : undefined)
    const primaryUsed = number(limits?.five_hour?.used_percentage)
    const weeklyUsed = number(limits?.seven_day?.used_percentage)
    if (primaryUsed === undefined && weeklyUsed === undefined) continue
    // resets_at is epoch seconds, possibly fractional
    const reset = (value: unknown) => {
      const secs = number(value)
      return secs !== undefined && secs > 0 ? Math.round(secs * 1000) : undefined
    }
    const primaryReset = reset(limits.five_hour?.resets_at)
    const weeklyReset = reset(limits.seven_day?.resets_at)
    const primary = primaryUsed === undefined ? undefined : Math.max(0, 100 - primaryUsed)
    const weekly = weeklyUsed === undefined ? undefined : Math.max(0, 100 - weeklyUsed)
    const sessionTighter = weeklyUsed === undefined || (primaryUsed !== undefined && primaryUsed > weeklyUsed)
    found = {
      // an empty week stops everything; an empty five hours alone is a rate limit,
      // or the whole quota when no week is reported.
      status: weekly !== undefined && weekly <= 0
        ? 'quota_exceeded'
        : primary !== undefined && primary <= 0
          ? (weekly === undefined ? 'quota_exceeded' : 'rate_limited')
          : 'active',
      availablePrimaryPercent: primary,
      availableSecondaryPercent: weekly,
      primaryResetAtMs: primaryReset,
      secondaryResetAtMs: weeklyReset,
      secondaryWindowMs: WEEK_MS,
      resetAtMs: sessionTighter ? primaryReset ?? weeklyReset : weeklyReset ?? primaryReset,
      source: 'claude_statusline',
    }
  }
  return found
}

const CLAUDE_PARENT_IDENTITY_ENV = [
  'CLAUDECODE', 'CLAUDE_CODE_ENTRYPOINT', 'CLAUDE_CODE_SESSION_ID', 'CLAUDE_CODE_CHILD_SESSION', 'CLAUDE_CODE_EXECPATH',
  'CLAUDE_CODE_SSE_PORT', 'CLAUDE_CODE_MESSAGING_SOCKET', 'CLAUDE_CODE_MESSAGING_TOKEN', 'CLAUDE_CODE_BRIDGE_SESSION_ID', 'CLAUDE_EFFORT',
]

/**
 * Read the account's subscription windows from the JSON Claude Code feeds its
 * status line command. The probe runs against the account's own config dir
 * (no credential is copied anywhere); `--settings` swaps in a capture status
 * line without touching the account's settings file. `/usage` triggers the
 * usage fetch and Escape returns to the composer, whose next render carries
 * `rate_limits` (measured 2026-10-07). The screen itself is never read.
 */
async function claudeStatuslineProbe(ctx: ScriptContext, env: Record<string, string>, cwd: string): Promise<HarnessUsageResult> {
  const capturePath = join(cwd, `statusline-capture-${process.pid}-${Date.now()}.jsonl`)
  const quoted = `'${capturePath.replaceAll("'", `'\\''`)}'`
  const settings = { skipDangerousModePermissionPrompt: true, statusLine: { type: 'command', command: `tee -a ${quoted} >/dev/null` } }
  const childEnv: Record<string, string | undefined> = {
    ...process.env,
    PATH: (process.env.PATH ?? '').split(delimiter).filter((dir) => dir && !isWrapperDir(dir, ctx.stateDir)).join(delimiter),
    TERM: 'xterm-256color',
    TM_NO_WRAP: '1',
    CLAUDE_CODE_SANDBOXED: '1',
    ...env,
  }
  for (const key of CLAUDE_PARENT_IDENTITY_ENV) delete childEnv[key]
  const bin = resolveClaudeBinary(ctx) ?? 'claude'
  const child = Bun.spawn([bin, '--dangerously-skip-permissions', '--settings', JSON.stringify(settings)], {
    cwd,
    env: childEnv,
    // the screen is drained and ignored so the child never blocks on a full pty
    terminal: { cols: 120, rows: 60, data() {} },
  })
  let exited = false
  void child.exited.then(() => (exited = true))
  const deadline = Date.now() + 90_000
  const read = () => {
    try {
      return readFileSync(capturePath, 'utf8')
    } catch {
      return ''
    }
  }
  const alive = () => {
    if (exited) throw new Error('Claude usage probe exited before the status line reported')
  }
  const waitFor = async (budgetMs: number, ready: (capture: string) => boolean) => {
    const end = Math.min(deadline, Date.now() + budgetMs)
    for (;;) {
      alive()
      if (ready(read())) return true
      if (Date.now() >= end) return false
      await Bun.sleep(250)
    }
  }
  const pause = async (ms: number) => {
    const end = Math.min(deadline, Date.now() + ms)
    while (Date.now() < end) {
      alive()
      await Bun.sleep(Math.min(250, end - Date.now()))
    }
  }
  try {
    // the first render proves the session accepts input; it never carries rate_limits.
    await waitFor(20_000, (capture) => capture.trim() !== '')
    // a slow fetch that misses the first Escape lands in the second cycle.
    for (let cycle = 0; cycle < 2 && Date.now() < deadline; cycle++) {
      child.terminal!.write('\x1b[200~/usage\x1b[201~')
      await pause(700)
      child.terminal!.write('\r')
      await pause(10_000)
      child.terminal!.write('\x1b')
      if (await waitFor(15_000, (capture) => claudeUsageFromCapture(capture) !== undefined)) break
    }
    const capture = read()
    const usage = claudeUsageFromCapture(capture)
    if (usage) return usage
    // describe the capture without echoing it: renders carry session ids and transcript paths.
    const renders = capture.split('\n').filter((line) => line.trim()).length
    throw new Error(`read Claude status line capture (${renders} renders, none with usable rate_limits)`)
  } finally {
    try {
      process.kill(-child.pid, 'SIGKILL')
    } catch {
      child.kill('SIGKILL')
    }
    // macOS can leave a killed claude exiting indefinitely; the result never waits on it.
    await Promise.race([child.exited, Bun.sleep(2_000)])
    rmSync(capturePath, { force: true })
  }
}

// token logins probe like any other account: the status line carries the same
// rate_limits under a setup token as under subscription OAuth (2026-10-07).
async function claudeUsage({ ctx, env }: HarnessUsageInput): Promise<HarnessUsageResult> {
  const home = env.CLAUDE_CONFIG_DIR
  if (!home) throw new Error('Claude account probe has no CLAUDE_CONFIG_DIR')
  // a stable per-account workspace keeps the account's project history to one entry.
  const digest = createHash('sha256').update(home).digest('hex').slice(0, 12)
  const cwd = join(ctx.stateDir, 'sidecar-homes', `claude-account-probe-${digest}`, 'workspace')
  mkdirSync(cwd, { recursive: true })
  const auth = await claudeSignedIn({ ctx: { ...ctx, cwd }, home, env, probeCli: true })
  const source = auth.source ?? 'claude_auth_status'
  if (auth.signedIn === false) {
    return { status: 'signed_out', lastError: auth.reason ?? 'claude auth status reported loggedIn=false', source }
  }
  if (auth.signedIn !== true) return { status: 'unknown', lastError: auth.reason ?? 'probe exited unsuccessfully', source }
  try {
    return await claudeStatuslineProbe(ctx, env, cwd)
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error)
    return { status: 'unknown', lastError: `run claude status line usage probe: ${message}`, source: 'claude_statusline' }
  }
}

export default defineHarness({
  name: 'claude',
  loginHint: 'claude auth login',

  async version({ ctx }: HarnessVersionInput): Promise<HarnessVersionResult> {
    const bin = resolveClaudeBinary(ctx)
    if (!bin) return { installed: false, version: null, path: null }
    return { installed: true, version: await readBinaryVersion(bin), path: bin }
  },

  async install({ ctx }: HarnessInstallInput): Promise<HarnessInstallResult> {
    const existing = resolveClaudeBinary(ctx)
    if (existing) {
      return {
        installed: true,
        changed: false,
        version: await readBinaryVersion(existing),
        path: existing,
      }
    }
    const result = await runProcess(
      'bash',
      ['-o', 'pipefail', '-c', 'curl -fsSL https://claude.ai/install.sh | bash'],
      { HOME: ctx.loginHome },
      undefined,
      300_000,
    )
    if (!result.ok) {
      throw new Error(
        `claude install failed: ${(result.error || result.err || result.out).slice(-300)}`,
      )
    }
    const installed = resolveClaudeBinary(ctx)
    return {
      installed: installed !== null,
      changed: installed !== null,
      version: installed ? await readBinaryVersion(installed) : null,
      path: installed,
    }
  },

  async update({ ctx }: HarnessUpdateInput): Promise<HarnessUpdateResult> {
    const bin = resolveClaudeBinary(ctx)
    if (!bin) {
      return { updated: false, before: null, after: null, message: 'not installed' }
    }
    const before = await readBinaryVersion(bin)
    const result = await runProcess(bin, ['update'], {}, undefined, 600_000)
    const after = await readBinaryVersion(bin)
    if (!result.ok || !after) {
      const detail = (result.error || result.err || result.out)
        .slice(-300)
        .replace(/\s+/g, ' ')
      throw new Error(`claude update failed (${before ?? 'unknown'}): ${detail || 'unrunnable'}`)
    }
    return { updated: before !== after, before, after }
  },

  async login({ home }: HarnessLoginInput): Promise<HarnessLoginResult> {
    const tokenPath = join(home, OAUTH_TOKEN_FILE)
    let hasSetupToken = false
    try {
      lstatSync(tokenPath)
      hasSetupToken = true
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') {
        throw new Error(`inspect ${tokenPath}: ${error instanceof Error ? error.message : String(error)}`)
      }
    }
    if (hasSetupToken) {
      throw new Error(
        'this Claude profile uses a setup token; use `claude setup-token` and `tm account login claude <account> --oauth-token-stdin` to refresh it',
      )
    }
    return {
      browserOrigin: 'https://claude.com',
      command: 'claude',
      args: ['auth', 'login'],
      envRemove: ['CLAUDE_CODE_OAUTH_TOKEN'],
    }
  },

  async credentials({
    ctx,
    action,
    home: rawHome,
    file,
    contentBase64,
    primaryFile,
    force,
  }: HarnessCredentialsInput): Promise<HarnessCredentialsResult> {
    const home = normalizeHome(rawHome)
    switch (action) {
      case 'describe':
        return {
          primaryFiles: [CREDENTIALS_FILE, OAUTH_TOKEN_FILE],
          companionFiles: [],
          keychainItems: [{ service: keychainService(home) }],
        }
      case 'read': {
        if (file === CREDENTIALS_FILE) {
          const fromFile = home ? readRegularFile(join(home, CREDENTIALS_FILE)) : null
          const bytes = fromFile ?? readKeychainCredentials(home, ctx)
          if (!bytes) return {}
          return {
            primary: { path: CREDENTIALS_FILE, contentBase64: bytes.toString('base64') },
          }
        }
        if (!home) throw new Error('claude credential read requires an account home')
        const token = readRegularFile(join(home, OAUTH_TOKEN_FILE))
        if (token) {
          return {
            primary: { path: OAUTH_TOKEN_FILE, contentBase64: token.toString('base64') },
          }
        }
        const credPath = join(home, CREDENTIALS_FILE)
        const fromFile = readRegularFile(credPath)
        const fromKeychain = readKeychainCredentials(home, ctx)
        if (fromFile && fromKeychain && !fromFile.equals(fromKeychain)) {
          throw new Error(
            `${credPath} and its matching Claude Keychain item contain different credentials`,
          )
        }
        const chosen = fromFile ?? fromKeychain
        if (!chosen) {
          throw new Error(
            `no Claude credential found for ${home}; log in to this account first`,
          )
        }
        return {
          primary: { path: CREDENTIALS_FILE, contentBase64: chosen.toString('base64') },
        }
      }
      case 'validate': {
        const raw = Buffer.from(contentBase64 ?? '', 'base64')
        if (file === OAUTH_TOKEN_FILE) {
          const token = raw.toString('utf8')
          const valid =
            token.startsWith('sk-ant-oat01-') &&
            token.length > 32 &&
            /^[A-Za-z0-9_-]+$/.test(token)
          if (!valid) {
            return {
              valid: false,
              error:
                'oauth token must be one `claude setup-token` value starting with sk-ant-oat01-',
            }
          }
          return { valid: true }
        }
        try {
          const parsed = JSON.parse(raw.toString('utf8'))
          if (!isObject(parsed)) {
            return { valid: false, error: 'credential file must be a JSON object' }
          }
          return { valid: true }
        } catch {
          // never echo raw parser messages, which can quote secret bytes.
          return {
            valid: false,
            error: 'parse credential JSON: invalid JSON',
          }
        }
      }
      case 'checkRestore': {
        if (primaryFile !== CREDENTIALS_FILE) return { hasKeychainItem: false }
        const existing = readKeychainCredentials(home, ctx)
        if (!existing) return { hasKeychainItem: false }
        const incoming = Buffer.from(contentBase64 ?? '', 'base64')
        if (!existing.equals(incoming) && !force) {
          const target = home ? join(home, CREDENTIALS_FILE) : CREDENTIALS_FILE
          return {
            conflict: `${target} already contains a different credential; rerun with --force to replace it`,
            hasKeychainItem: true,
          }
        }
        return { hasKeychainItem: true }
      }
      case 'afterRestore': {
        if (primaryFile === CREDENTIALS_FILE) {
          deleteKeychainCredentials(home, ctx, true)
        }
        return {}
      }
      case 'cleanupKeychain': {
        deleteKeychainCredentials(home, ctx, false)
        return {}
      }
    }
  },

  signedIn: claudeSignedIn,

  async prepareHome({
    ctx,
    home: rawHome,
    cwd,
    purpose,
    readonly,
  }: HarnessPrepareHomeInput): Promise<HarnessPrepareHomeResult> {
    const home = normalizeHome(rawHome)
    const token = readOauthToken(home)
    const env: Record<string, string> = token ? { CLAUDE_CODE_OAUTH_TOKEN: token } : {}
    const cacheFiles = home ? [join(home, OAUTH_TOKEN_FILE)] : []

    if (readonly) {
      return { env, cacheFiles }
    }

    if (purpose === 'add' && home) {
      const sharedPath = join(ctx.home, '.ccs/shared/settings.json')
      if (existsSync(sharedPath)) {
        let shared: unknown
        try {
          shared = JSON.parse(readFileSync(sharedPath, 'utf8'))
        } catch {
          throw new Error(`parse ${sharedPath}: invalid JSON`)
        }
        if (!isObject(shared)) {
          throw new Error('shared claude settings must be an object')
        }
        if (Object.prototype.hasOwnProperty.call(shared, 'attribution')) {
          if (!isObject(shared.attribution)) {
            throw new Error('shared claude attribution must be an object')
          }
          await updateJson(settingsPath(home, ctx), (doc) =>
            seedKeys(doc, [['attribution', shared.attribution]], true),
          )
        }
      }
      return { env, cacheFiles }
    }

    if (purpose === 'launch') {
      const trustKeys: string[] = []
      if (cwd && cwd.trim()) {
        trustKeys.push(trustKey(cwd))
        const mainRoot = linkedWorktreeMainRoot(cwd)
        if (mainRoot) trustKeys.push(trustKey(mainRoot))
      }
      await updateJson(configPath(home, ctx), (doc) => {
        let modified = false
        for (const key of trustKeys) {
          if (setTrusted(doc, key)) modified = true
        }
        if (
          seedKeys(
            doc,
            [
              ['hasCompletedOnboarding', true],
              ['hasCompletedClaudeInChromeOnboarding', true],
            ],
            false,
          )
        ) {
          modified = true
        }
        return modified
      })
      await updateJson(settingsPath(home, ctx), (doc) =>
        seedKeys(doc, [['skipDangerousModePermissionPrompt', true]], false),
      )
    }

    return { env, cacheFiles }
  },
  usage: claudeUsage,
})
