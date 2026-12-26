import { spawnSync } from 'node:child_process'
import {
  accessSync,
  chmodSync,
  closeSync,
  constants as fsConstants,
  copyFileSync,
  existsSync,
  fstatSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  unlinkSync,
} from 'node:fs'
import { basename, delimiter, dirname, join, resolve } from 'node:path'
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
import { inUse, pruneRetainedExecutables, publishNativeVersion, shellInstall } from './lib/native'

const AUTH_FILE = 'antigravity-oauth-token'
const ONBOARDING_FILE = 'cache/onboarding.json'
const MAX_CREDENTIAL_BYTES = 1024 * 1024

function isExecutable(path: string): boolean {
  try {
    accessSync(path, fsConstants.X_OK)
    return !lstatSync(path).isDirectory()
  } catch {
    return false
  }
}

function isWrapperDir(dir: string, stateDir: string): boolean {
  const normalized = resolve(dir)
  return normalized === resolve(stateDir, 'bin')
}

function resolveAgyBinary(ctx: ScriptContext): string | null {
  const pathEnv = process.env.PATH ?? ''
  for (const dir of pathEnv.split(delimiter)) {
    if (!dir || isWrapperDir(dir, ctx.stateDir)) continue
    const candidate = join(dir, 'agy')
    if (isExecutable(candidate)) return candidate
  }
  const fallback = join(ctx.loginHome, '.local/bin/agy')
  return isExecutable(fallback) ? fallback : null
}

function runProcess(
  bin: string,
  args: string[],
  env: Record<string, string | undefined> = {},
  timeout = 60_000,
) {
  const result = spawnSync(bin, args, {
    encoding: 'utf8',
    timeout,
    env: { ...process.env, TM_NO_WRAP: '1', ...env },
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  return {
    ok: result.status === 0,
    status: result.status,
    out: (result.stdout ?? '').trim(),
    err: (result.stderr ?? '').trim(),
    error: result.error?.message,
  }
}

function readBinaryVersion(bin: string): string | null {
  const result = runProcess(bin, ['--version'], { AGY_CLI_DISABLE_AUTO_UPDATE: '1' }, 30_000)
  if (!result.ok) return null
  const first = (result.out || result.err)
    .split('\n')
    .map((line) => line.trim())
    .find(Boolean)
  return first ?? 'version unavailable'
}

/**
 * The HOME agy runs under for `<profile>/.gemini/antigravity-cli` when that
 * profile is not the login home. Each isolated HOME has its own token file.
 */
function profileHome(home: string, loginHome: string): string | null {
  const normalized = resolve(home)
  if (basename(normalized) !== 'antigravity-cli') return null
  const gemini = dirname(normalized)
  if (basename(gemini) !== '.gemini') return null
  const profile = dirname(gemini)
  return resolve(loginHome) !== profile ? profile : null
}

function profileEnvironment(home: string, ctx: ScriptContext): Record<string, string> {
  const profile = profileHome(home, ctx.loginHome)
  if (!profile) return {}
  return {
    HOME: profile,
    AGY_CLI_FORCE_FILE_TOKEN_STORAGE: '1',
    TM_HOME: ctx.stateDir,
    ...(ctx.ownerHome ? { TM_OWNER_HOME: ctx.ownerHome } : {}),
  }
}

function isSameOrDescendant(child: string, ancestor: string): boolean {
  return child === ancestor || child.startsWith(`${ancestor}/`)
}

function lstatExists(path: string): boolean {
  try {
    lstatSync(path)
    return true
  } catch {
    return false
  }
}

/**
 * Mirror loginHome into an account's profile home with symlinks, leaving out
 * `Library/Keychains` and `.gemini/antigravity-cli`. `.gemini/config` is a real
 * directory of links because the global contract refuses a symlinked parent of
 * `AGENTS.md`.
 */
function syncProfileHome(home: string, loginHome: string): void {
  const profile = profileHome(home, loginHome)
  if (!profile) return
  mkdirSync(home, { recursive: true })
  const layers: Array<[string, string[]]> = [
    ['', ['.gemini', 'Library']],
    ['.gemini', ['antigravity-cli', 'config']],
    ['.gemini/config', []],
    ['Library', ['Keychains']],
  ]
  for (const [dir, kept] of layers) {
    const sourceDir = dir ? join(loginHome, dir) : loginHome
    if (!existsSync(sourceDir)) continue
    const target = dir ? join(profile, dir) : profile
    try {
      if (lstatSync(target).isSymbolicLink()) unlinkSync(target)
    } catch {
      // missing target is created below
    }
    mkdirSync(target, { recursive: true })
    for (const name of readdirSync(sourceDir)) {
      const source = join(sourceDir, name)
      if (kept.includes(name) || isSameOrDescendant(profile, source)) continue
      const link = join(target, name)
      if (!lstatExists(link)) symlinkSync(source, link)
    }
  }
}

function usesKeychain(home: string, ctx: ScriptContext): boolean {
  return ctx.useKeychain && ctx.platform === 'darwin' && !profileHome(home, ctx.loginHome)
}

function keychainLogin(home: string, ctx: ScriptContext, read = false): Buffer | boolean {
  if (!usesKeychain(home, ctx)) return false
  const result = spawnSync(
    '/usr/bin/security',
    ['find-generic-password', '-s', 'gemini', '-a', 'antigravity', ...(read ? ['-w'] : [])],
    { stdio: ['ignore', read ? 'pipe' : 'ignore', 'ignore'], timeout: 5_000 },
  )
  if (result.status !== 0) return false
  return read ? result.stdout : true
}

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

function readJsonFile(path: string): unknown | null {
  try {
    const raw = readRegularFile(path)
    return raw ? JSON.parse(raw.toString('utf8')) : null
  } catch {
    return null
  }
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function fileHasToken(value: unknown): boolean {
  if (!isObject(value) || !isObject(value.token)) return false
  const token = value.token
  for (const key of ['refresh_token', 'access_token']) {
    const raw = token[key]
    if (typeof raw === 'string' && raw.trim().length > 0) return true
  }
  return false
}

function decodeJwtPayload(token: string): Record<string, unknown> | null {
  const payload = token.split('.')[1]
  if (!payload) return null
  try {
    const parsed = JSON.parse(Buffer.from(payload, 'base64url').toString('utf8'))
    return isObject(parsed) ? parsed : null
  } catch {
    return null
  }
}

function decodeAgyIdentity(value: unknown): HarnessAccountIdentity | null {
  if (!isObject(value) || typeof value.id_token !== 'string') return null
  const payload = decodeJwtPayload(value.id_token)
  if (!payload) return null
  const email = typeof payload.email === 'string' ? payload.email : undefined
  const subject = typeof payload.sub === 'string' ? payload.sub : undefined
  if (!email && !subject) return null
  return { email, subject }
}

function defaultAgyHome(ctx: ScriptContext): string {
  return join(ctx.home, '.gemini', 'antigravity-cli')
}

function inspectSignedIn(home: string, ctx: ScriptContext): HarnessSignedInResult {
  const onboardingPath = join(home, ONBOARDING_FILE)
  const tokenPath = join(home, AUTH_FILE)
  const cacheFiles = [onboardingPath, tokenPath]
  const keychainChecked = usesKeychain(home, ctx)
  const hasKeychain = keychainLogin(home, ctx)
  const tokenValue = !hasKeychain ? readJsonFile(tokenPath) : null
  const identity = !hasKeychain ? decodeAgyIdentity(tokenValue) : null

  const onboarding = readJsonFile(onboardingPath)
  const onboarded = isObject(onboarding) && onboarding.onboardingComplete === true
  if (!onboarded) {
    return {
      signedIn: false,
      reason: `agy onboarding is incomplete on this machine (${onboardingPath}); finish first-run onboarding or pick another runner`,
      identity,
      source: 'agy_credential',
      cacheFiles,
      keychainChecked,
    }
  }
  if (hasKeychain) {
    return {
      signedIn: true,
      identity: null,
      source: 'agy_credential',
      cacheFiles,
      keychainChecked,
    }
  }
  const hasFileCredential =
    fileHasToken(tokenValue) ||
    (isObject(tokenValue) &&
      typeof tokenValue.id_token === 'string' &&
      tokenValue.id_token.trim().length > 0)
  if (!hasFileCredential) {
    return {
      signedIn: false,
      reason: `agy is not signed in on this machine (${tokenPath}); sign in or pick another runner`,
      identity,
      source: 'agy_credential',
      cacheFiles,
      keychainChecked,
    }
  }
  return {
    signedIn: true,
    identity,
    source: 'agy_credential',
    cacheFiles,
    keychainChecked,
  }
}

function slugifyVersion(text: string): string {
  return text.replace(/[^a-zA-Z0-9._-]+/g, '_').replace(/^[._]+|_+$/g, '') || 'current'
}

function activateAgy(ctx: ScriptContext, installed: string | null) {
  const link = join(ctx.loginHome, '.local/bin/agy')
  const root = join(ctx.loginHome, '.local/share/agy-cli')
  const previous = installed ? realpathSync(installed) : null
  const before = previous ? readBinaryVersion(previous) : null
  if (previous && !before) throw new Error(`agy binary at ${previous} is unrunnable`)

  mkdirSync(root, { recursive: true })
  const work = mkdtempSync(join(root, '.staging-'))
  const stage = join(work, '.local/bin')
  const stagedBin = join(stage, 'agy')
  try {
    mkdirSync(stage, { recursive: true })
    if (previous) {
      copyFileSync(previous, stagedBin, fsConstants.COPYFILE_FICLONE)
      chmodSync(stagedBin, 0o755)
      const result = runProcess(stagedBin, ['update'], { HOME: work }, 600_000)
      if (!result.ok) {
        const detail = (result.error || result.err || result.out).slice(-300).replace(/\s+/g, ' ')
        throw new Error(`agy update failed (${before}): ${detail}`)
      }
    } else {
      shellInstall(ctx, 'https://antigravity.google/cli/install.sh', ['--dir', stage], { HOME: work })
    }
    const after = readBinaryVersion(stagedBin)
    if (!after) throw new Error('staged agy is unrunnable')

    const next = slugifyVersion(after)
    publishNativeVersion(root, stage, next, link)
    pruneRetainedExecutables(ctx, dirname(link))

    if (ctx.platform !== 'darwin') {
      const keep = new Set([next, previous && basename(dirname(previous))])
      for (const old of readdirSync(root)) {
        if (old.startsWith('.') || keep.has(old)) continue
        const oldDir = join(root, old)
        if (inUse(ctx, join(oldDir, 'agy'))) continue
        chmodSync(oldDir, 0o755)
        rmSync(oldDir, { recursive: true, force: true })
      }
    }
    return { before, after, path: link }
  } finally {
    rmSync(work, { recursive: true, force: true })
  }
}

const WEEK_MS = 7 * 24 * 3_600_000

/**
 * Map `agy --print /usage --output-format json` onto the account usage shape.
 * Every Gemini model shares one 5-hour and one weekly bucket, and agy runners
 * run Gemini, so that group decides whether a launch is served: the 5-hour
 * bucket is the primary window and the weekly one the secondary. Either one
 * spent stops every launch until its reset.
 */
export function agyUsageFromAnswer(answer: { command?: { data?: { groups?: { buckets?: Record<string, unknown>[] }[] } } }): HarnessUsageResult {
  const groups = answer.command?.data?.groups
  if (!Array.isArray(groups)) throw new Error('agy /usage has no command.data.groups')
  const bucket = (id: string) => {
    const found = groups.flatMap((group) => group.buckets ?? []).find((bucket) => bucket.id === id)
    if (!found) throw new Error(`agy /usage has no \`${id}\` bucket`)
    if (typeof found.remaining_fraction !== 'number') throw new Error(`agy /usage \`${id}\` has no remaining_fraction`)
    const reset = typeof found.reset_time === 'string' ? Date.parse(found.reset_time) : NaN
    return {
      remaining: Math.min(100, Math.max(0, found.remaining_fraction * 100)),
      resetAtMs: Number.isFinite(reset) ? reset : undefined,
    }
  }
  const fiveHour = bucket('gemini-5h')
  const weekly = bucket('gemini-weekly')
  const spent = weekly.remaining <= 0 ? weekly : fiveHour.remaining <= 0 ? fiveHour : undefined
  return {
    status: spent ? 'quota_exceeded' : 'active',
    availablePrimaryPercent: fiveHour.remaining,
    availableSecondaryPercent: weekly.remaining,
    primaryResetAtMs: fiveHour.resetAtMs,
    secondaryResetAtMs: weekly.resetAtMs,
    secondaryWindowMs: WEEK_MS,
    resetAtMs: spent?.resetAtMs,
    source: 'agy_usage',
  }
}

// /usage answers as a local command (no turn, no tokens), so the timed
// health refresh may run it.
function agyUsage({ ctx, env }: HarnessUsageInput): HarnessUsageResult {
  const bin = resolveAgyBinary(ctx)
  if (!bin) throw new Error('agy is not installed')
  const result = spawnSync(bin, ['--print', '/usage', '--output-format', 'json'], {
    encoding: 'utf8',
    env: { ...process.env, TM_NO_WRAP: '1', AGY_CLI_DISABLE_AUTO_UPDATE: '1', ...env },
    stdio: ['ignore', 'pipe', 'pipe'],
    timeout: 60_000,
    killSignal: 'SIGKILL',
  })
  if (result.status !== 0) {
    const last = (result.stderr ?? '').split('\n').map((line) => line.trim()).filter(Boolean).at(-1)
    throw new Error(`agy /usage exited ${result.status ?? result.signal}: ${last ?? result.error?.message ?? '(no output)'}`)
  }
  return agyUsageFromAnswer(JSON.parse(result.stdout.trim()))
}

export default defineHarness({
  name: 'agy',
  loginHint: 'agy',

  async version({ ctx }: HarnessVersionInput): Promise<HarnessVersionResult> {
    const bin = resolveAgyBinary(ctx)
    if (!bin) return { installed: false, version: null, path: null }
    return { installed: true, version: readBinaryVersion(bin), path: bin }
  },

  async install({ ctx }: HarnessInstallInput): Promise<HarnessInstallResult> {
    const installed = resolveAgyBinary(ctx)
    if (installed) return { installed: true, changed: false, version: readBinaryVersion(installed), path: installed }
    const { after, path } = activateAgy(ctx, null)
    return { installed: true, changed: true, version: after, path }
  },

  async update({ ctx }: HarnessUpdateInput): Promise<HarnessUpdateResult> {
    const link = join(ctx.loginHome, '.local/bin/agy')
    if (!existsSync(link)) {
      return { updated: false, deferred: true, message: 'update requires a managed ~/.local/bin/agy' }
    }
    const { before, after } = activateAgy(ctx, link)
    return { updated: before !== after, before, after }
  },

  async login({ ctx, home, env, browser }: HarnessLoginInput): Promise<HarnessLoginResult> {
    if (!browser) syncProfileHome(home, ctx.loginHome)
    return {
      command: 'agy',
      args: [],
      browserOrigin: 'https://accounts.google.com',
      browserArgs: ['login'],
      env: { ...env, AGY_HOME: home, ...profileEnvironment(home, ctx) },
    }
  },

  async credentials({
    ctx,
    action,
    account,
    home,
    file,
    contentBase64,
  }: HarnessCredentialsInput): Promise<HarnessCredentialsResult> {
    switch (action) {
      case 'describe': {
        const profile = home ? profileHome(home, ctx.loginHome) : null
        return {
          profileHome: account ? `~/.agy-profiles/${account}/.gemini/antigravity-cli` : undefined,
          primaryFiles: [AUTH_FILE],
          companionFiles: [ONBOARDING_FILE],
          keychainItems: profile ? [] : [{ service: 'gemini', account: 'antigravity' }],
        }
      }
      case 'read': {
        if (!home) throw new Error('agy credential read requires an account home')
        const tokenPath = join(home, AUTH_FILE)
        const keychain = keychainLogin(home, ctx, true)
        const token = Buffer.isBuffer(keychain) ? keychain : readRegularFile(tokenPath)
        if (!token) {
          throw new Error(`read ${tokenPath}; log in to this account first`)
        }
        const onboardingPath = join(home, ONBOARDING_FILE)
        const onboarding = readRegularFile(onboardingPath)
        if (!onboarding) {
          throw new Error(`read ${onboardingPath}; finish first-run onboarding first`)
        }
        return {
          primary: { path: AUTH_FILE, contentBase64: token.toString('base64') },
          companions: [
            { path: ONBOARDING_FILE, contentBase64: onboarding.toString('base64') },
          ],
        }
      }
      case 'validate': {
        const raw = Buffer.from(contentBase64 ?? '', 'base64')
        let parsed: unknown
        try {
          parsed = JSON.parse(raw.toString('utf8'))
        } catch {
          // never echo raw parser messages, which can quote secret bytes.
          return {
            valid: false,
            error: 'parse agy credential JSON: invalid JSON',
          }
        }
        if (file === AUTH_FILE && !fileHasToken(parsed)) {
          return {
            valid: false,
            error: 'agy credential must contain an access or refresh token',
          }
        }
        if (
          file === ONBOARDING_FILE &&
          (!isObject(parsed) || parsed.onboardingComplete !== true)
        ) {
          return {
            valid: false,
            error: 'agy onboarding is incomplete; finish first-run onboarding first',
          }
        }
        return { valid: true }
      }
      case 'checkRestore': {
        if (!home) return {}
        const existing = keychainLogin(home, ctx, true)
        if (!Buffer.isBuffer(existing)) return {}
        const incoming = Buffer.from(contentBase64 ?? '', 'base64')
        try {
          if (JSON.stringify(JSON.parse(existing.toString())) === JSON.stringify(JSON.parse(incoming.toString()))) {
            return {}
          }
        } catch {
          // avoid quoting credentials in parser errors.
        }
        return { conflict: 'the agy Keychain contains a different login for this home; sign in again in the configured account profile' }

      }
      case 'afterRestore':
      case 'cleanupKeychain':
        return {}
    }
  },

  async signedIn({ ctx, home }: HarnessSignedInInput): Promise<HarnessSignedInResult> {
    const resolvedHome = home && home.trim() ? home : defaultAgyHome(ctx)
    return inspectSignedIn(resolvedHome, ctx)
  },

  async prepareHome({
    ctx,
    home,
    readonly,
  }: HarnessPrepareHomeInput): Promise<HarnessPrepareHomeResult> {
    const resolvedHome = home && home.trim() ? home : defaultAgyHome(ctx)
    const env = profileEnvironment(resolvedHome, ctx)
    if (!readonly) {
      try {
        syncProfileHome(resolvedHome, ctx.loginHome)
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error)
        return {
          env,
          signedIn: false,
          blocker: `agy profile home for ${resolvedHome} could not be prepared: ${message}`,
        }
      }
    }
    const status = inspectSignedIn(resolvedHome, ctx)
    return {
      env,
      signedIn: status.signedIn,
      blocker: status.signedIn === false ? (status.reason ?? null) : null,
      cacheFiles: status.cacheFiles,
      keychainChecked: status.keychainChecked,
    }
  },
  usage: agyUsage,
})
