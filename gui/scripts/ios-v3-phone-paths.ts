import { execFile, spawnSync } from 'node:child_process'
import { dirname, join, normalize } from 'node:path'
import { promisify } from 'node:util'

const gitEnv = { ...process.env, GIT_TERMINAL_PROMPT: '0' }
const exec = promisify(execFile)
const sha40 = /^[0-9a-f]{40}$/
const frameworkPinFile = '.github/one-v3-sha'
const gitRemote = (repo: string, args: string[]) =>
  exec('git', args, { cwd: repo, encoding: 'utf8', env: gitEnv, timeout: 45_000 })

export const deviceCooldownMs = 20 * 60_000
export async function remoteHeads(repo: string, ...branches: string[]) {
  const refs = branches.map((branch) => `refs/heads/${branch}`)
  const { stdout } = await gitRemote(repo, ['ls-remote', '--exit-code', 'origin', ...refs])
  const advertised = stdout.trim().split('\n').map((line) => line.split('\t'))
  return refs.map((ref) => {
    const sha = advertised.find(([, name]) => name === ref)?.[0]
    if (!sha || !sha40.test(sha)) throw new Error(`missing ${ref} on origin in ${repo}`)
    return sha
  })
}

const git = (cwd: string, args: string[]) => {
  const result = spawnSync('git', args, { cwd, encoding: 'utf8', env: gitEnv, maxBuffer: 256 * 1024 * 1024 })
  return result.status === 0 ? result.stdout : undefined
}

export async function fetchPhoneCommits(repo: string, ...shas: string[]) {
  const missing = [...new Set(shas)].filter((sha) => spawnSync('git', ['cat-file', '-e', `${sha}^{commit}`], {
    cwd: repo, env: { ...gitEnv, GIT_NO_LAZY_FETCH: '1' }, stdio: 'ignore',
  }).status !== 0)
  // worktrees share tracking refs and fetch_head with unrelated fetches.
  if (missing.length) await gitRemote(repo, [
    'fetch', '--quiet', '--no-tags', '--no-write-fetch-head', '--no-auto-maintenance', '--refmap=', 'origin', ...missing,
  ])
}

export function isGitAncestor(repo: string, tip: string, source: string) {
  return git(repo, ['merge-base', '--is-ancestor', source, tip]) !== undefined
}

export const phoneUnreachableExitCode = 69
export const macDeviceServiceExitCode = 70
/** 'mac' when this Mac's CoreDeviceService stopped answering, so the phone is not at fault. */
export function phoneDeviceUnavailable(device: string): false | 'phone' | 'mac' {
  const readiness = spawnSync('xcrun', [
    'devicectl', 'device', 'info', 'lockState', '--device', device, '--timeout', '8', '--json-output', '-',
  ], { encoding: 'utf8', timeout: 10_000 })
  if (readiness.status === 0 && JSON.parse(readiness.stdout).result?.passcodeRequired === false) return false
  // devicectl bounds its own device wait at 8s, so outliving it means the service itself hung.
  const hung = readiness.signal !== null || /waiting for CoreDeviceService/.test(readiness.stdout + readiness.stderr)
  return hung ? 'mac' : 'phone'
}
export const unavailableExitCode = (reason: 'phone' | 'mac') =>
  reason === 'mac' ? macDeviceServiceExitCode : phoneUnreachableExitCode

export async function syncPhoneFramework(
  appRepo: string, appSHA: string, repo: string, branch: string, tip: string,
): Promise<{ tip: string; required?: string }> {
  const pin = await readPhoneFrameworkPin(appRepo, appSHA)
  if (!pin) return { tip }
  await fetchPhoneCommits(repo, tip)
  if (isGitAncestor(repo, tip, pin)) return { tip, required: pin }
  try {
    return await promotePhoneFramework(appRepo, appSHA, repo, branch, tip, pin)
  } catch (error) {
    // other lanes push to the showcase branch too; when it moved under our merge, merge onto its new tip
    const [moved] = await remoteHeads(repo, branch)
    if (!moved || moved === tip) throw error
    return await syncPhoneFramework(appRepo, appSHA, repo, branch, moved)
  }
}

async function readPhoneFrameworkPin(appRepo: string, appSHA: string) {
  await fetchPhoneCommits(appRepo, appSHA)
  const tracked = git(appRepo, ['ls-tree', appSHA, '--', frameworkPinFile])
  if (tracked === undefined) throw new Error(`Could not read framework pin at ${appSHA}`)
  if (!tracked) return
  const pin = git(appRepo, ['show', `${appSHA}:${frameworkPinFile}`])?.trim()
  if (!pin || !sha40.test(pin)) throw new Error(`Invalid framework pin at ${appSHA}:${frameworkPinFile}`)
  return pin
}

/** Team Machine main moved during a pin sync; the next round syncs the newer head. */
export class AppAdvanced extends Error {
  constructor(pin: string) { super(`Team Machine main advanced while syncing framework pin ${pin}`) }
}

async function promotePhoneFramework(appRepo: string, appSHA: string, repo: string, branch: string, tip: string, pin: string) {
  // a pin is on Contrast main, on the landing branch that feeds it, or the head of a published One release
  const { stdout } = await gitRemote(repo, ['ls-remote', 'origin', 'refs/heads/main', 'refs/heads/landing', 'refs/heads/release/one-*'])
  const heads = new Map(stdout.trim().split('\n').map((line) => line.split('\t').reverse() as [string, string]))
  const main = heads.get('refs/heads/main')
  const landing = heads.get('refs/heads/landing')
  if (!main || !landing || !sha40.test(main) || !sha40.test(landing)) throw new Error('Could not read Contrast main and landing')
  await fetchPhoneCommits(repo, main, landing)
  const authority = isGitAncestor(repo, main, pin) ? 'main' : isGitAncestor(repo, landing, pin) ? 'landing'
    : [...heads].find(([ref, sha]) => ref.startsWith('refs/heads/release/') && sha === pin)?.[0]
  if (!authority) throw new Error(`Framework pin ${pin} is not on Contrast main, landing or a One release branch`)
  const required = pin
  if (isGitAncestor(repo, tip, required)) return { tip, required }
  await fetchPhoneCommits(repo, required)
  // the lander regenerates outputs when it promotes landing to main, so main and the landing-fed tip
  // disagree on them; the tip's landing copy is the newer one.
  const { stdout: merged } = await gitRemote(repo, ['merge-tree', '--write-tree', '-X', 'ours', tip, required])
  const tree = merged.trim()
  if (!sha40.test(tree)) throw new Error(`Could not merge framework pin ${required} into ${branch}`)
  // the tip's own date keeps the merge identical for the same inputs, so later rounds see no new framework
  const date = git(repo, ['show', '-s', '--format=%cI', tip])
  const { stdout: commit } = await exec('git', [
    'commit-tree', tree, '-p', tip, '-p', required, '-m', `Require Contrast ${pin.slice(0, 12)} for Team Machine ${appSHA.slice(0, 12)}`,
  ], { cwd: repo, encoding: 'utf8', timeout: 45_000, env: { ...gitEnv, ...(date && { GIT_AUTHOR_DATE: date, GIT_COMMITTER_DATE: date }) } })
  const next = commit.trim()
  const [latestApp] = await remoteHeads(appRepo, 'main')
  if (latestApp !== appSHA) throw new AppAdvanced(pin)
  // remote builders fetch by commit, so the merge goes to the showcase branch; it extends the tip, so the push fast-forwards
  await gitRemote(repo, ['push', '--quiet', 'origin', `${next}:refs/heads/${branch}`])
  console.log(`Built ${next} on ${branch} for Team Machine ${appSHA} using Contrast ${required} from ${authority}`)
  return { tip: next, required }
}

// the phone updater replaces the running app on every install, so it builds only when a changed
// path can reach the iOS app. a path is skipped only when listed here; anything unknown builds.
// each pattern was checked against what `ios:release:v3` reads: gui/scripts/ios-v3.ts and
// the one-v3 / peach-engine closure build in the framework checkout.

const iosBuildScripts =
  /^gui\/scripts\/(ios-v3\.ts|ios-v3-swift-packages\.ts|ensure-gui-native-install\.ts|ota-release-notes\.ts|ios-v3-packages\/|build-ghosttykit-ios\.sh|ghosttykit-zig\.sh)/

// the app repo: only gui/ and the root toolchain files that bun and mise read from gui/ feed the build.
const appToolchain = /^(mise\.toml|\.mise\.toml|\.mise\/|\.tool-versions|package\.json|bun\.lockb?|bunfig\.toml|\.gitmodules|\.github\/one-v3-sha)$/
const appSkipped = [
  /^gui\/(docs|docs-app|conformance|flows|linux|server|\.agents)\//,
  /^gui\/goals\.md$/,
  /^gui\/macos\//,
  /\.test\.(tsx?|sh)$/,
  // platform files never resolve on iOS.
  /\.(android|desktop|linux|macos|web|windows)\.[a-z]+$/,
]

const frameworkSkipped = [
  /^(docs|plans|specs|promo|demos|examples|templates|workers|artifacts|conformance-corpus|skills|app-sootsim|integrations|actions|test|tests|\.github|\.agents|\.team-machine|\.vscode|\.xcodebuildmcp)\//,
  /^(app\/api|src\/server|scripts\/(?:ops|check|debug|bench|ci|testing))\//,
  // workspace packages nothing in the iOS build names or imports.
  /^packages\/(better-auth-d1|contrast-box-adapter|contrast-runner|contrastbot|icreds|peach-library-conformance|peachsim-mobile|rn-conformance|rn-library-conformance|shell|tool-runtime)\//,
  /^packages\/[^/]+\/(docs|plans|test)\//,
  // core.ts leaves core-abi/macos out of the shared core module.
  /^packages\/peach-engine\/core-abi\/macos\//,
  /\.(md|test\.tsx?|macos\.tsx?)$/,
  /^(LICENSE|\.gitignore|\.gitattributes|\.worktreeinclude)$/,
]

// gui files that only the iOS module graph can pull in. ControlRoom.tsx and the other web and
// macOS shells live here, so a path inside these dirs feeds the phone only when iOS resolution reaches it.
const guiGraph = /^gui\/(interface|features|theme)\//
// limesync reads every file in this directory without importing it.
const guiAlwaysBuilt = /^gui\/features\/tm\/data\//
const codeFile = /\.(tsx?|jsx?|mjs|cjs)$/
const resolveSuffixes = ['.ios', '.native', '']
const resolveExtensions = ['.tsx', '.ts', '.jsx', '.js', '.mjs', '.cjs', '.json']
// every quoted specifier after import, export-from, require or a dynamic import, type-only ones
// included: counting too much only costs a build.
const importSpecifier = /(?:\b(?:import|export)\b[^'"`;]*?\bfrom\s*|\bimport\s*\(?\s*|\brequire\s*\(\s*)['"]([^'"\n]+)['"]/g

function readBlobs(repo: string, sha: string, paths: string[]) {
  const result = spawnSync('git', ['cat-file', '--batch'], {
    cwd: repo, env: gitEnv, input: paths.map((path) => `${sha}:${path}\n`).join(''), maxBuffer: 1 << 30,
  })
  if (result.status !== 0) return undefined
  const out = result.stdout
  const blobs = new Map<string, string>()
  let at = 0
  for (const path of paths) {
    const end = out.indexOf(10, at)
    const size = Number(out.toString('utf8', at, end).split(' ')[2])
    if (!Number.isInteger(size)) return undefined
    blobs.set(path, out.toString('utf8', end + 1, end + 1 + size))
    at = end + 1 + size + 1
  }
  return blobs
}

// every gui file the iOS bundle can import at `sha`, resolving .ios, then .native, then the plain file.
export function iosReachable(repo: string, sha: string): Set<string> | undefined {
  const listed = git(repo, ['ls-tree', '-r', '--name-only', '-z', sha, '--', 'gui'])
  if (listed === undefined) return undefined
  const files = new Set(listed.split('\0').filter(Boolean))
  const entries = [...files].filter((file) =>
    codeFile.test(file) && !file.endsWith('.d.ts') &&
    (!guiGraph.test(file) || guiAlwaysBuilt.test(file)) && staticFeeds('app', file),
  )
  const reached = new Set<string>(entries)
  const sources = readBlobs(repo, sha, entries)
  if (!sources) return undefined
  const queue = [...entries]
  const sourceOf = new Map(sources)
  const resolve = (from: string, specifier: string) => {
    const base = specifier.startsWith('~/')
      ? `gui/${specifier.slice(2)}`
      : specifier.startsWith('.') ? join(dirname(from), specifier) : undefined
    if (!base) return []
    const normal = normalize(base)
    if (files.has(normal)) return [normal]
    for (const root of [normal, join(normal, 'index')]) {
      for (const suffix of resolveSuffixes) {
        const found = resolveExtensions.map((ext) => root + suffix + ext).filter((file) => files.has(file))
        if (found.length) return found
      }
    }
    return []
  }
  while (queue.length) {
    const batch = queue.splice(0)
    const missing = batch.filter((file) => !sourceOf.has(file) && codeFile.test(file))
    const more = missing.length ? readBlobs(repo, sha, missing) : new Map<string, string>()
    if (!more) return undefined
    for (const [file, text] of more) sourceOf.set(file, text)
    for (const file of batch) {
      const text = sourceOf.get(file)
      if (text === undefined) continue
      for (const [, specifier] of text.matchAll(importSpecifier)) {
        for (const target of resolve(file, specifier)) {
          if (!reached.has(target)) {
            reached.add(target)
            queue.push(target)
          }
        }
      }
    }
  }
  return reached
}

export type PhoneRepo = 'app' | 'framework'

function staticFeeds(repo: PhoneRepo, path: string) {
  if (repo === 'app') {
    if (appToolchain.test(path)) return true
    if (!path.startsWith('gui/')) return false
    if (path.startsWith('gui/scripts/')) return iosBuildScripts.test(path)
    return !appSkipped.some((pattern) => pattern.test(path))
  }
  return !frameworkSkipped.some((pattern) => pattern.test(path))
}

// a `[phone-build]` in a subject, or a `Phone-Build: now` trailer line, makes the updater build whatever the paths say.
const forcesBuild = (message: string) => {
  const lines = message.split('\n')
  return lines[0].includes('[phone-build]') || lines.some((line) => line.trim() === 'Phone-Build: now')
}
// a `Phone-Build: skip` trailer line marks a commit that cannot change the phone app.
const skipsBuild = (message: string) => message.split('\n').some((line) => line.trim() === 'Phone-Build: skip')

export type PhoneDecision = { build: boolean; reason: string }

export function phoneDecision(
  repos: readonly { name: string; role: PhoneRepo; path: string; installed?: string; next: string }[],
): PhoneDecision {
  const feeding: string[] = []
  let unchanged = 0
  for (const { name, role, path, installed, next } of repos) {
    if (installed === next) {
      unchanged += 1
      continue
    }
    if (!installed) return { build: true, reason: `${name} has no installed commit` }
    const changed = git(path, ['diff', '--name-only', '--no-renames', '--no-ext-diff', '-z', installed, next])
    const messages = git(path, ['log', '--no-merges', '--format=%x01%B', `${installed}..${next}`])
    if (changed === undefined || messages === undefined) {
      return { build: true, reason: `${name} ${installed.slice(0, 10)}..${next.slice(0, 10)} is not readable` }
    }
    const commits = messages.split('\x01').filter((message) => message.trim())
    if (commits.some(forcesBuild)) return { build: true, reason: `${name} commit asks for a phone build` }
    if (commits.every(skipsBuild)) continue
    let hits = changed.split('\0').filter((file) =>
      file && staticFeeds(role, file),
    )
    const graphed = role === 'app' ? hits.filter((file) => guiGraph.test(file) && !guiAlwaysBuilt.test(file)) : []
    if (graphed.length) {
      // a changed file matters only if iOS imports it in either tree (a deleted one is in the old tree).
      const reach = [iosReachable(path, installed), iosReachable(path, next)]
      if (!reach[0] || !reach[1]) return { build: true, reason: `${name} import graph is not readable` }
      hits = hits.filter((file) => !graphed.includes(file) || reach[0]!.has(file) || reach[1]!.has(file))
    }
    if (hits.length) {
      feeding.push(`${name} ${hits.slice(0, 3).join(', ')}${hits.length > 3 ? ` (+${hits.length - 3} more)` : ''}`)
    }
  }
  if (feeding.length) return { build: true, reason: feeding.join('; ') }
  return { build: false, reason: unchanged === repos.length ? 'nothing changed' : 'no changed path feeds the iOS app' }
}
