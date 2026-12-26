import {
  existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, readlinkSync, renameSync, rmSync,
} from 'node:fs'
import { dirname, join, relative } from 'node:path'
import {
  defineHarness,
  type HarnessAccountIdentity,
  type HarnessCredentialsInput,
  type HarnessCredentialsResult,
  type HarnessLoginInput,
  type HarnessLoginResult,
  type HarnessPrepareHomeInput,
  type HarnessPrepareHomeResult,
  type HarnessSignedInInput,
  type HarnessSignedInResult,
  type HarnessUsageInput,
  type HarnessUsageResult,
  type ScriptContext,
} from 'team-machine'
import {
  checkFileRestoreConflict,
  isObject,
  normalizeHome,
  readRegularCredential,
  toBlob,
  validateJsonObject,
} from './lib/credentials'
import {
  checked, findBinary, inUse, pathBinary, pointLink, pruneRetainedExecutables, reportedVersion, run,
} from './lib/native'

const release = /^\d+\.\d+\.\d+$/
const packageName = '@openai/codex'

function vendorBinary(ctx: ScriptContext, prefix: string): string {
  const directories = [
    join(prefix, 'lib/node_modules/@openai'),
    join(prefix, 'lib/node_modules/@openai/codex/node_modules/@openai'),
  ]
  const vendorPackage = `codex-${ctx.platform}-${ctx.arch}`
  for (const dir of directories) {
    const vendor = join(dir, vendorPackage, 'vendor')
    if (!existsSync(vendor)) continue
    for (const platform of readdirSync(vendor)) {
      const bin = join(vendor, platform, 'bin/codex')
      if (existsSync(bin)) return bin
    }
  }
  throw new Error(`Codex package under ${prefix} has no ${vendorPackage} binary`)
}

function activate(ctx: ScriptContext, requested?: string) {
  const link = join(ctx.loginHome, '.local/bin/codex')
  const root = join(ctx.loginHome, '.local/share/codex-cli')
  const linkStat = lstatSync(link, { throwIfNoEntry: false })
  const bin = linkStat?.isSymbolicLink() ? readlinkSync(link) : null
  const existing = bin?.startsWith(`${root}/`) ? relative(root, bin).split('/')[0] : undefined
  const current = existing && release.test(existing) ? existing : undefined
  const latest = checked(
    run(ctx, 'npm', ['view', '--no-update-notifier', `${packageName}@latest`, 'version'], 120_000),
    'npm view failed',
  )
  if (!release.test(latest) || (requested !== undefined && !release.test(requested))) {
    throw new Error('invalid Codex release version')
  }

  const next = requested ?? latest
  const prefix = join(root, next)
  const partial = `${prefix}.${process.pid}.partial`
  try {
    const staged = !existsSync(prefix)
    if (staged) {
      mkdirSync(root, { recursive: true })
      checked(run(ctx, 'npm', [
        'install', '-g', '--no-update-notifier', '--prefix', partial,
        '--no-audit', '--no-fund', `${packageName}@${next}`,
      ], 600_000), `install of Codex ${next} failed`)
    }
    const candidate = vendorBinary(ctx, staged ? partial : prefix)
    if (!reportedVersion(ctx, candidate)?.endsWith(` ${next}`)) {
      throw new Error(`installed Codex did not report version ${next}`)
    }
    if (staged) renameSync(partial, prefix)
    const target = staged ? join(prefix, relative(partial, candidate)) : candidate
    mkdirSync(dirname(link), { recursive: true })
    pruneRetainedExecutables(ctx, dirname(link))
    if (bin !== target) pointLink(link, target)
    if (ctx.platform !== 'darwin') {
      const running = run(ctx, 'pgrep', ['-fl', root], 15_000)
      if (running.status === 0 || running.status === 1) {
        for (const old of readdirSync(root)) {
          const oldPrefix = join(root, old)
          if (!release.test(old) || old === next || old === current ||
            running.stdout?.includes(`${oldPrefix}/`) ||
            inUse(ctx, vendorBinary(ctx, oldPrefix))) continue
          rmSync(oldPrefix, { recursive: true, force: true })
        }
      }
    }
  } finally {
    rmSync(partial, { recursive: true, force: true })
  }
  return {
    updated: current !== next,
    before: current,
    after: next,
  }
}

function version({ ctx }: { ctx: ScriptContext }) {
  const path = findBinary(ctx, 'codex', join(ctx.loginHome, '.local/bin/codex'))
  return { path, installed: path !== null, version: path ? reportedVersion(ctx, path) : null }
}

function decodeJwtPayload(token: string): Record<string, unknown> | null {
  const part = token.split('.')[1]
  if (!part) return null
  try {
    const parsed = JSON.parse(Buffer.from(part, 'base64url').toString('utf8'))
    return isObject(parsed) ? parsed : null
  } catch {
    return null
  }
}

function decodeCodexIdentity(authPath: string): HarnessAccountIdentity | null {
  if (!existsSync(authPath)) return null
  try {
    const parsed = JSON.parse(readFileSync(authPath, 'utf8'))
    if (!isObject(parsed)) return null
    const tokens = isObject(parsed.tokens) ? parsed.tokens : null
    const idToken = (typeof tokens?.id_token === 'string' && tokens.id_token)
      || (typeof parsed.id_token === 'string' && parsed.id_token)
      || null
    if (!idToken) return null
    const payload = decodeJwtPayload(idToken)
    if (!payload) return null
    const auth = isObject(payload['https://api.openai.com/auth'])
      ? payload['https://api.openai.com/auth'] as Record<string, unknown>
      : null
    const email = typeof payload.email === 'string' ? payload.email : undefined
    const accountId = (typeof auth?.chatgpt_account_id === 'string' && auth.chatgpt_account_id)
      || (typeof payload.chatgpt_account_id === 'string' && payload.chatgpt_account_id)
      || (typeof tokens?.account_id === 'string' && tokens.account_id)
      || undefined
    const subject = typeof payload.sub === 'string' ? payload.sub : undefined
    return { email, accountId, subject }
  } catch {
    return null
  }
}

function codexAuthPath(home: string | null, ctx: ScriptContext): string {
  return home ? join(home, 'auth.json') : join(ctx.home, '.codex', 'auth.json')
}

const WEEK_MS = 7 * 24 * 3_600_000

type Json = Record<string, any>

const rpcErrorMessage = (error: Json) => typeof error?.message === 'string' ? error.message : JSON.stringify(error)
const looksLikeAuthError = (message: string) => /auth|login|sign in|token|401/i.test(message)

/** One `codex app-server` reading: the account/read and rateLimits/read replies. */
export type CodexProbe = { account: Json; rate_limits: Json }

/** Map an app-server reading onto the account usage shape. */
export function codexUsageFromProbe(probe: CodexProbe): HarnessUsageResult {
  const source = 'codex_app_server'
  const failed = (error: Json): HarnessUsageResult => {
    const message = rpcErrorMessage(error)
    // a 401 is the provider's answer, not a failed probe
    return { status: looksLikeAuthError(message) ? 'signed_out' : 'unknown', lastError: message, source }
  }
  // a revoked token anywhere is the reading the caller restores from
  const revoked = [probe.account?.error, probe.rate_limits?.error]
    .find((error) => error && rpcErrorMessage(error).includes('token_revoked'))
  if (revoked) return failed(revoked)
  if (probe.account?.error) return failed(probe.account.error)
  const account = probe.account?.result?.account
  if (account === undefined || account === null) {
    return { status: 'signed_out', lastError: 'codex account is not authenticated', source }
  }
  if (probe.rate_limits?.error) return failed(probe.rate_limits.error)
  const result = probe.rate_limits?.result ?? {}
  const limits = result.rateLimits ?? {}
  const remaining = (window: Json | null | undefined) =>
    typeof window?.usedPercent === 'number' ? Math.max(0, 100 - window.usedPercent) : undefined
  const seconds = (value: unknown) => (typeof value === 'number' ? value * 1000 : undefined)
  const primary = remaining(limits.primary)
  const primaryResetAtMs = seconds(limits.primary?.resetsAt)
  let secondary = remaining(limits.secondary)
  let secondaryResetAtMs = seconds(limits.secondary?.resetsAt)
  let secondaryWindowMs = typeof limits.secondary?.windowDurationMins === 'number'
    ? limits.secondary.windowDurationMins * 60_000 : undefined
  // a plan with one window reports it as the primary; when that window is a
  // week it is also the weekly reading model selection paces on.
  if (secondary === undefined && limits.primary?.windowDurationMins * 60_000 === WEEK_MS) {
    secondary = primary
    secondaryResetAtMs = primaryResetAtMs
    secondaryWindowMs = WEEK_MS
  }
  const credits = limits.credits?.hasCredits === true ? limits.credits.balance : undefined
  const creditsBalance = typeof credits === 'string' ? Number.parseFloat(credits)
    : typeof credits === 'number' ? credits : undefined
  const resets = result.rateLimitResetCredits?.availableCount
  const allowed = result.ordinaryUsageAllowed
  // subscription windows describe included usage, not whether a request can
  // run on credits; only a refused request establishes a quota hold.
  return {
    status: 'active',
    availablePrimaryPercent: primary,
    availableSecondaryPercent: secondary,
    creditsBalance: Number.isNaN(creditsBalance) ? undefined : creditsBalance,
    availableUsageResets: typeof resets === 'number' ? resets : undefined,
    subscriptionUsageAllowed: typeof allowed === 'boolean'
      ? allowed && (primary ?? 0) > 0 && (secondary === undefined || secondary > 0)
        && limits.spendControlReached === false && limits.individualLimit === null
        && limits.rateLimitReachedType === null
      : undefined,
    primaryResetAtMs,
    secondaryResetAtMs,
    secondaryWindowMs,
    resetAtMs: primaryResetAtMs,
    source,
  }
}

async function codexProbe(ctx: ScriptContext, env: Record<string, string>): Promise<CodexProbe> {
  const bin = pathBinary(ctx, 'codex', join(ctx.loginHome, '.local/bin/codex')) ?? 'codex'
  const child = Bun.spawn([bin, 'app-server', '--stdio'], {
    env: { ...process.env, HOME: ctx.loginHome, TM_NO_WRAP: '1', ...env },
    stdin: 'pipe', stdout: 'pipe', stderr: 'ignore',
  })
  const replies = new Map<number, Json>()
  let wake = () => {}
  const reading = (async () => {
    let buffer = ''
    for await (const chunk of child.stdout.pipeThrough(new TextDecoderStream())) {
      buffer += chunk
      let newline
      while ((newline = buffer.indexOf('\n')) >= 0) {
        const line = buffer.slice(0, newline).trim()
        buffer = buffer.slice(newline + 1)
        try {
          const value = JSON.parse(line) as Json
          if (typeof value.id === 'number') replies.set(value.id, value)
        } catch {}
        wake()
      }
    }
    wake()
  })()
  const send = (id: number, method: string, params: Json) =>
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
  const waitFor = async (ids: number[], ms: number) => {
    const deadline = Date.now() + ms
    while (!ids.every((id) => replies.has(id)) && Date.now() < deadline && child.exitCode === null) {
      await Promise.race([new Promise<void>((r) => (wake = r)), Bun.sleep(Math.min(500, deadline - Date.now()))])
    }
  }
  try {
    send(1, 'initialize', { clientInfo: { name: 'team-machine', version: '0' }, capabilities: {} })
    child.stdin.flush()
    await waitFor([1], 5_000)
    if (!replies.has(1)) throw new Error('codex app-server did not initialize')
    send(2, 'account/read', {})
    send(3, 'account/rateLimits/read', {})
    child.stdin.flush()
    // both reads go to the provider; a loaded machine can take several seconds.
    await waitFor([2, 3], 20_000)
  } finally {
    child.kill()
    await child.exited
    await reading.catch(() => {})
  }
  const account = replies.get(2)
  const rateLimits = replies.get(3)
  if (!account) throw new Error('codex app-server did not return account/read')
  if (!rateLimits) throw new Error('codex app-server did not return account/rateLimits/read')
  return { account, rate_limits: rateLimits }
}

export default defineHarness({
  name: 'codex',
  loginHint: 'codex login',
  version,
  install({ ctx, version: requested }) {
    const installed = version({ ctx })
    if (installed.installed) return installed
    const result = activate(ctx, requested)
    return { ...version({ ctx }), changed: result.updated }
  },
  update({ ctx }) {
    return activate(ctx)
  },
  login({ home }: HarnessLoginInput): HarnessLoginResult {
    mkdirSync(home, { recursive: true })
    // a one-time code can be entered on any device; the browser sign-in only returns to this machine
    return { command: 'codex', args: ['login', '--device-auth'] }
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
          profileHome: account ? `~/.codex-profiles/${account}` : undefined,
          primaryFiles: ['auth.json'],
          companionFiles: [],
          keychainItems: [],
        }
      case 'read': {
        if (!home) throw new Error('codex credentials read requires an account home')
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
  signedIn({ ctx, home: rawHome, env, probeCli }: HarnessSignedInInput): HarnessSignedInResult {
    const home = normalizeHome(rawHome)
    const authPath = codexAuthPath(home, ctx)
    const identity = decodeCodexIdentity(authPath)
    const cacheFiles = [authPath]
    if (!probeCli) {
      return { signedIn: null, identity, cacheFiles }
    }
    const bin = findBinary(ctx, 'codex', join(ctx.loginHome, '.local/bin/codex')) ?? 'codex'
    const probeEnv: NodeJS.ProcessEnv = { ...(env ?? {}) }
    if (home && !probeEnv.CODEX_HOME) probeEnv.CODEX_HOME = home
    const res = run(ctx, bin, ['login', 'status'], 4_000, probeEnv)
    const out = res.stdout ?? ''
    const err = res.stderr ?? ''
    if (res.status === 0) {
      return { signedIn: true, identity, source: 'codex_login_status', cacheFiles }
    }
    if (out.includes('Not logged in') || err.includes('Not logged in')) {
      return {
        signedIn: false,
        reason: 'codex login status reported Not logged in',
        identity,
        source: 'codex_login_status',
        cacheFiles,
      }
    }
    return { signedIn: null, identity, source: 'codex_login_status', cacheFiles }
  },
  prepareHome({ home: rawHome }: HarnessPrepareHomeInput): HarnessPrepareHomeResult {
    const home = normalizeHome(rawHome)
    return {
      env: home ? { CODEX_HOME: home } : {},
      cacheFiles: home ? [join(home, 'auth.json')] : [],
    }
  },
  async usage({ ctx, env }: HarnessUsageInput): Promise<HarnessUsageResult> {
    return codexUsageFromProbe(await codexProbe(ctx, env))
  },
})
