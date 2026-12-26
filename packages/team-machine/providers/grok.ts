import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, realpathSync } from 'node:fs'
import { join } from 'node:path'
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
  normalizeHome,
  readRegularCredential,
  toBlob,
  validateJsonObject,
} from './lib/credentials'
import { checked, findBinary, nativeHarness, retainExecutable, run, shellInstall } from './lib/native'

const GROK_AUTH_PROFILE = 'https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828'
const versionEnv = { GROK_DISABLE_AUTOUPDATER: '1' }

function retainGrokDownloads(ctx: ScriptContext) {
  const downloads = join(ctx.loginHome, '.grok/downloads')
  if (!existsSync(downloads)) return
  for (const entry of readdirSync(downloads)) {
    if (entry.startsWith('grok-')) retainExecutable(join(downloads, entry))
  }
}

function grokAuthPath(home: string | null, ctx: ScriptContext): string {
  if (home) return join(home, 'auth.json')
  const envHome = process.env.GROK_HOME?.trim()
  return join(envHome || join(ctx.home, '.grok'), 'auth.json')
}

function readGrokAuth(authPath: string): { signedIn: boolean; identity: HarnessAccountIdentity | null } {
  if (!existsSync(authPath)) return { signedIn: false, identity: null }
  try {
    const parsed = JSON.parse(readFileSync(authPath, 'utf8'))
    if (!isObject(parsed)) return { signedIn: false, identity: null }
    const profile = parsed[GROK_AUTH_PROFILE]
    if (!isObject(profile)) return { signedIn: false, identity: null }
    const userId = typeof profile.user_id === 'string' && profile.user_id.length > 0 ? profile.user_id : undefined
    const principalId = typeof profile.principal_id === 'string' && profile.principal_id.length > 0
      ? profile.principal_id
      : undefined
    const key = typeof profile.key === 'string' && profile.key.length > 0 ? profile.key : undefined
    const email = typeof profile.email === 'string' && profile.email.length > 0 ? profile.email : undefined
    const accountId = userId ?? principalId
    const identity: HarnessAccountIdentity | null = (email || accountId)
      ? { email, accountId, subject: accountId }
      : null
    return { signedIn: Boolean(key && userId), identity }
  } catch {
    return { signedIn: false, identity: null }
  }
}

// the billing read the cli's own /usage panel makes. it spends no
// subscription usage, so the timed health refresh may run it.
const GROK_BILLING_URL = 'https://cli-chat-proxy.grok.com/v1/billing?format=credits'

function grokProfile(home: string): Record<string, unknown> {
  const parsed = JSON.parse(readFileSync(join(home, 'auth.json'), 'utf8'))
  const profile = isObject(parsed) ? parsed[GROK_AUTH_PROFILE] : undefined
  if (!isObject(profile)) throw new Error('Grok auth has no xAI subscription profile')
  return profile
}

const nonEmpty = (value: unknown): value is string => typeof value === 'string' && value.length > 0

// one subscription period of credits: creditUsagePercent of the period
// currentPeriod spans (weekly on SuperGrok). it is the account's only window,
// so it fills the secondary slot with its own length, and a spent period
// stops every launch until it ends.
async function grokUsage({ ctx, account, env }: HarnessUsageInput): Promise<HarnessUsageResult> {
  const home = env.GROK_HOME
  if (!home) throw new Error('Grok account probe has no GROK_HOME')
  let profile = grokProfile(home)
  if (!nonEmpty(profile.key) || !nonEmpty(profile.user_id)) {
    return {
      status: 'signed_out',
      lastError: `grok account \`${account}\` holds no xAI login (${join(home, 'auth.json')}); run \`grok login\``,
      source: 'grok_auth_file',
    }
  }
  // the stored access token lasts hours and only the cli refreshes it, into
  // the same file. `grok models` is its cheapest authenticated command.
  const expiresAt = nonEmpty(profile.expires_at) ? Date.parse(profile.expires_at) : NaN
  if (!(expiresAt > Date.now() + 60_000)) {
    const bin = findBinary(ctx, 'grok', join(ctx.loginHome, '.grok/bin/grok'))
    if (!bin) throw new Error('grok is not installed')
    checked(run(ctx, bin, ['models'], 60_000, { ...env, ...versionEnv }), 'grok models login refresh')
    profile = grokProfile(home)
  }
  if (!nonEmpty(profile.key)) throw new Error('Grok auth profile has no access token')
  const response = await fetch(GROK_BILLING_URL, {
    headers: { authorization: `Bearer ${profile.key}` },
    signal: AbortSignal.timeout(30_000),
  })
  const body = await response.text()
  if (!response.ok) throw new Error(`grok billing returned ${response.status}: ${body.slice(0, 200)}`)
  const config = (JSON.parse(body) as { config?: { creditUsagePercent?: unknown; currentPeriod?: { start?: unknown; end?: unknown } } }).config
  if (typeof config?.creditUsagePercent !== 'number') throw new Error('grok billing has no creditUsagePercent')
  if (!config.currentPeriod) throw new Error('grok billing has no currentPeriod')
  const at = (value: unknown) => (nonEmpty(value) && Number.isFinite(Date.parse(value)) ? Date.parse(value) : undefined)
  const start = at(config.currentPeriod.start)
  const end = at(config.currentPeriod.end)
  const available = Math.min(100, Math.max(0, 100 - config.creditUsagePercent))
  const spent = available <= 0
  return {
    status: spent ? 'quota_exceeded' : 'active',
    availableSecondaryPercent: available,
    secondaryResetAtMs: end,
    secondaryWindowMs: start !== undefined && end !== undefined ? Math.max(0, end - start) : undefined,
    resetAtMs: spent ? end : undefined,
    source: 'grok_billing',
  }
}

export default nativeHarness('grok', '.grok/bin/grok', {
  install(ctx) {
    retainGrokDownloads(ctx)
    shellInstall(ctx, 'https://x.ai/cli/install.sh')
  },
  update(ctx, path) {
    retainExecutable(realpathSync(path))
    retainGrokDownloads(ctx)
    // `grok update` swaps the symlink the installer lays down and cannot start from a plain file
    if (!lstatSync(path).isSymbolicLink()) shellInstall(ctx, 'https://x.ai/cli/install.sh')
    else checked(run(ctx, path, ['update'], 600_000), 'update failed')
  },
  versionEnv,
  loginHint: 'grok login',
  login({ home }: HarnessLoginInput): HarnessLoginResult {
    mkdirSync(home, { recursive: true })
    return { browserOrigin: 'https://auth.x.ai', browserArgs: ['login', '--oauth'], command: 'grok', args: ['login'] }
  },
  credentials({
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
          profileHome: account ? `~/.grok-profiles/${account}` : undefined,
          primaryFiles: ['auth.json'],
          companionFiles: [],
          keychainItems: [],
        }
      case 'read': {
        if (!home) throw new Error('grok credentials read requires an account home')
        const bytes = readRegularCredential(home, 'auth.json')
        if (!bytes) return {}
        return { primary: toBlob('auth.json', bytes), companions: [] }
      }
      case 'validate':
        return validateJsonObject(contentBase64)
      case 'checkRestore':
        return checkFileRestoreConflict(home, primaryFile ?? 'auth.json', contentBase64, force)
      case 'afterRestore':
      case 'cleanupKeychain':
        return {}
    }
  },
  signedIn({ ctx, home: rawHome }: HarnessSignedInInput): HarnessSignedInResult {
    const home = normalizeHome(rawHome)
    const authPath = grokAuthPath(home, ctx)
    const { signedIn, identity } = readGrokAuth(authPath)
    return {
      signedIn,
      reason: signedIn ? undefined : `grok holds no xAI login (${authPath}); run \`grok login\``,
      identity,
      source: 'auth.json',
      cacheFiles: [authPath],
    }
  },
  prepareHome({ home: rawHome }: HarnessPrepareHomeInput): HarnessPrepareHomeResult {
    const home = normalizeHome(rawHome)
    return {
      env: home ? { GROK_HOME: home } : {},
      cacheFiles: home ? [join(home, 'auth.json')] : [],
    }
  },
  usage: grokUsage,
})
