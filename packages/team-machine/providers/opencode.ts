import { chmodSync, constants, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { delimiter, dirname, join } from 'node:path'
import type {
  HarnessCredentialsInput,
  HarnessCredentialsResult,
  HarnessLoginInput,
  HarnessLoginResult,
  HarnessPrepareHomeInput,
  HarnessPrepareHomeResult,
  HarnessSignedInInput,
  HarnessSignedInResult,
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
import {
  findBinary, nativeHarness, publishNativeVersion, reportedVersion, run, shellInstall,
} from './lib/native'

const binary = '.opencode/bin/opencode'
const versionEnv = { OPENCODE_DISABLE_AUTOUPDATE: '1' }

function installOpenCode(ctx: ScriptContext, link: string) {
  const root = join(dirname(link), '.versions')
  mkdirSync(root, { recursive: true })
  const work = mkdtempSync(join(root, '.staging-'))
  const staged = join(work, binary)
  try {
    if (existsSync(link)) {
      mkdirSync(dirname(staged), { recursive: true })
      copyFileSync(link, staged, constants.COPYFILE_FICLONE)
      chmodSync(staged, 0o755)
    }
    const path = [dirname(staged), process.env.PATH].filter(Boolean).join(delimiter)
    shellInstall(ctx, 'https://opencode.ai/install', ['--no-modify-path'], {
      ...versionEnv, HOME: work, PATH: path, TMPDIR: work,
    })
    const version = reportedVersion(ctx, staged, versionEnv)
    if (!version) throw new Error('staged OpenCode is unrunnable')
    publishNativeVersion(root, dirname(staged), version, link)
  } finally {
    rmSync(work, { recursive: true, force: true })
  }
}

function opencodeDataDir(home: string | null, ctx: ScriptContext): string {
  if (home) return home
  const xdgData = process.env.XDG_DATA_HOME?.trim() || join(ctx.home, '.local/share')
  return join(xdgData, 'opencode')
}

export default nativeHarness('opencode', binary, {
  install: installOpenCode,
  update(ctx, path) {
    if (path !== join(ctx.loginHome, binary)) {
      return { updated: false, deferred: true, message: 'OpenCode is installed outside ~/.opencode/bin' }
    }
    // the opencode.ai installer only carries OpenCode 1; an installed 2.x is managed by its owner
    const major = Number(/(\d+)\.\d+/.exec(reportedVersion(ctx, path, versionEnv) ?? '')?.[1])
    if (major >= 2) return { updated: false, deferred: true, message: 'OpenCode 2 is not updated by the OpenCode 1 installer' }
    installOpenCode(ctx, path)
  },
  versionEnv,
  loginHint: 'opencode auth login',
  login({ home }: HarnessLoginInput): HarnessLoginResult {
    mkdirSync(home, { recursive: true })
    return { command: 'opencode', args: ['auth', 'login'] }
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
          profileHome: account ? `~/.opencode-profiles/${account}` : undefined,
          primaryFiles: ['auth.json'],
          companionFiles: [],
          keychainItems: [],
        }
      case 'read': {
        if (!home) throw new Error('opencode credentials read requires an account home')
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
    const dir = opencodeDataDir(home, ctx)
    const authPath = join(dir, 'auth.json')
    const dbPath = join(dir, 'opencode.db')
    const cacheFiles = [authPath, dbPath]
    if (probeCli) {
      const bin = findBinary(ctx, 'opencode', join(ctx.loginHome, '.opencode/bin/opencode')) ?? 'opencode'
      const probeEnv: NodeJS.ProcessEnv = { ...(env ?? {}) }
      if (home && !probeEnv.OPENCODE_HOME) probeEnv.OPENCODE_HOME = home
      const res = run(ctx, bin, ['auth', 'list', '--format', 'json'], 4_000, probeEnv)
      if (res.status === 0) {
        try {
          const rows = JSON.parse(res.stdout ?? '')
          if (Array.isArray(rows)) {
            return { signedIn: rows.length > 0, identity: null, source: 'opencode_auth_list', cacheFiles }
          }
        } catch {
          // fall through to auth.json check
        }
      }
    }
    if (existsSync(authPath)) {
      try {
        const parsed = JSON.parse(readFileSync(authPath, 'utf8'))
        if (isObject(parsed)) {
          return {
            signedIn: Object.keys(parsed).length > 0,
            identity: null,
            source: 'auth.json',
            cacheFiles,
          }
        }
      } catch {
        return { signedIn: false, identity: null, source: 'auth.json', cacheFiles }
      }
    }
    if (!existsSync(dbPath)) {
      return { signedIn: false, identity: null, source: 'auth.json', cacheFiles }
    }
    return { signedIn: null, identity: null, cacheFiles }
  },
  prepareHome({ home: rawHome }: HarnessPrepareHomeInput): HarnessPrepareHomeResult {
    const home = normalizeHome(rawHome)
    return {
      env: home ? { OPENCODE_HOME: home } : {},
      cacheFiles: home ? [join(home, 'auth.json')] : [],
    }
  },
})
