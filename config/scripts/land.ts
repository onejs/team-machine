// publish this checkout's commits onto the latest main from an independent clone,
// so a dirty or shared primary checkout is never rebased in place. afterward a
// primary checkout on main moves to what was published, keeping local edits.
//
//   tm run land                     land, then move a primary main checkout
//   tm run land dry_run=true        print the plan
//   tm run land check='bun test'    run a check in the clone before pushing
//   tm run land merge=true          land as one merge commit
//   tm run land commit=<sha>,<sha>  land only these commits
//   tm run land timeout=300         seconds a fetch or push may take (default 120)
import { spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, readFileSync, readdirSync, realpathSync, rmSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { basename, dirname, join } from 'node:path'
import { defineScript } from 'team-machine'

const PUSH_REPLAYS = 5
const PUSH_UNPACK_RETRIES = 3
// a stalled transport must not hang the landing; `timeout=` changes the bound
let remoteTimeoutMs = 120_000
const CLONE_PREFIX = 'team-machine-land-'

interface Commit { sha: string; subject: string }
interface Landed extends Commit { source_sha: string }
interface Summary {
  dry_run: boolean
  source: string
  source_snapshot: string
  fresh_origin: string
  candidates: Commit[]
  duplicates: Commit[]
  skipped_merges: Commit[]
  landed: Landed[]
  merge_commit?: string
  conflict?: { commit: Commit; paths: string[]; same_subject_upstream: Commit[] }
  checks: string[]
  validation_receipt?: string
  pushed: boolean
  remote_after_push?: string
  stopped?: string
  source_sync?: string
}

class GitError extends Error {}

// inherited path overrides could point a command at the shared repository
const scrubbed = () => {
  const env: Record<string, string> = {}
  for (const [key, value] of Object.entries(process.env)) {
    if (value !== undefined && !(key.startsWith('GIT_') && key !== 'GIT_SSH_COMMAND' && key !== 'GIT_EXEC_PATH')) env[key] = value
  }
  return env
}

interface GitOptions { hooks?: boolean; input?: string; ssh?: string }

function git(cwd: string | null, args: string[], options: GitOptions = {}) {
  const remote = args.some((arg) => arg === 'fetch' || arg === 'push' || arg === 'ls-remote')
  const env = { ...scrubbed(), GIT_NO_LAZY_FETCH: '0' }
  if (remote) {
    if (!options.ssh) throw new GitError(`git ${args.join(' ')} needs the repository's ssh command`)
    Object.assign(env, { GIT_TERMINAL_PROMPT: '0', GIT_SSH_COMMAND: options.ssh })
  }
  const argv = [...(options.hooks === false ? ['-c', 'core.hooksPath=/dev/null'] : []), ...(cwd ? ['-C', cwd] : []), ...args]
  const result = spawnSync('git', argv, {
    env,
    encoding: 'utf8',
    input: options.input,
    maxBuffer: 1 << 30,
    timeout: remote ? remoteTimeoutMs : undefined,
  })
  if (result.error) throw new GitError(`git ${args.join(' ')}: ${result.error.message}`)
  return { ok: result.status === 0, stdout: result.stdout, stderr: result.stderr.trim() }
}

function must(cwd: string | null, args: string[], options: GitOptions = {}) {
  const result = git(cwd, args, options)
  if (!result.ok) throw new GitError(`git ${args.join(' ')} failed: ${result.stderr}`)
  return result.stdout
}

const read = (cwd: string, args: string[]) => {
  const result = git(cwd, args)
  return result.ok ? result.stdout.trim() || undefined : undefined
}

/** the repository's own ssh command (an inherited GIT_SSH_COMMAND first), never prompting */
function sshCommand(root: string) {
  const result = spawnSync('tm', ['_git-ssh-command', 'noninteractive'], { cwd: root, encoding: 'utf8' })
  if (result.status !== 0) throw new Error(`tm _git-ssh-command: ${result.stderr.trim()}`)
  return result.stdout.trim()
}

const pidLive = (pid: number) => {
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === 'EPERM'
  }
}

/** the folder managed worktrees live in, where a killed land's leftovers are swept */
function cloneParent(stateDir: string) {
  const policy = JSON.parse(spawnSync('tm', ['machine', 'policy', '--json'], { encoding: 'utf8' }).stdout || '{}')
  const fallback = stateDir === join(homedir(), '.team-machine') ? join(homedir(), '.worktrees') : join(stateDir, 'worktrees')
  const parent = policy.worktree_root ?? fallback
  mkdirSync(parent, { recursive: true })
  const real = realpathSync(parent)
  for (const name of readdirSync(real)) {
    if (!name.startsWith(CLONE_PREFIX)) continue
    const owner = Number(name.split('-').at(-3))
    if (owner && !pidLive(owner)) rmSync(join(real, name), { recursive: true, force: true })
  }
  return real
}

let sequence = 0

/** an independent clone sharing the source objects, never a linked worktree */
function createClone(parent: string, source: Source, snapshot: string, materialize: boolean) {
  const repo = basename(source.root).replace(/[^A-Za-z0-9]/g, '-')
  const path = join(parent, `${CLONE_PREFIX}${repo}-${process.pid}-${Date.now()}-${sequence++}`)
  try {
    must(null, ['init', '--quiet', path])
    mkdirSync(join(path, '.git/objects/info'), { recursive: true })
    writeFileSync(join(path, '.git/objects/info/alternates'), `${join(source.commonGitDir, 'objects')}\n`)
    must(path, ['remote', 'add', 'origin', source.originUrl])
    if (read(source.root, ['config', '--bool', '--get', 'remote.origin.promisor']) === 'true') {
      must(path, ['config', 'remote.origin.promisor', 'true'])
      const filter = read(source.root, ['config', '--get', 'remote.origin.partialclonefilter'])
      if (filter) must(path, ['config', 'remote.origin.partialclonefilter', filter])
    }
    if (source.ssh) must(path, ['config', 'core.sshCommand', source.ssh])
    must(path, ['fetch', '--no-tags', 'origin', 'refs/heads/main:refs/remotes/origin/main'], { ssh: sshCommand(source.root) })
    must(path, ['cat-file', '-e', `${snapshot}^{commit}`])
    for (const key of ['user.name', 'user.email']) {
      const value = read(source.root, ['config', '--get', key])
      if (value) must(path, ['config', key, value])
    }
    if (materialize) must(path, ['checkout', '--quiet', '-b', `tm-land-${snapshot.slice(0, 12)}`, 'refs/remotes/origin/main'], { hooks: false })
    return path
  } catch (error) {
    rmSync(path, { recursive: true, force: true })
    throw error
  }
}

interface Source { root: string; commonGitDir: string; originUrl: string; ssh?: string }

function openSource(path: string): Source {
  const root = realpathSync(must(path, ['rev-parse', '--show-toplevel']).trim())
  const commonGitDir = realpathSync(must(root, ['rev-parse', '--path-format=absolute', '--git-common-dir']).trim())
  const originUrl = must(root, ['remote', 'get-url', 'origin']).trim()
  if (!originUrl) throw new Error('the checkout has an empty origin URL')
  return { root, commonGitDir, originUrl, ssh: read(root, ['config', '--get', 'core.sshCommand']) }
}

const head = (cwd: string) => must(cwd, ['rev-parse', '--verify', 'HEAD^{commit}']).trim()
const lines = (text: string) => text.split('\n').filter(Boolean)

/** first-parent only: side-branch history never lands implicitly */
function commitsBetween(clone: string, base: string, tip: string): Commit[] {
  return lines(must(clone, ['log', '--reverse', '--first-parent', '--format=%H%x1f%s', `${base}..${tip}`])).map((line) => {
    const [sha, subject] = line.split('\x1f') as [string, string]
    return { sha, subject }
  })
}

function selectCandidates(clone: string, candidates: Commit[], requested: string[]) {
  if (!requested.length) return candidates
  const selected = new Set<string>()
  for (const id of requested) {
    if (!/^[0-9a-f]{7,40}$/i.test(id)) throw new Error(`commit requires a full or abbreviated hex commit ID: ${id}`)
    const sha = must(clone, ['rev-parse', '--verify', `${id}^{commit}`]).trim()
    if (!candidates.some((commit) => commit.sha === sha)) throw new Error(`selected commit ${id} is not a first-parent candidate outside fresh origin/main`)
    if (selected.has(sha)) throw new Error(`selected commit ${id} was requested more than once`)
    selected.add(sha)
  }
  return candidates.filter((commit) => selected.has(commit.sha))
}

type Action = 'pick' | 'skip' | 'mainline'

/**
 * a linear commit cherry-picks. a two-parent merge lands only when its merged-in
 * side is already on origin/main: one adding no content or no recorded resolution
 * is skipped, one with a resolution replays against its first parent.
 */
function classify(clone: string, origin: string, sha: string): Action {
  const [, first, second, extra] = must(clone, ['rev-list', '--parents', '-n', '1', sha]).trim().split(/\s+/)
  if (!second) return 'pick'
  if (extra) throw new Error(`cannot safely land octopus merge commit ${sha}; stopping before any cherry-pick`)
  const markers = git(clone, ['grep', '-l', '-e', '^<<<<<<< ', sha, '--'], { hooks: false })
  if (markers.ok) throw new Error(`merge commit ${sha} contains unresolved conflict markers; stopping before any cherry-pick`)
  if (markers.stderr) throw new Error(`could not inspect merge commit ${sha} for conflict markers: ${markers.stderr}`)
  const ancestor = git(clone, ['merge-base', '--is-ancestor', second, origin], { hooks: false })
  if (!ancestor.ok) {
    throw new Error(ancestor.stderr
      ? `could not verify the second parent of merge commit ${sha}: ${ancestor.stderr}`
      : `cannot safely land merge commit ${sha}: second parent ${second} is not on origin/main, so its side-branch content is unreviewed; stopping before any cherry-pick`)
  }
  if (must(clone, ['rev-parse', `${sha}^{tree}`]) === must(clone, ['rev-parse', `${first}^{tree}`])) return 'skip'
  const resolution = must(clone, ['show', '--format=', '--remerge-diff', '--no-ext-diff', '--no-textconv', '--no-renames', sha])
  return resolution.trim() ? 'mainline' : 'skip'
}

function patchId(clone: string, sha: string) {
  const patch = must(clone, ['diff-tree', '--no-commit-id', '--no-ext-diff', '--no-textconv', '--no-renames', '--patch', '-r', sha])
  if (!patch) return undefined
  const ids = lines(must(null, ['patch-id', '--stable'], { input: patch }))
  if (ids.length > 1) throw new Error(`git patch-id returned multiple IDs for ${sha}`)
  return ids[0]?.split(' ')[0]
}

/** patch ids already upstream, including twins a later sync merge made reachable */
function upstreamPatchIds(clone: string, origin: string, oldest: Commit | undefined) {
  if (!oldest) return new Set<string>()
  const firstParent = must(clone, ['rev-list', '--parents', '-n', '1', oldest.sha]).trim().split(/\s+/)[1]
  const log = ['log', '--no-merges', '--format=%H', '--no-ext-diff', '--no-textconv', '--no-renames', '--patch', origin, ...(firstParent ? [`^${firstParent}`] : [])]
  const result = spawnSync('bash', ['-o', 'pipefail', '-c', 'git -C "$1" "${@:2}" | git patch-id --stable', 'land', clone, ...log], {
    env: { ...scrubbed(), GIT_NO_LAZY_FETCH: '0' },
    encoding: 'utf8',
    maxBuffer: 1 << 28,
  })
  if (result.status !== 0) throw new Error(`upstream patch stream failed for ${origin}: ${result.stderr.trim()}`)
  return new Set(lines(result.stdout).map((line) => line.split(' ')[0]!))
}

/** stamp the first-authored source id once, so chains of replays keep it */
function stampSource(clone: string, source: string) {
  const message = must(clone, ['log', '-1', '--format=%B', 'HEAD'])
  if (!message.split('\n').some((line) => line.trimStart().startsWith('Original-Commit:'))) {
    // land keeps redundant commits, so a pick already on main is empty here
    // --trailer joins the existing trailer block; a separate paragraph would hide Deploy and session trailers from git
    must(clone, ['commit', '--amend', '--allow-empty', '--no-gpg-sign', '--no-edit', '--trailer', `Original-Commit: ${source}`], { hooks: false })
  }
  return head(clone)
}

/** CI rejects unformatted Rust: check touched files with their crate's edition */
function unformattedRust(root: string, touched: string[]) {
  const failing = touched.filter((path) => {
    if (!path.endsWith('.rs') || !existsSync(join(root, path))) return false
    let dir = dirname(join(root, path))
    while (dir.startsWith(root)) {
      const manifest = join(dir, 'Cargo.toml')
      if (existsSync(manifest)) {
        const edition = /^\s*edition\s*=\s*"?([^"\s]+)"?/m.exec(readFileSync(manifest, 'utf8'))?.[1]
        if (!edition) return false
        return spawnSync('rustfmt', ['--check', '--edition', edition, join(root, path)], { cwd: root, stdio: 'ignore' }).status !== 0
      }
      dir = dirname(dir)
    }
    return false
  })
  return failing.length ? failing.join(', ') : undefined
}

/** move to a new main only when it left every landed path alone, since the checks never saw that pairing */
function freshMain(clone: string, base: string, touched: string[], ssh: string) {
  if (!git(clone, ['fetch', '--no-tags', 'origin', 'main'], { hooks: false, ssh }).ok) throw new Error('fetch of the new main failed')
  const upstream = must(clone, ['rev-parse', '--verify', 'FETCH_HEAD^{commit}']).trim()
  const moved = lines(must(clone, ['diff', '--name-only', '--no-renames', `${base}..${upstream}`])).find((path) => touched.includes(path))
  if (moved) throw new Error(`new main also changed ${moved}; rerun the checks`)
  return upstream
}

function moveTo(clone: string, commit: string) {
  must(clone, ['read-tree', '-u', '-m', 'HEAD', commit], { hooks: false })
  must(clone, ['update-ref', 'HEAD', commit], { hooks: false })
}

function replayOnto(clone: string, base: string, touched: string[], ssh: string, merge: string | undefined) {
  const upstream = freshMain(clone, base, touched, ssh)
  const checked = head(clone)
  try {
    moveTo(clone, upstream)
    if (merge) must(clone, ['merge', '--no-ff', '--no-gpg-sign', '-m', `Merge source commit ${merge.slice(0, 12)}`, merge], { hooks: false })
    else must(clone, ['cherry-pick', '--no-gpg-sign', '--keep-redundant-commits', `${base}..${checked}`], { hooks: false })
  } catch (error) {
    git(clone, [merge ? 'merge' : 'cherry-pick', '--abort'], { hooks: false })
    throw new Error(`replay onto the new main did not apply cleanly: ${(error as Error).message}`)
  }
  return upstream
}

const remoteStorageFailed = (stderr: string) =>
  stderr.includes('remote unpack failed') || stderr.includes('GH009')
  || stderr.split('\n').some((line) => line.includes('[remote rejected]') && line.trimEnd().endsWith('(failed)'))

function conflictPaths(clone: string) {
  return lines(must(clone, ['diff', '--name-only', '--diff-filter=U']))
}

/** keep the checked commits as a bundle and a receipt naming what the checks saw */
function preserveCandidate(clone: string, summary: Summary, stateDir: string) {
  const candidate = head(clone)
  const receipts = join(stateDir, 'land-receipts')
  mkdirSync(receipts, { recursive: true, mode: 0o700 })
  const bundle = join(receipts, `${candidate}.bundle`)
  must(clone, ['bundle', 'create', bundle, 'HEAD', `^${summary.fresh_origin}`])
  const path = join(receipts, `${candidate}.json`)
  writeFileSync(path, JSON.stringify({
    schema: 'tm-land-validation@1',
    source: summary.source,
    source_snapshot: summary.source_snapshot,
    base: summary.fresh_origin,
    candidate,
    tree: must(clone, ['rev-parse', 'HEAD^{tree}']).trim(),
    checks: summary.checks,
    bundle,
  }, null, 2), { mode: 0o600 })
  return path
}

function land(clone: string, source: Source, snapshot: string, args: Args, stateDir: string): Summary {
  const ssh = sshCommand(source.root)
  const origin = must(clone, ['rev-parse', '--verify', 'refs/remotes/origin/main^{commit}']).trim()
  const candidates = selectCandidates(clone, commitsBetween(clone, origin, snapshot), args.commits)
  // a merge lands the source commits themselves, so replay rules do not apply
  const replayed = args.merge ? [] : candidates
  const actions = replayed.map((commit) => classify(clone, origin, commit.sha))
  const ids = replayed.map((commit) => patchId(clone, commit.sha))
  const upstream = ids.some(Boolean) ? upstreamPatchIds(clone, origin, replayed[0]) : new Set<string>()
  const summary: Summary = {
    dry_run: args.dryRun, source: source.root, source_snapshot: snapshot, fresh_origin: origin,
    candidates, duplicates: [], skipped_merges: [], landed: [], checks: [], pushed: false,
  }
  const survivors: [Commit, Action][] = []
  replayed.forEach((commit, index) => {
    const id = ids[index]
    if (id && upstream.has(id)) summary.duplicates.push(commit)
    else survivors.push([commit, actions[index]!])
  })
  if (args.dryRun || (args.merge ? !candidates.length : !survivors.length)) return summary

  if (args.merge) {
    const merged = git(clone, ['merge', '--no-ff', '--no-gpg-sign', '-m', `Merge source commit ${snapshot.slice(0, 12)}`, snapshot], { hooks: false })
    if (merged.ok) {
      summary.landed = candidates.map((commit) => ({ ...commit, source_sha: commit.sha }))
    } else {
      const paths = conflictPaths(clone)
      if (git(clone, ['rev-parse', '--verify', '-q', 'MERGE_HEAD'], { hooks: false }).ok) must(clone, ['merge', '--abort'], { hooks: false })
      if (!paths.length) summary.stopped = `merge of ${snapshot} failed without conflicted paths; nothing was pushed: ${merged.stderr}`
      else summary.conflict = { commit: candidates.at(-1)!, paths, same_subject_upstream: [] }
    }
  }
  for (const [commit, action] of survivors) {
    if (action === 'skip') {
      summary.skipped_merges.push(commit)
      continue
    }
    // a recorded merge resolution replays against the first parent
    const picked = git(clone, ['cherry-pick', '--no-gpg-sign', '--keep-redundant-commits', ...(action === 'mainline' ? ['-m', '1'] : []), commit.sha], { hooks: false })
    if (picked.ok) {
      summary.landed.push({ ...commit, sha: stampSource(clone, commit.sha), source_sha: commit.sha })
      continue
    }
    const paths = conflictPaths(clone)
    if (git(clone, ['rev-parse', '--verify', '-q', 'CHERRY_PICK_HEAD'], { hooks: false }).ok) must(clone, ['cherry-pick', '--abort'], { hooks: false })
    if (!paths.length) {
      summary.stopped = `cherry-pick ${commit.sha} failed without conflicted paths; nothing was pushed`
      return summary
    }
    const sameSubject = lines(must(clone, ['log', '--format=%H%x1f%s', '--fixed-strings', '--grep', commit.subject, origin, '--', ...paths]))
      .map((line) => line.split('\x1f') as [string, string])
      .filter(([, subject]) => subject === commit.subject)
      .map(([sha, subject]) => ({ sha, subject }))
    summary.conflict = { commit, paths, same_subject_upstream: sameSubject }
    break
  }
  if (!summary.landed.length) return summary

  const touched = lines(must(clone, ['diff', '--name-only', '--no-renames', `${origin}..HEAD`]))
  const unformatted = unformattedRust(clone, touched)
  if (unformatted) {
    summary.stopped = `rustfmt would reformat ${unformatted}; run \`cargo fmt\` and amend, nothing was pushed`
    return summary
  }
  for (const check of args.checks) {
    const trusted = [process.env.MISE_TRUSTED_CONFIG_PATHS, clone].filter(Boolean).join(':')
    const ran = spawnSync('sh', ['-lc', check], {
      cwd: clone,
      stdio: ['ignore', 2, 2],
      env: { ...scrubbed(), TM_LAND_TOUCHED_PATHS: touched.join('\n'), MISE_TRUSTED_CONFIG_PATHS: trusted },
    })
    if (ran.status !== 0) {
      summary.stopped = `check failed: ${check}`
      return summary
    }
    summary.checks.push(check)
  }
  if (must(clone, ['status', '--porcelain=v1']).trim()) {
    summary.stopped = 'a check left the isolated clone dirty; nothing was pushed'
    return summary
  }

  // main moves while checks run: replay onto it only when it left every landed path alone
  let base = origin
  const checked = head(clone)
  let rejections = 0
  let unpackFailures = 0
  for (;;) {
    const pushed = git(clone, ['push', 'origin', 'HEAD:refs/heads/main'], { hooks: false, ssh })
    if (pushed.ok) break
    if (remoteStorageFailed(pushed.stderr)) {
      if (++unpackFailures > PUSH_UNPACK_RETRIES) {
        summary.stopped = `the server failed to store the push ${unpackFailures} times; nothing was pushed: ${pushed.stderr}`
        return summary
      }
      continue
    }
    try {
      if (++rejections > PUSH_REPLAYS) throw new Error(`${PUSH_REPLAYS} replays onto a moving main`)
      base = replayOnto(clone, base, touched, ssh, args.merge ? snapshot : undefined)
    } catch (error) {
      // the receipt must name the commit the checks ran on
      must(clone, ['read-tree', '-u', '--reset', checked], { hooks: false })
      must(clone, ['update-ref', 'HEAD', checked], { hooks: false })
      summary.validation_receipt = preserveCandidate(clone, summary, stateDir)
      summary.stopped = `push was rejected; nothing was rewritten (${(error as Error).message}): ${pushed.stderr}`
      return summary
    }
  }
  if (args.merge) {
    summary.merge_commit = head(clone)
  } else {
    const published = lines(must(clone, ['rev-list', '--reverse', `${base}..HEAD`]))
    if (published.length !== summary.landed.length) throw new Error('published stack length changed')
    summary.landed.forEach((commit, index) => { commit.sha = published[index]! })
  }
  summary.pushed = true
  summary.remote_after_push = git(clone, ['ls-remote', '--exit-code', 'origin', 'refs/heads/main'], { ssh }).stdout.split(/\s/)[0]
  return summary
}

/**
 * a primary checkout on main moves to what was published: one ref transaction
 * for main and origin/main, and a two-tree update that keeps local edits or refuses.
 */
async function syncSource(source: Source, clone: string, summary: Summary) {
  if (!summary.pushed || summary.conflict || summary.stopped) return
  const gitDir = realpathSync(must(source.root, ['rev-parse', '--path-format=absolute', '--git-dir']).trim())
  const onMain = () => read(source.root, ['symbolic-ref', '-q', 'HEAD']) === 'refs/heads/main'
  if (gitDir !== source.commonGitDir || !onMain()) return
  if (commitsBetween(clone, summary.fresh_origin, summary.source_snapshot).some((commit) => !summary.candidates.some((candidate) => candidate.sha === commit.sha))) {
    summary.source_sync = 'not synchronized: source commits were omitted from this landing'
    return
  }
  try {
    let published = head(clone)
    if (!onMain() || head(source.root) !== summary.source_snapshot) throw new Error('source checkout changed during landing')
    must(source.root, ['fetch', '--no-tags', '--no-write-fetch-head', clone, 'HEAD'], { ssh: sshCommand(source.root) })
    const tracking = read(source.root, ['rev-parse', '--verify', 'refs/remotes/origin/main^{commit}'])
    if (tracking) {
      if (git(clone, ['merge-base', '--is-ancestor', published, tracking], { hooks: false }).ok) published = tracking
      else if (!git(clone, ['merge-base', '--is-ancestor', tracking, published], { hooks: false }).ok) throw new Error('source origin/main changed to unrelated history')
    }
    const transaction = Bun.spawn(['git', '-C', source.root, 'update-ref', '--stdin'], { env: scrubbed(), stdin: 'pipe', stdout: 'pipe', stderr: 'pipe' })
    const replies = transaction.stdout.pipeThrough(new TextDecoderStream()).getReader()
    let buffered = ''
    const reply = async () => {
      while (!buffered.includes('\n')) {
        const { value, done } = await replies.read()
        if (done) break
        buffered += value
      }
      const [line = '', ...rest] = buffered.split('\n')
      buffered = rest.join('\n')
      return line.trim()
    }
    try {
      transaction.stdin.write(`start\nupdate refs/heads/main ${published} ${summary.source_snapshot}\nupdate refs/remotes/origin/main ${published} ${tracking ?? '0'.repeat(published.length)}\nprepare\n`)
      await transaction.stdin.flush()
      for (const expected of ['start: ok', 'prepare: ok']) if ((await reply()) !== expected) throw new Error('source refs changed or are locked')
      // preparing the branch update locks HEAD; check it stayed on main before touching files
      if (!onMain()) throw new Error('source branch changed during landing')
      must(source.root, ['read-tree', '-u', '-m', summary.source_snapshot, published])
      transaction.stdin.write('commit\n')
      await transaction.stdin.flush()
      if ((await reply()) !== 'commit: ok') throw new Error('primary-main ref transaction did not commit')
    } finally {
      // closing stdin aborts a prepared transaction that never committed
      transaction.stdin.end()
      await transaction.exited
    }
    // carry each authored session note onto its rewrite
    let notes = 0
    for (const commit of summary.landed) {
      const note = read(source.root, ['notes', '--ref', 'team-machine', 'show', commit.source_sha])
      if (!note || read(source.root, ['notes', '--ref', 'team-machine', 'show', commit.sha])) continue
      if (git(source.root, ['notes', '--ref', 'team-machine', 'add', '-m', note, commit.sha]).ok) notes++
    }
    summary.source_sync = `updated to ${published}${notes ? ` (preserved ${notes} source note(s))` : ''}`
  } catch (error) {
    summary.source_sync = `not synchronized: ${(error as Error).message}`
    summary.stopped = `push succeeded; primary checkout ${summary.source_sync}`
  }
}

function render(summary: Summary, sourceAfter: string, dirtyAfter: number) {
  const out: string[] = [`land: ${summary.dry_run ? 'DRY RUN' : 'EXECUTED'}`, `  source: ${summary.source}`, `  source HEAD: ${summary.source_snapshot}`, `  fresh origin/main: ${summary.fresh_origin}`]
  const list = (label: string, commits: Commit[]) => {
    out.push(commits.length ? `  ${label}:` : `  ${label}: none`)
    for (const commit of commits) out.push(`    ${commit.sha.slice(0, 12)} ${commit.subject}`)
  }
  const excluded = new Set([...summary.duplicates, ...summary.skipped_merges].map((commit) => commit.sha))
  list('will land', summary.candidates.filter((commit) => !excluded.has(commit.sha)))
  list('skipped as patch-id duplicate', summary.duplicates)
  list('skipped as content-free merge', summary.skipped_merges)
  const label = summary.pushed ? 'landed' : 'applied, unpublished'
  out.push(summary.landed.length ? `  ${label}:` : `  ${label}: none`)
  for (const commit of summary.landed) out.push(`    ${commit.sha} ${commit.subject} (source ${commit.source_sha})`)
  if (summary.merge_commit) out.push(`  merge commit: ${summary.merge_commit}`)
  if (summary.conflict) {
    out.push(`  conflicted: ${summary.conflict.commit.sha.slice(0, 12)} ${summary.conflict.commit.subject}`, ...summary.conflict.paths.map((path) => `    ${path}`))
    if (summary.conflict.same_subject_upstream.length) {
      out.push('  likely already landed and reworked upstream (same subject on conflicted paths; inspect before retrying):')
      for (const upstream of summary.conflict.same_subject_upstream) out.push(`    ${upstream.sha.slice(0, 12)} ${upstream.subject}`)
    }
  }
  if (summary.checks.length) out.push('  checks passed:', ...summary.checks.map((check) => `    ${check}`))
  if (summary.validation_receipt) out.push(`  checked candidate and input receipt: ${summary.validation_receipt}`)
  out.push(`  pushed: ${summary.pushed ? 'yes' : 'no'}`)
  if (summary.remote_after_push) out.push(`  origin/main after push: ${summary.remote_after_push}`)
  if (summary.stopped) out.push(`  stopped: ${summary.stopped}`)
  if (summary.source_sync) out.push(`  primary checkout sync: ${summary.source_sync}`)
  out.push(`  checkout now: HEAD=${sourceAfter}; dirty entries=${dirtyAfter}`)
  if (summary.dry_run && summary.candidates.length) out.push('  run without dry_run=true to land.')
  return out.join('\n')
}

interface Args { commits: string[]; dryRun: boolean; merge: boolean; checks: string[]; path?: string }

function parseArgs(raw: Record<string, unknown>): Args {
  const known = new Set(['commit', 'dry_run', 'merge', 'check', 'path', 'timeout'])
  const unknown = Object.keys(raw).filter((key) => !known.has(key))
  if (unknown.length) throw new Error(`land takes commit, dry_run, merge, check, path and timeout; not ${unknown.join(', ')}`)
  const text = (key: string) => (raw[key] === undefined ? undefined : String(raw[key]))
  // a merge lands the whole source HEAD, so it cannot honor a commit selection
  if (text('merge') === 'true' && text('commit')) throw new Error('land takes merge=true or commit=, not both')
  if (text('timeout')) {
    const seconds = Number(text('timeout'))
    if (!Number.isInteger(seconds) || seconds <= 0) throw new Error(`timeout must be whole seconds, not ${text('timeout')}`)
    remoteTimeoutMs = seconds * 1000
  }
  return {
    commits: text('commit')?.split(',').map((id) => id.trim()).filter(Boolean) ?? [],
    dryRun: text('dry_run') === 'true',
    merge: text('merge') === 'true',
    checks: text('check') ? [text('check')!] : [],
    path: text('path'),
  }
}

export default defineScript({
  description: "Publish this checkout's commits onto the latest main",
  arguments: {
    type: 'object',
    additionalProperties: false,
    properties: {
      commit: { type: 'string', description: 'comma-separated commits to land; default all' },
      dry_run: { type: 'string', enum: ['true', 'false'] },
      merge: { type: 'string', enum: ['true', 'false'] },
      check: { type: 'string', description: 'a shell check run in the clone before pushing' },
      path: { type: 'string' },
      timeout: { type: 'string', description: 'seconds a fetch or push may take; default 120' },
    },
  },
  limits: { timeout: '1h' },
  async run(ctx, script) {
    const args = parseArgs(script.args)
    const source = openSource(args.path ?? process.cwd())
    const snapshot = head(source.root)
    const clone = createClone(cloneParent(ctx.stateDir), source, snapshot, !args.dryRun)
    let summary: Summary
    try {
      summary = land(clone, source, snapshot, args, ctx.stateDir)
      await syncSource(source, clone, summary)
    } finally {
      rmSync(clone, { recursive: true, force: true })
    }
    const dirty = must(source.root, ['--no-optional-locks', 'status', '--porcelain=v1', '-z']).split('\0').filter(Boolean).length
    const text = render(summary, head(source.root), dirty)
    if (summary.stopped || summary.conflict) throw new Error(text)
    return text
  },
})
