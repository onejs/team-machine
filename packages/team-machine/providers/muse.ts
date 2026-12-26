import { spawnSync } from 'node:child_process'
import {
  chmodSync, copyFileSync, existsSync, linkSync, lstatSync, mkdirSync, mkdtempSync, readFileSync,
  readdirSync, realpathSync, renameSync, rmSync, symlinkSync, writeFileSync,
} from 'node:fs'
import { basename, dirname, join } from 'node:path'
import type {
  HarnessAccountIdentity,
  HarnessCredentialsInput,
  HarnessCredentialsResult,
  HarnessLoginInput,
  HarnessLoginResult,
  HarnessPrepareHomeInput,
  HarnessPrepareHomeResult,
  HarnessSignedInInput,
  HarnessSignedInResult,
  HarnessUsageInput,
  HarnessUsageResult,
  ScriptContext,
} from 'team-machine'
import {
  checkFileRestoreConflict,
  isObject,
  MAX_CREDENTIAL_BYTES,
  normalizeHome,
  readRegularCredential,
  toBlob,
} from './lib/credentials'
import { checked, inUse, nativeHarness, pathBinary, run } from './lib/native'

const MUSE_AUTH_FILE = 'config/muse/auth.json'
const VERSION_FILE = '.muse-version'
const NOTICE_FILE = '.muse-update-notice'

function installedMuseBinary(dir: string): string | null {
  const state = join(dir, VERSION_FILE)
  if (!existsSync(state)) return null
  const version = readFileSync(state, 'utf8').trim()
  if (!/^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(version)) throw new Error('invalid Muse version')
  return join(dir, `muse-bin-${version}`)
}

function updateMuse(ctx: ScriptContext, launcher: string, install = false) {
  if (!install) launcher = realpathSync(launcher)
  const dir = dirname(launcher)
  const vendorLauncher = join(dir, '.tm-muse-launcher')
  mkdirSync(dir, { recursive: true })
  const stage = mkdtempSync(join(dir, '.tm-muse-'))
  const stagedLauncher = join(stage, 'muse')
  try {
    if (install) {
      checked(
        run(ctx, 'curl', ['-fsSL', 'https://api.meta.ai/muse-launcher.sh', '-o', stagedLauncher], 120_000),
        'download launcher failed',
      )
      chmodSync(stagedLauncher, 0o755)
    } else {
      copyFileSync(existsSync(vendorLauncher) ? vendorLauncher : launcher, stagedLauncher)
      const previous = installedMuseBinary(dir)
      if (previous && existsSync(previous)) {
        symlinkSync(previous, join(stage, basename(previous)))
        copyFileSync(join(dir, VERSION_FILE), join(stage, VERSION_FILE))
      }
      if (existsSync(join(dir, NOTICE_FILE))) copyFileSync(join(dir, NOTICE_FILE), join(stage, NOTICE_FILE))
    }
    // the vendor launcher removes prior native binaries beside itself.
    checked(run(ctx, stagedLauncher, ['--version'], 600_000, {
      MUSE_SYNC_UPDATE: '1', MUSE_NO_AUTO_UPDATE: '0', MUSE_LAUNCHER_INSTALL: '0',
    }), 'update failed')
    const candidate = installedMuseBinary(stage)
    if (!candidate || !existsSync(candidate)) throw new Error('Muse update produced no executable')
    const dest = join(dir, basename(candidate))
    if (!existsSync(dest)) {
      try {
        linkSync(candidate, dest)
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error
      }
    }
    for (const entry of ['.muse-release-info.json', '.muse-update-checked-at', NOTICE_FILE, VERSION_FILE]) {
      const staged = join(stage, entry)
      if (existsSync(staged)) renameSync(staged, join(dir, entry))
    }
    renameSync(stagedLauncher, vendorLauncher)
    const publicLauncher = join(stage, 'launch')
    const quoted = `'${vendorLauncher.replaceAll("'", "'\\''")}'`
    writeFileSync(publicLauncher, `#!/bin/sh\nexport MUSE_NO_AUTO_UPDATE=1 MUSE_LAUNCHER_INSTALL=0\nexec ${quoted} "$@"\n`, { mode: 0o755 })
    renameSync(publicLauncher, launcher)
    // the newest older binary stays: a launcher that read its name before this update may be about to exec it.
    const age = (entry: string) => lstatSync(join(dir, entry)).mtimeMs
    const older = readdirSync(dir)
      .filter((entry) => entry.startsWith('muse-bin-') && entry !== basename(dest))
      .sort((a, b) => age(b) - age(a))
    for (const entry of older.slice(1)) {
      if (!inUse(ctx, join(dir, entry))) rmSync(join(dir, entry), { force: true })
    }
  } finally {
    rmSync(stage, { recursive: true, force: true })
  }
}

function ensureProfileDirs(home: string): void {
  for (const sub of ['config', 'data']) {
    const dir = join(home, sub)
    const stat = lstatSync(dir, { throwIfNoEntry: false })
    if (stat?.isSymbolicLink()) {
      throw new Error(`${dir} is a symlink; replace it with a real directory so the profile is isolated`)
    }
    mkdirSync(dir, { recursive: true })
  }
}

function readMuseKeychain(ctx: ScriptContext): Record<string, unknown> {
  if (ctx.platform !== 'darwin' || !ctx.useKeychain) {
    throw new Error('Muse Keychain credential must be exported on its source Mac')
  }
  const res = spawnSync(
    '/usr/bin/security',
    ['find-generic-password', '-s', 'ai.meta.dev.credentials', '-a', 'meta', '-w'],
    { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], timeout: 5_000 },
  )
  if (res.status !== 0) {
    throw new Error(
      'Muse Keychain credential is unavailable; unlock the login Keychain or log in with the account\'s file backend first',
    )
  }
  let parsed: unknown
  try {
    parsed = JSON.parse((res.stdout ?? '').trim())
  } catch {
    // never echo Bun's JSON parse error, which can quote secret bytes.
    throw new Error('parse Muse Keychain credential JSON')
  }
  if (!isObject(parsed)) {
    throw new Error('Muse Keychain credential must be an object')
  }
  return parsed
}

function exportMuseCredential(bytes: Buffer, ctx: ScriptContext): Buffer {
  let doc: unknown
  try {
    doc = JSON.parse(bytes.toString('utf8'))
  } catch {
    throw new Error('parse Muse credential JSON')
  }
  if (!isObject(doc) || !isObject(doc.providers) || !isObject(doc.providers.meta)) {
    throw new Error('Muse credential has no meta provider')
  }
  const meta = doc.providers.meta as Record<string, unknown>
  if (meta.storage === 'keychain') {
    const secret = readMuseKeychain(ctx)
    const identity = typeof meta.user_email === 'string' && meta.user_email.trim() ? meta.user_email : null
    if (!identity) {
      throw new Error('Muse Keychain profile has no identity; log in with the account\'s file backend first')
    }
    if (secret.user_email !== identity) {
      throw new Error('Muse Keychain identity differs from this profile; log in with the account\'s file backend first')
    }
    Object.assign(meta, secret)
  }
  meta.storage = 'file'
  return Buffer.from(JSON.stringify(doc), 'utf8')
}

function museAuthPath(home: string | null, ctx: ScriptContext): string {
  if (home) return join(home, MUSE_AUTH_FILE)
  const xdgConfig = process.env.XDG_CONFIG_HOME?.trim() || join(ctx.home, '.config')
  return join(xdgConfig, 'muse/auth.json')
}

function museProfileEnv(home: string, ctx: ScriptContext): Record<string, string> {
  const configDir = join(home, 'config')
  const dataDir = join(home, 'data')
  const env: Record<string, string> = {
    TM_MUSE_HOME: home,
    XDG_CONFIG_HOME: configDir,
    XDG_DATA_HOME: dataDir,
    MUSE_HOME: join(dataDir, 'muse'),
    MUSE_AUTH_PATH: join(configDir, 'muse/auth.json'),
    TBH_CREDENTIAL_BACKEND: 'file',
  }
  // Preserve mise roots before XDG isolation redirects ~/.config and ~/.local/share.
  const misePairs: [string, string, string][] = [
    ['MISE_CONFIG_DIR', 'XDG_CONFIG_HOME', '.config'],
    ['MISE_DATA_DIR', 'XDG_DATA_HOME', '.local/share'],
  ]
  for (const [miseKey, xdgKey, fallback] of misePairs) {
    const existing = process.env[miseKey]?.trim()
    if (existing) {
      env[miseKey] = existing
    } else {
      const base = process.env[xdgKey]?.trim() || join(ctx.home || ctx.loginHome, fallback)
      env[miseKey] = join(base, 'mise')
    }
  }
  return env
}

const WEEK_MS = 7 * 24 * 3_600_000
// the subscription's short window is 300 minutes; a refusal resetting later
// than that names the weekly window.
const PRIMARY_WINDOW_MS = 300 * 60_000

type MuseWindow = { usedPercent?: unknown; resetsAtMs?: unknown }

/** What one probe turn measured: a usage block, or the quota refusal that replaced it. */
export type MuseObservation =
  | { usage: { window?: MuseWindow; weekly?: MuseWindow } }
  | { quotaResetsAtMs: number | undefined }

/**
 * Map a probe observation onto the account usage shape: the short window is
 * the primary and the rolling week the secondary. The reset shown is the one
 * that unblocks the account: the weekly one when it is spent, else the short one.
 */
export function museUsageFromObservation(observation: MuseObservation, now: number): HarnessUsageResult {
  const source = 'muse_subscription'
  if ('quotaResetsAtMs' in observation) {
    // an exhausted subscription refuses the turn itself, so the refusal and
    // its reset are the measurement.
    const reset = observation.quotaResetsAtMs
    const weekly = reset !== undefined && reset > now + PRIMARY_WINDOW_MS
    return weekly
      ? { status: 'quota_exceeded', availableSecondaryPercent: 0, secondaryResetAtMs: reset, resetAtMs: reset, source }
      : { status: 'quota_exceeded', availablePrimaryPercent: 0, primaryResetAtMs: reset, resetAtMs: reset, source }
  }
  const { window, weekly } = observation.usage
  if (!window) throw new Error('subscription usage has no window')
  if (!weekly) throw new Error('subscription usage has no weekly')
  if (typeof window.usedPercent !== 'number') throw new Error('subscription usage window has no usedPercent')
  if (typeof weekly.usedPercent !== 'number') throw new Error('subscription usage weekly has no usedPercent')
  const left = (used: number) => Math.min(100, Math.max(0, 100 - used))
  const at = (value: unknown) => (typeof value === 'number' ? value : undefined)
  const primary = left(window.usedPercent)
  const secondary = left(weekly.usedPercent)
  const windowReset = at(window.resetsAtMs)
  const weeklyReset = at(weekly.resetsAtMs)
  return {
    status: primary <= 0 || secondary <= 0 ? 'quota_exceeded' : 'active',
    availablePrimaryPercent: primary,
    availableSecondaryPercent: secondary,
    primaryResetAtMs: windowReset,
    secondaryResetAtMs: weeklyReset,
    secondaryWindowMs: WEEK_MS,
    resetAtMs: secondary <= 0 ? weeklyReset ?? windowReset : windowReset ?? weeklyReset,
    source,
  }
}

// muse reports usage only as a running host's observation of a model call,
// so the probe spends one minimal turn: start `muse serve` on the profile,
// open a session, submit a one-word turn, wait for the usage observation and
// stop the host. only an explicit refresh and a launch's stale-pool refresh
// call this, never the timed health refresh.
async function museProbe(ctx: ScriptContext, env: Record<string, string>): Promise<MuseObservation> {
  const deadline = Date.now() + 180_000
  const bin = pathBinary(ctx, 'muse', join(ctx.loginHome, '.local/bin/muse')) ?? 'muse'
  const child = Bun.spawn([bin, 'serve'], {
    env: { ...process.env, TM_NO_WRAP: '1', MUSE_NO_AUTO_UPDATE: '1', MUSE_LAUNCHER_INSTALL: '0', ...env },
    stdin: 'pipe', stdout: 'pipe', stderr: 'ignore',
  })
  const lines: Record<string, any>[] = []
  let closed = false
  let wake = () => {}
  const reading = (async () => {
    let buffer = ''
    for await (const chunk of child.stdout.pipeThrough(new TextDecoderStream())) {
      buffer += chunk
      let newline
      while ((newline = buffer.indexOf('\n')) >= 0) {
        const line = buffer.slice(0, newline)
        buffer = buffer.slice(newline + 1)
        try {
          lines.push(JSON.parse(line))
        } catch {}
      }
      wake()
    }
    closed = true
    wake()
  })()
  // the next message matching `pick`, or undefined once `until` passes or the host closes.
  const next = async <T>(pick: (message: Record<string, any>) => T | undefined, until = deadline): Promise<T | undefined> => {
    for (;;) {
      while (lines.length) {
        const found = pick(lines.shift()!)
        if (found !== undefined) return found
      }
      if (closed || Date.now() >= until) return undefined
      await Promise.race([new Promise<void>((r) => (wake = r)), Bun.sleep(Math.max(1, Math.min(500, until - Date.now())))])
    }
  }
  const send = (message: Record<string, unknown>) => {
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n')
    child.stdin.flush()
  }
  const request = async (id: number, method: string, params?: Record<string, unknown>) => {
    send({ id, method, ...(params ? { params } : {}) })
    const reply = await next((message) => (message.id === id ? message : undefined))
    if (!reply) throw new Error(closed ? `muse serve closed its output before answering request ${id}` : 'muse usage probe timed out')
    if (reply.error) throw new Error(`muse serve answered request ${id} with error: ${JSON.stringify(reply.error)}`)
    return reply.result ?? null
  }
  try {
    await request(1, 'initialize', { clientInfo: { name: 'team_machine', version: '0' } })
    send({ method: 'initialized' })
    const started = await request(2, 'session/start', { commandId: Bun.randomUUIDv7() })
    const sessionId = started?.session?.sessionId
    if (typeof sessionId !== 'string') throw new Error('muse probe session/start returned no sessionId')
    const text = 'Reply with exactly: ok'
    await request(3, 'turn/start', {
      commandId: Bun.randomUUIDv7(), sessionId, input: [{ type: 'text', text }], displayText: text, reasoningEffort: 'minimal',
    })
    // the observation rides the model response; turn/completed lands just
    // before it, so a completion starts a short grace instead of ending the wait.
    let grace: number | undefined
    for (;;) {
      const event = await next((message) => {
        if (message.method === 'usage/changed') return { usage: message.params ?? {} }
        if (message.method === 'turn/completed') return { completed: message.params ?? {} }
        return undefined
      }, Math.min(grace ?? deadline, deadline))
      if (!event) {
        if (grace === undefined && !closed) throw new Error('muse usage probe timed out')
        break
      }
      if ('usage' in event) return { usage: event.usage }
      const quota = event.completed.error?.quota
      if (quota) return { quotaResetsAtMs: typeof quota.resetsAtMs === 'number' ? quota.resetsAtMs : undefined }
      grace = Date.now() + 5_000
    }
    const read = await request(4, 'usage/read')
    if (!read?.usage) throw new Error('muse probe observed no subscription usage')
    return { usage: read.usage }
  } finally {
    child.kill()
    await child.exited
    await reading.catch(() => {})
  }
}

export default nativeHarness('muse', '.local/bin/muse', {
  install(ctx, path) {
    updateMuse(ctx, path, true)
  },
  update: updateMuse,
  versionEnv: { MUSE_NO_AUTO_UPDATE: '1', MUSE_LAUNCHER_INSTALL: '0' },
  loginHint: 'muse login',
  login({ ctx, home }: HarnessLoginInput): HarnessLoginResult {
    ensureProfileDirs(home)
    return { browserOrigin: 'https://auth.meta.com', command: 'muse', args: ['login'], env: museProfileEnv(home, ctx) }
  },
  credentials({
    ctx,
    action,
    account,
    home: rawHome,
    contentBase64,
    primaryFile,
    force,
  }: HarnessCredentialsInput): HarnessCredentialsResult {
    const home = normalizeHome(rawHome)
    switch (action) {
      case 'describe':
        return {
          profileHome: account ? `~/.muse-profiles/${account}` : undefined,
          primaryFiles: [MUSE_AUTH_FILE],
          companionFiles: [],
          keychainItems: [{ service: 'ai.meta.dev.credentials', account: 'meta' }],
        }
      case 'read': {
        if (!home) throw new Error('muse credentials read requires an account home')
        const raw = readRegularCredential(home, MUSE_AUTH_FILE)
        if (!raw) return {}
        const exported = exportMuseCredential(raw, ctx)
        return { primary: toBlob(MUSE_AUTH_FILE, exported), companions: [] }
      }
      case 'validate': {
        const bytes = Buffer.from(contentBase64 ?? '', 'base64')
        if (bytes.length === 0 || bytes.length > MAX_CREDENTIAL_BYTES) {
          return { valid: false, error: 'credential size out of bounds' }
        }
        let doc: unknown
        try {
          doc = JSON.parse(bytes.toString('utf8'))
        } catch {
          return { valid: false, error: 'parse Muse credential JSON: invalid JSON' }
        }
        if (!isObject(doc) || !isObject(doc.providers) || !isObject(doc.providers.meta)) {
          return { valid: false, error: 'Muse credential has no meta provider' }
        }
        const meta = doc.providers.meta as Record<string, unknown>
        if (meta.storage === 'keychain') {
          return {
            valid: false,
            error: 'Muse snapshot contains a Keychain pointer; save it again on the logged-in source Mac',
          }
        }
        const hasToken = ['access_token', 'api_key'].some(
          (key) => typeof meta[key] === 'string' && (meta[key] as string).trim().length > 0,
        )
        if (!hasToken) {
          return { valid: false, error: 'Muse credential must contain an access token or API key' }
        }
        return { valid: true }
      }
      case 'checkRestore':
        return checkFileRestoreConflict(home, primaryFile ?? MUSE_AUTH_FILE, contentBase64, force)
      case 'afterRestore':
      case 'cleanupKeychain':
        return {}
    }
  },
  signedIn({ ctx, home: rawHome }: HarnessSignedInInput): HarnessSignedInResult {
    const home = normalizeHome(rawHome)
    const authPath = museAuthPath(home, ctx)
    const cacheFiles = [authPath]
    // an account profile is ~/.muse-profiles/<account>; the operator is the only one who can log it back in.
    const bind = home ? `eval "$(tm account env muse ${basename(home)})" && ` : ''
    const login = 'TM_NO_WRAP=1 muse login'
    if (!existsSync(authPath)) {
      return { signedIn: false, reason: `muse is not logged in here (${authPath} is missing). Re-login with: ${bind}${login}`, identity: null, source: 'auth.json', cacheFiles }
    }
    try {
      const parsed = JSON.parse(readFileSync(authPath, 'utf8'))
      const meta = isObject(parsed) && isObject(parsed.providers) && isObject(parsed.providers.meta)
        ? parsed.providers.meta as Record<string, unknown>
        : null
      if (!meta) {
        return { signedIn: false, reason: 'Muse auth has no meta provider', identity: null, source: 'auth.json', cacheFiles }
      }
      if (meta.storage === 'keychain') {
        // Team Machine pins file storage (TBH_CREDENTIAL_BACKEND=file), so a keychain
        // reference in an account profile means a run without the pin migrated it:
        // one keychain item is shared by every profile, so this one is not the
        // account it is named for. file-backed muse refuses to replace a keychain
        // reference, so the owner archives it before logging in.
        if (!home) return { signedIn: null, identity: null, source: 'keychain', cacheFiles, keychainChecked: true }
        const archive = 'mv "$MUSE_AUTH_PATH" "$(mktemp "$MUSE_AUTH_PATH.keychain.XXXXXX")"'
        return {
          signedIn: false,
          reason: 'profile auth.json stores its credential in the macOS keychain (providers.meta.storage = keychain): '
            + 'one keychain item is shared by every profile, so this profile is not the account it is named for. '
            + `Re-login with: ${bind}${archive} && ${login}`,
          identity: null,
          source: 'keychain',
          cacheFiles,
          keychainChecked: true,
        }
      }
      const email = typeof meta.user_email === 'string' && meta.user_email.trim() ? meta.user_email.trim() : null
      const identity: HarnessAccountIdentity | null = email ? { email } : null
      return {
        signedIn: Boolean(email),
        reason: email ? undefined : 'Muse auth has no user_email',
        identity,
        source: 'auth.json',
        cacheFiles,
      }
    } catch {
      return { signedIn: false, reason: 'Muse auth file is unreadable', identity: null, source: 'auth.json', cacheFiles }
    }
  },
  prepareHome({ ctx, home: rawHome, readonly }: HarnessPrepareHomeInput): HarnessPrepareHomeResult {
    const home = normalizeHome(rawHome)
    if (!home) return { env: {}, cacheFiles: [] }
    if (!readonly) ensureProfileDirs(home)
    return {
      env: museProfileEnv(home, ctx),
      cacheFiles: [join(home, MUSE_AUTH_FILE)],
    }
  },
  async usage({ ctx, env }: HarnessUsageInput): Promise<HarnessUsageResult> {
    return museUsageFromObservation(await museProbe(ctx, env), Date.now())
  },
})
