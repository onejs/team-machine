import { spawnSync } from 'node:child_process'
import {
  accessSync, chmodSync, constants, linkSync, lstatSync, mkdirSync, readdirSync, readlinkSync, renameSync, rmSync,
  statSync, symlinkSync,
} from 'node:fs'
import { basename, delimiter, dirname, join, resolve } from 'node:path'
import {
  defineHarness,
  type HarnessScript,
  type HarnessUpdateResult,
  type ScriptContext,
} from 'team-machine'

export function executable(paths: string[]): string | null {
  for (const path of paths) {
    try {
      accessSync(path, constants.X_OK)
      if (statSync(path).isFile()) return path
    } catch {
      // continue through the search path
    }
  }
  return null
}

export function findBinary(ctx: ScriptContext, name: string, preferred: string): string | null {
  const wrapper = join(ctx.stateDir, 'bin')
  const directories = (process.env.PATH ?? '').split(delimiter).filter(
    (dir) => dir && resolve(dir) !== wrapper,
  )
  return executable([
    preferred,
    join(ctx.loginHome, '.local/bin', name),
    ...directories.map((dir) => join(dir, name)),
  ])
}

/** The cli a launch would run: PATH first, skipping Team Machine's wrappers, then `fallback`. */
export function pathBinary(ctx: ScriptContext, name: string, fallback: string): string | null {
  const wrapper = resolve(ctx.stateDir, 'bin')
  return executable([
    ...(process.env.PATH ?? '').split(delimiter).filter((dir) => dir && resolve(dir) !== wrapper)
      .map((dir) => join(dir, name)),
    fallback,
  ])
}

export function run(
  ctx: ScriptContext,
  command: string,
  args: string[],
  timeout: number,
  env: NodeJS.ProcessEnv = {},
) {
  return spawnSync(command, args, {
    encoding: 'utf8',
    env: { ...process.env, HOME: ctx.loginHome, TM_NO_WRAP: '1', ...env },
    stdio: ['ignore', 'pipe', 'pipe'],
    timeout,
  })
}

export function checked(result: ReturnType<typeof run>, operation: string): string {
  if (result.status !== 0) {
    const detail = (result.error?.message || result.stderr || result.stdout || '')
      .trim().slice(-300)
    throw new Error(detail ? `${operation}: ${detail}` : operation)
  }
  return (result.stdout.trim() || result.stderr.trim()).split('\n')[0] ?? ''
}

export function shellInstall(
  ctx: ScriptContext,
  url: string,
  args: string[] = [],
  env?: NodeJS.ProcessEnv,
) {
  checked(
    run(ctx, 'bash', [
      '-o', 'pipefail', '-c', 'url=$1; shift; curl -fsSL "$url" | bash -s -- "$@"', '--', url, ...args,
    ], 300_000, env),
    'install failed',
  )
}

export function reportedVersion(ctx: ScriptContext, bin: string, env?: NodeJS.ProcessEnv): string | null {
  const result = run(ctx, bin, ['--version'], 30_000, env)
  return result.status === 0
    ? (result.stdout.trim() || result.stderr.trim()).split('\n')[0]?.trim() || null
    : null
}

export function inUse(ctx: ScriptContext, bin: string): boolean {
  const result = run(ctx, '/usr/sbin/lsof', ['-t', bin], 15_000)
  return Boolean(result.error || result.stdout?.trim() || result.stderr?.trim()) ||
    (result.status !== 0 && result.status !== 1)
}

export function retainExecutable(path: string) {
  const source = lstatSync(path, { bigint: true, throwIfNoEntry: false })
  if (!source?.isFile()) return
  // macos needs a path to the running inode for tcc attribution.
  const previous = join(dirname(path), `.tm-previous-${source.ino}-${basename(path)}`)
  try {
    linkSync(path, previous)
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== 'EEXIST' ||
      lstatSync(previous, { bigint: true, throwIfNoEntry: false })?.ino !== source.ino) throw error
  }
}

export function pruneRetainedExecutables(ctx: ScriptContext, dir: string) {
  // lsof cannot exclude an exec already in progress when it scans the inode.
  if (ctx.platform === 'darwin') return
  for (const entry of readdirSync(dir)) {
    const match = /^\.tm-previous-(\d+)-(.+)$/.exec(entry)
    if (!match) continue
    const [, inode, name] = match
    const original = lstatSync(join(dir, name!), { bigint: true, throwIfNoEntry: false })
    if (original?.ino === BigInt(inode!)) continue
    const previous = join(dir, entry)
    if (!inUse(ctx, previous)) rmSync(previous, { force: true })
  }
}

export function pointLink(link: string, target: string) {
  if (lstatSync(link, { throwIfNoEntry: false })?.isSymbolicLink() && readlinkSync(link) === target) return
  const next = `${link}.${process.pid}.next`
  symlinkSync(target, next)
  try {
    retainExecutable(link)
    renameSync(next, link)
  } finally {
    rmSync(next, { force: true })
  }
}

export function publishNativeVersion(dir: string, staged: string, version: string, link: string) {
  if (!/^[a-zA-Z0-9_-][a-zA-Z0-9._-]*$/.test(version)) throw new Error('invalid executable version')
  const destination = join(dir, version)
  const target = join(destination, basename(link))
  if (!lstatSync(target, { throwIfNoEntry: false })) {
    chmodSync(join(staged, basename(link)), 0o555)
    try {
      renameSync(staged, destination)
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code
      if ((code !== 'EEXIST' && code !== 'ENOTEMPTY') || !lstatSync(target, { throwIfNoEntry: false })) {
        throw error
      }
    }
  }
  chmodSync(target, 0o555)
  chmodSync(destination, 0o555)
  mkdirSync(dirname(link), { recursive: true })
  pointLink(link, target)
}

export function nativeHarness(
  name: string,
  relative: string,
  options: {
    install(ctx: ScriptContext, path: string): void
    update(ctx: ScriptContext, path: string): HarnessUpdateResult | void
    versionEnv?: NodeJS.ProcessEnv
    loginHint?: string
    login?: HarnessScript['login']
    credentials?: HarnessScript['credentials']
    signedIn?: HarnessScript['signedIn']
    prepareHome?: HarnessScript['prepareHome']
    usage?: HarnessScript['usage']
  },
) {
  function version({ ctx }: { ctx: ScriptContext }) {
    const path = findBinary(ctx, name, join(ctx.loginHome, relative))
    return {
      path,
      installed: path !== null,
      version: path ? reportedVersion(ctx, path, options.versionEnv) : null,
    }
  }

  const base = {
    name,
    version,
    install({ ctx }: { ctx: ScriptContext }) {
      const installed = version({ ctx })
      if (installed.installed) return installed
      options.install(ctx, join(ctx.loginHome, relative))
      return { ...version({ ctx }), changed: true }
    },
    update({ ctx }: { ctx: ScriptContext }) {
      const { path, version: before } = version({ ctx })
      if (!path) return { updated: false, message: 'not installed' }
      return options.update(ctx, path) ?? { updated: true, before }
    },
  }

  if (options.login && options.credentials && options.signedIn && options.prepareHome) {
    return defineHarness({
      ...base,
      loginHint: options.loginHint,
      login: options.login,
      credentials: options.credentials,
      signedIn: options.signedIn,
      prepareHome: options.prepareHome,
      usage: options.usage,
    })
  }
  return defineHarness(base)
}
