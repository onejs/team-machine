#!/usr/bin/env bun
import { spawn, spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import {
  closeSync, existsSync, linkSync, lstatSync, mkdirSync, mkdtempSync,
  openSync, readFileSync, readlinkSync, readdirSync, renameSync, rmdirSync, rmSync, statSync,
  symlinkSync, writeFileSync,
} from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { basename, dirname, join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { originFetch } from './fetch'

type Env = NodeJS.ProcessEnv
type Json = Record<string, any>
type Outcome = { code: number; stdout: Buffer; stderr: Buffer }
type Target = [repo: string, want: string, hold: string]
type Salvage = { branch: string; tip: string; repeat: number }

const home = homedir()
const stateDir = join(home, '.team-machine/realign-state')
const asideDir = join(home, '.team-machine/realign-aside')
const environment: Env = {
  ...process.env,
  GIT_TERMINAL_PROMPT: '0',
  PATH: `${home}/.bun/bin:${home}/.local/bin:/opt/homebrew/bin:${process.env.PATH ?? ''}`,
}
delete environment.GIT_SSH_COMMAND
const operationMarkers = ['rebase-merge', 'rebase-apply', 'MERGE_HEAD', 'CHERRY_PICK_HEAD']
const zeroOid = '0'.repeat(40)
const salvageAfter = Number(environment.FLEET_SYNC_SALVAGE_AFTER || 600)
// a salvage push the remote refuses (oversized pack) fails the same way on every pass.
const salvageRetryAfter = 3600
const maxFileSize = Number(environment.FLEET_SYNC_SALVAGE_MAX_FILE_BYTES || 52_428_800)
const oidPattern = /^[0-9a-f]{40}$/
const protectedName = /^(?:\.env(?:\..*)?|.*(?:key|\.(?:pem|p8|p12|pfx|jks|keystore|mobileprovision))|id_(?:rsa|ed25519).*|credentials\.json)$/
const decoder = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true })
const epoch = () => Math.floor(Date.now() / 1000)
const stamp = () => new Date().toISOString().slice(0, 19).replaceAll(/[:-]/g, '').replace('T', '-')
const text = (data: Buffer) => decoder.decode(data).replace(/\n+$/, '')
const lines = (data: string) => data ? data.split('\n') : []
const nul = (data: Buffer) => decoder.decode(data).split('\0').filter(Boolean)
const lineError = (data: string, limit = 160) => data.replace(/[ \n]+/g, ' ').trim().slice(0, limit)
const digest = (data: Buffer) => createHash('sha256').update(data).digest('hex')
const rawPaths = (paths: string[]) => paths.length ? Buffer.from(paths.join('\0') + '\0') : Buffer.alloc(0)
const remove = (path: string) => rmSync(path, { force: true })
const temp = (prefix = join(tmpdir(), 'fleet-sync.')) => mkdtempSync(prefix)
const oid = (value: unknown): value is string => typeof value === 'string' && oidPattern.test(value)
const errorMessage = (error: unknown) => error instanceof Error ? error.message : String(error)

function requireOk(ok: unknown, reason: string): asserts ok {
  if (!ok) throw new Error(reason)
}

function entry(path: string) {
  try {
    return lstatSync(path, { bigint: true })
  } catch (error) {
    if (['ENOENT', 'ENOTDIR'].includes((error as NodeJS.ErrnoException).code ?? '')) return undefined
    throw error
  }
}

function processRun(command: string[], cwd: string | undefined, env: Env, input?: string | Buffer, timeout?: number): Outcome {
  const result = spawnSync(command[0], command.slice(1), { cwd, env, input, timeout, maxBuffer: Infinity, killSignal: 'SIGTERM' })
  if (result.error) {
    const code = (result.error as NodeJS.ErrnoException).code
    return { code: code === 'ETIMEDOUT' ? 124 : 127, stdout: result.stdout ?? Buffer.alloc(0),
      stderr: result.stderr?.length ? result.stderr : Buffer.from(result.error.message) }
  }
  return { code: result.status ?? 1, stdout: result.stdout, stderr: result.stderr }
}

const host = text(processRun(['hostname', '-s'], undefined, environment).stdout)

function commandText(result: Outcome) {
  return (result.stderr.length ? result.stderr : result.stdout).toString().trimEnd()
}

function data(result: Outcome): Buffer {
  requireOk(result.code === 0, commandText(result) || `command exited ${result.code}`)
  return result.stdout
}

function policy(name: string, repo: string): Json[] {
  const value = JSON.parse(environment[name] || '[]')
  requireOk(Array.isArray(value), 'expected an array')
  return value.filter(spec => spec?.repo === repo)
}

function* batches(paths: string[], limit = 32768) {
  let batch: string[] = []
  let size = 0
  for (const path of paths) {
    batch.push(path)
    size += Buffer.byteLength(path) + 1
    if (size >= limit) {
      yield batch
      batch = []
      size = 0
    }
  }
  if (batch.length) yield batch
}

function sameFile(a: string, b: string) {
  return readFileSync(a).equals(readFileSync(b))
}

function copyIndex(source: string, destination: string) {
  data(processRun(['cp', '-p', source, destination], undefined, environment))
}

function lockIdentity(path: string) {
  const st = entry(path)
  return st ? `${st.ino} ${st.mtimeNs / 1_000_000_000n} ${st.size}` : ''
}

function parentsOf(path: string) {
  const parts = path.split('/')
  parts.pop()
  const parents = []
  for (let i = 1; i <= parts.length; i++) parents.push(parts.slice(0, i).join('/'))
  return parents
}

class Checkout {
  readonly env: Env = { ...environment }
  readonly root: string
  readonly up: string
  salvage?: Salvage
  private dispositionHead?: string
  private readonly archives = new Set<string>()
  private readonly patchIds = new Map<string, string>()
  private readonly ahead = new Map<string, string[]>()

  constructor(readonly repo: string, readonly want: string, readonly hold: string, root = join(home, repo)) {
    this.root = root
    this.up = `origin/${want}`
  }

  file(path: string) { return join(this.root, path) }
  git(args: string[], options: { env?: Env; input?: string | Buffer; timeout?: number } = {}) {
    return processRun(['git', ...args], this.root, { ...this.env, ...options.env }, options.input, options.timeout)
  }
  fetch(refspec: string, timeout?: number, scope?: Parameters<typeof originFetch>[2]) {
    return this.git(originFetch(refspec, (...args) => this.probe(...args), scope), { timeout })
  }
  gitText(...args: string[]) { return text(data(this.git(args))) }
  probe(...args: string[]) {
    const result = this.git(args)
    return result.code ? '' : text(result.stdout)
  }
  paths(...args: string[]) { return nul(data(this.git(args))) }
  indexGit(index: string, args: string[], input?: string | Buffer) {
    return this.git(args, { env: { GIT_INDEX_FILE: index }, input })
  }
  ancestor(a: string, b: string) { return this.git(['merge-base', '--is-ancestor', a, b]).code === 0 }
  get branch() { return this.probe('branch', '--show-current') }
  get head() { return this.gitText('rev-parse', 'HEAD') }
  get gd() { return this.gitText('rev-parse', '--absolute-git-dir') }
  get index() { return join(this.gd, 'index') }
  get blocked() { return join(stateDir, this.repo + '.blocked-since') }
  get salvageFailed() { return join(stateDir, this.repo + '.salvage-failed-at') }
  operation(gd = this.gd) { return operationMarkers.find(name => existsSync(join(gd, name))) }

  setSsh() {
    delete this.env.GIT_SSH_COMMAND
    const result = processRun(['tm', '_git-ssh-command', 'fleet-sync'], this.root, this.env)
    requireOk(!result.code, 'tm cannot build the ssh command')
    this.env.GIT_SSH_COMMAND = text(result.stdout)
  }

  hook(name: string, values: Env = {}) {
    const script = environment[`FLEET_SYNC_${name}_HOOK`]
    if (script) processRun(['bash', '-c', script], this.root, { ...this.env, ...values })
  }

  status() { return this.gitText('status', '--porcelain') }

  counts(range = `${this.up}...HEAD`) {
    return this.gitText('rev-list', '--left-right', '--count', range).trim().split(/\s+/)
  }

  owners() {
    return [...new Set(this.probe('log', `${this.up}..HEAD`, '--format=%(trailers:key=Team-Machine-Session,valueonly)')
      .match(/[a-z][a-z]?\d{3,6}/g) ?? [])].sort().join(',')
  }

  age() {
    const oldest = lines(this.probe('log', '--first-parent', '--reverse', '--format=%ct', `HEAD..${this.up}`))[0]
    return oldest ? Math.trunc((epoch() - Number(oldest)) / 60) : 0
  }

  remoteTip(ref: string, required = false) {
    return this.git(['ls-remote', ...(required ? ['--exit-code'] : []), 'origin', ref])
  }

  async pushSalvage(branch: string, tip: string) {
    let pushed = this.git(['push', '-q', 'origin', `${tip}:refs/heads/${branch}`])
    if (pushed.code) {
      await sleep(2000)
      pushed = this.git(['push', '-q', 'origin', `${tip}:refs/heads/${branch}`])
    }
    requireOk(!pushed.code, `salvage push failed${commandText(pushed) ? ': ' + lineError(commandText(pushed)) : ''}`)
    let verified = this.remoteTip(`refs/heads/${branch}`)
    if (verified.code) {
      await sleep(2000)
      verified = this.remoteTip(`refs/heads/${branch}`)
    }
    requireOk(!verified.code, `salvage verify failed${commandText(verified) ? ': ' + lineError(commandText(verified)) : ''}`)
    requireOk(text(verified.stdout).split('\t')[0] === tip, 'salvage verify failed: tip mismatch')
  }

  commitTree(tree: string, parents: string[], message: string) {
    return this.gitText('commit-tree', tree, ...parents.flatMap(parent => ['-p', parent]), '-m', message)
  }

  snapshot(index: string, message: string, base = 'HEAD') {
    const scratch = temp()
    const privateIndex = join(scratch, 'index')
    try {
      copyIndex(index, privateIndex)
      const staged = text(data(this.indexGit(privateIndex, ['write-tree'])))
      const listed = nul(data(this.indexGit(index, ['ls-files', '-o', '--exclude-standard', '-z'])))
      // a directory its own tool tagged as a cache (https://bford.info/cachedir, cargo's target) is rebuilt, never preserved.
      const caches = listed.filter(path => {
        if (basename(path) !== 'CACHEDIR.TAG' || !path.includes('/')) return false
        try { return readFileSync(this.file(path)).subarray(0, 43).toString('latin1') === 'Signature: 8a477f597d28d172789f06886806bc55' } catch { return false }
      }).map(path => dirname(path) + '/')
      const untracked = listed.filter(path => {
        const st = entry(this.file(path))
        if (!st || protectedName.test(basename(path)) || caches.some(cache => path.startsWith(cache))) return false
        // git add aborts on an unborn nested git repository ("does not have a commit checked out")
        if (st.isDirectory()) {
          return Boolean(entry(join(this.file(path), '.git'))) &&
            processRun(['git', 'rev-parse', '--verify', '--quiet', 'HEAD^{commit}'], this.file(path), this.env).code === 0
        }
        return st.isSymbolicLink() || st.size < maxFileSize
      })
      data(this.indexGit(privateIndex, ['add', '-u']))
      const add = (names: string[]) => this.indexGit(privateIndex, ['--literal-pathspecs', 'add', '-A', '--pathspec-from-file=-', '--pathspec-file-nul'], rawPaths(names))
      if (untracked.length && add(untracked).code) {
        const remaining = untracked.filter(path => entry(this.file(path)))
        if (remaining.length) data(add(remaining))
      }
      const tree = text(data(this.indexGit(privateIndex, ['write-tree'])))
      const parents = [base]
      if (staged !== tree && staged !== this.gitText('rev-parse', `${base}^{tree}`)) parents.push(this.commitTree(staged, [base], 'staged index'))
      return this.commitTree(tree, parents, message)
    } finally {
      rmSync(scratch, { recursive: true, force: true })
    }
  }

  equalSnapshot(a: string, b: string) {
    return this.gitText('rev-parse', `${a}^{tree}`) === this.gitText('rev-parse', `${b}^{tree}`) &&
      this.probe('rev-parse', '-q', '--verify', `${a}^2^{tree}`) === this.probe('rev-parse', '-q', '--verify', `${b}^2^{tree}`)
  }

  // new arrivals at the original path always win. the archive remains durable.
  restoreAside(archive: string) {
    for (const path of nul(readFileSync(join(archive, 'paths')))) {
      const original = this.file(path)
      const saved = join(archive, 'files', path)
      if (!entry(saved) || entry(original)) continue
      try {
        mkdirSync(dirname(original), { recursive: true })
        const scratch = temp(join(dirname(original), '.fleet-restore-'))
        try {
          const restored = join(scratch, 'source')
          if (entry(saved)?.isSymbolicLink()) symlinkSync(readlinkSync(saved), restored)
          else copyIndex(saved, restored)
          linkSync(restored, original)
        } finally {
          rmSync(scratch, { recursive: true, force: true })
        }
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== 'EEXIST') {
          console.log(`untracked restore refused; archive retained: ${lineError(saved)}: ${lineError(errorMessage(error))}`)
        }
      }
    }
  }

  asideIncoming(up: string, ignore: boolean) {
    const incoming = this.paths('ls-tree', '-r', '--name-only', '-z', up).filter(path => {
      const st = entry(this.file(path))
      return st && !st.isDirectory()
    })
    const candidates: string[] = []
    for (const batch of batches(incoming)) {
      const names = new Set(batch)
      candidates.push(...this.paths('--literal-pathspecs', 'ls-files', '-o', ...(ignore ? ['-i'] : []),
        '--exclude-standard', '-z', '--', ...batch).filter(path => names.has(path)))
    }
    if (!candidates.length) return ''
    mkdirSync(asideDir, { recursive: true })
    const archive = temp(join(asideDir, `${host}:${this.repo}-${stamp().slice(0, -2)}.`))
    writeFileSync(join(archive, 'paths'), rawPaths(candidates))
    const equal = (path: string, copy: string) => {
      const blob = this.git(['show', `${up}:${path}`])
      try { return !blob.code && readFileSync(copy).equals(blob.stdout) } catch { return false }
    }
    try {
      for (const path of candidates) {
        const original = this.file(path)
        if (!ignore && !equal(path, original)) continue
        const saved = join(archive, 'files', path)
        mkdirSync(dirname(saved), { recursive: true })
        renameSync(original, saved)
        if (!ignore) requireOk(equal(path, saved), 'untracked preservation refused')
      }
    } catch (error) {
      if (!ignore) this.restoreAside(archive)
      throw error
    }
    return archive
  }

  oldest(up: string, want: string) {
    const dates = lines(this.probe('log', '--no-merges', '--format=%at', `${up}..${want}`)).map(Number)
    return dates.length ? Math.min(...dates) : 0
  }

  patch(commit: string): string {
    if (this.patchIds.has(commit)) return this.patchIds.get(commit)!
    const file = join(stateDir, 'patch-ids', commit)
    if (existsSync(file)) return text(readFileSync(file))
    const diff = this.git(['diff-tree', '-p', commit])
    const patch = diff.code ? '' : text(this.git(['patch-id', '--stable'], { input: diff.stdout }).stdout).split(/\s+/)[0]
    if (patch) {
      mkdirSync(dirname(file), { recursive: true })
      writeFileSync(file, patch + '\n')
    }
    this.patchIds.set(commit, patch)
    return patch
  }

  aheadCommits(up: string, want: string) {
    const upOid = this.gitText('rev-parse', '--verify', `${up}^{commit}`)
    const wantOid = this.gitText('rev-parse', '--verify', `${want}^{commit}`)
    const key = `${upOid}-${wantOid}`
    const cached = this.ahead.get(key)
    if (cached) return cached
    const result = this.uncachedAhead(upOid, wantOid)
    this.ahead.set(key, result)
    return result
  }

  private uncachedAhead(up: string, want: string) {
    const commits = lines(this.gitText('rev-list', '--no-merges', `${up}..${want}`))
    if (!commits.length) return []
    const pool = new Set<string>()
    for (const merge of lines(this.probe('rev-list', '--merges', `${up}..${want}`))) {
      const parents = this.gitText('show', '-s', '--format=%P', merge).split(' ')
      for (const parent of parents.slice(1)) {
        const path = `${parents[0]}..${parent}`
        const missing = new Set(lines(this.probe('rev-list', '--no-merges', path, '--not', up)))
        for (const commit of lines(this.probe('rev-list', '--no-merges', path))) {
          if (!missing.has(commit)) pool.add(this.patch(commit))
        }
      }
    }
    const oldest = this.oldest(up, want)
    const replayed = new Set<string>()
    if (oldest) {
      const args = ['--no-merges', '-n', '3000', `--since=@${oldest - 86_400}`]
      const diff = this.git(['log', '-p', ...args, up])
      if (!diff.code) {
        for (const line of lines(text(this.git(['patch-id', '--stable'], { input: diff.stdout }).stdout))) pool.add(line.split(' ')[0])
      }
      for (const line of lines(this.probe('log', ...args, '--format=%(trailers:key=Original-Commit,valueonly,separator=%x0A)', up))) {
        const commit = line.trim().split(/\s+/)[0]
        if (commit.length === 40) replayed.add(commit)
      }
    }
    return commits.filter(commit => {
      if (replayed.has(commit)) return false
      const patch = this.patch(commit)
      return !patch || patch === zeroOid || !pool.has(patch)
    })
  }

  aheadHasEmpty(up: string, want: string) {
    return lines(this.probe('rev-list', '--no-merges', `${up}..${want}`)).some(commit => ['', zeroOid].includes(this.patch(commit)))
  }

  aheadUnlanded(up: string, want: string) {
    const commits = this.aheadCommits(up, want)
    if (!commits.length) return 0
    const subjects = new Set(lines(this.probe('log', '--no-merges', '-n', '3000', `--since=@${this.oldest(up, want) - 86_400}`, '--format=%s', up)))
    return commits.filter(commit => {
      const subject = this.probe('log', '-1', '--format=%s', commit)
      return [...subject].length < 16 || !subjects.has(subject)
    }).length
  }

  queued() {
    const fetched = this.fetch('+refs/land-queue/tickets/*:refs/fleet-sync/land-queue/*', 120_000, {
      tracking: `refs/remotes/${this.up}`, visible: ['refs/fleet-sync/land-queue/'], prune: true,
    })
    if (fetched.code) return false
    const commits = lines(this.probe('rev-list', `${this.up}..${this.want}`))
    for (const ref of lines(this.probe('for-each-ref', '--format=%(refname)', 'refs/fleet-sync/land-queue/'))) {
      let payload: Json
      try { payload = JSON.parse(this.gitText('show', `${ref}:land-ticket.json`)) } catch { continue }
      if (payload?.schema !== 'land-ticket@2' || !oid(payload.source) || this.probe('rev-parse', `${ref}^1`) !== payload.source) continue
      if (commits.some(commit => this.ancestor(commit, payload.source))) return true
    }
    return false
  }

  private rangeGuard(head: string, target: string, index: string) {
    const fail = 'range untracked or ignored collision'
    const incoming = this.paths('ls-tree', '-r', '--name-only', '-z', target)
    const tracked = new Set(nul(data(this.indexGit(index, ['ls-files', '--cached', '-z']))))
    for (const path of incoming) {
      for (const parent of [...parentsOf(path), path]) {
        const st = entry(this.file(parent))
        if (!st) continue
        if (!st.isDirectory()) requireOk(tracked.has(parent), fail)
        else if (parent === path) requireOk(!this.paths('--literal-pathspecs', 'ls-files', '--others', '-z', '--', path).length, fail)
      }
    }
    const carry = this.indexGit(index, ['read-tree', '-n', '-m', '-u', head, target])
    requireOk(!carry.code, `range dirty carry conflict: ${lineError(commandText(carry))}`)
  }

  private transaction(command: string, reason: string, prepareSeconds: number) {
    const child = spawn('git', ['update-ref', '--stdin', '-m', reason], { cwd: this.root, env: this.env, stdio: 'pipe' })
    let out = ''
    let err = ''
    let ready: () => void
    const prepared = new Promise<void>(resolve => { ready = resolve })
    const exited = new Promise<number>(resolve => {
      child.once('error', error => { err += errorMessage(error); resolve(1) })
      child.once('close', code => resolve(code ?? 1))
    })
    child.stdout.setEncoding('utf8').on('data', chunk => {
      out += chunk
      if (out.includes('prepare: ok\n')) ready()
    })
    child.stderr.setEncoding('utf8').on('data', chunk => { err += chunk })
    child.stdin.on('error', error => { err += errorMessage(error) })
    child.stdin.write('start\n' + command + 'prepare\n')
    return {
      prepare: async () => {
        let timer: ReturnType<typeof setTimeout> | undefined
        try {
          const deadline = new Promise<string>(resolve => {
            timer = setTimeout(() => resolve(`prepare still running after ${prepareSeconds}s`), prepareSeconds * 1000)
          })
          const failure = await Promise.race([prepared.then(() => ''), exited.then(() => lineError(err, 400) || 'prepare failed'), deadline])
          requireOk(!failure, failure)
        } finally {
          clearTimeout(timer)
        }
      },
      finish: async (commit: boolean) => {
        if (!child.stdin.destroyed && !child.stdin.writableEnded) child.stdin.end(commit ? 'commit\n' : 'abort\n')
        const code = await exited
        if (commit) requireOk(!code && out.includes('commit: ok\n'), lineError(err, 400) || 'commit failed')
      },
    }
  }

  private revertedPaths(head: string, up: string) {
    return this.paths('diff-files', '--name-only', '-z', '--diff-filter=M').filter(path => {
      if (path.includes('\n') || this.git(['cat-file', '-e', `${up}:${path}`]).code) return false
      const blob = this.probe('hash-object', '--', path)
      return blob && lines(this.probe('--literal-pathspecs', 'rev-list', '--first-parent', '-n', '64', head, '--', path))
        .some(commit => this.probe('rev-parse', `${commit}:${path}`) === blob)
    })
  }

  private mergedTree(up: string, dirt: string, head = 'HEAD') {
    return this.git(['merge-tree', '--write-tree', '--name-only', '-z', `--merge-base=${head}`, up, dirt])
  }

  private salvageFingerprint(head: string, dirt: string) {
    let input = ''
    const stage = this.probe('rev-parse', '-q', '--verify', dirt + '^2')
    for (const target of stage ? [dirt, stage] : [dirt]) {
      const records = this.paths('diff-tree', '-r', '--no-renames', '-z', '--raw', head, target)
      for (let i = 0; i < records.length; i += 2) {
        const path = records[i + 1]
        if (/(^|\/)(bun\.lock|[^/]*\.txt|[^/]*\.profraw)$|(^|\/)(\.build|evidence|tm-mail)\//.test(path)) continue
        const fields = records[i].split(' ')
        input += `${fields[1]} ${fields[3]} ${path}\n`
      }
    }
    return text(data(this.git(['hash-object', '--stdin'], { input })))
  }

  private async savepoint(up: string, gd: string, head: string, why: string, attempt: number) {
    let branch = `tm/salvage-${host}-${this.repo}-${stamp().slice(0, -2)}${attempt === 1 ? '' : '-retry' + attempt}`
    const dirt = this.snapshot(join(gd, 'index'), `chore(salvage): preserve ${host} ~/${this.repo} primary before realign

Local commits and uncommitted work that ${why}. fleet-sync preserved them here
byte-exact before guarded advancement; the owner lands what is still wanted.

Validation: none (preservation only)`)
    const fingerprint = this.salvageFingerprint(head, dirt)
    let tip = dirt
    let repeat = 0
    const receipt = join(gd, 'fleet-sync-last-salvage')
    if (this.gitText('rev-list', '--count', `${up}..${head}`) === '0' && existsSync(receipt)) {
      const [previous, oldBranch, oldTip, count] = readFileSync(receipt, 'utf8').trim().split(/\s+/)
      if (previous === fingerprint && oldBranch?.startsWith('tm/salvage-') && oid(oldTip)) {
        const remote = this.remoteTip(`refs/heads/${oldBranch}`)
        if (!remote.code && text(remote.stdout).split('\t')[0] === oldTip) {
          branch = oldBranch
          tip = oldTip
          repeat = Number(count || 0) + 1
        }
      }
    }
    if (!repeat) await this.pushSalvage(branch, tip)
    writeFileSync(receipt, `${fingerprint} ${branch} ${tip} ${repeat}\n`)
    this.salvage = { branch, tip, repeat }
    return dirt
  }

  private keptTree(gd: string, head: string, up: string, dirt: string, scratch: string, attempt: number) {
    const reverted = this.revertedPaths(head, up)
    const index = join(scratch, 'keep')
    data(this.indexGit(index, ['read-tree', dirt]))
    const conflicts = this.mergedTree(up, dirt, head)
    requireOk(conflicts.stdout.length > 0, `salvage merge-tree failed: ${lineError(commandText(conflicts))}`)
    const conflicting = text(conflicts.stdout).split('\0\0')[0].split('\0').slice(1).filter(Boolean)
    for (const path of new Set([...conflicting, ...reverted])) {
      const headEntry = this.probe('--literal-pathspecs', 'ls-tree', head, '--', path)
      const args = ['update-index']
      if (headEntry) {
        const [mode, , oid] = headEntry.split(/\s+/, 3)
        args.push('--add', '--cacheinfo', `${mode},${oid},${path}`)
      } else {
        args.push('--force-remove', '--', path)
      }
      data(this.indexGit(index, args))
    }
    const kept = this.commitTree(text(data(this.indexGit(index, ['write-tree']))), [head], 'kept')
    const merged = this.mergedTree(up, kept, head)
    const target = text(merged.stdout).split('\0')[0]
    requireOk(oid(target) && this.git(['cat-file', '-e', target + '^{tree}']).code === 0, 'salvage merge-tree failed')
    this.hook('SALVAGE_RECHECK', { salvage_attempt: String(attempt) })
    const recheck = this.snapshot(join(gd, 'index'), 'recheck')
    requireOk(this.equalSnapshot(recheck, dirt), 'salvage concurrent edit: tree changed')
    return { target, reverted }
  }

  // the index must be ready when Git's reference-transaction hook runs.
  // hold both the real index lock and the prepared refs across the tree move.
  private async advance(up: string, expectedHead?: string, verifyRef?: string, why?: string, attempt = 1) {
    const gd = this.gd
    const head = this.head
    const index = join(gd, 'index')
    const ilock = index + '.lock'
    const scratch = temp(join(gd, 'fleet-salvage.'))
    const original = join(scratch, 'original')
    const next = join(scratch, 'next')
    const work = join(scratch, 'work')
    let lock: number | undefined
    let swapped = false
    let committed = false
    let tx: ReturnType<Checkout['transaction']> | undefined
    const retryEnv = { salvage_attempt: String(attempt), head, up, gd, ilock, repo: this.repo }
    try {
      let upName = ''
      if (expectedHead) {
        upName = this.gitText('rev-parse', '--symbolic-full-name', verifyRef!)
        requireOk(head === expectedHead && this.probe('rev-parse', upName) === up &&
          this.probe('symbolic-ref', '-q', 'HEAD') === 'refs/heads/main', 'range identity changed')
        copyIndex(index, work)
        this.rangeGuard(head, up, work)
      }
      let dirt: string | undefined
      let target = up
      let reverted: string[] = []
      if (why !== undefined) {
        dirt = await this.savepoint(up, gd, head, why, attempt)
        if (expectedHead) requireOk(this.head === expectedHead && this.probe('rev-parse', upName) === up, 'range identity changed after savepoint')
        ;({ target, reverted } = this.keptTree(gd, head, up, dirt, scratch, attempt))
      }
      const newOid = this.gitText('rev-parse', up)
      try {
        lock = openSync(ilock, 'wx')
      } catch (error) {
        throw new Error(`salvage advance failed (index lock): ${entry(ilock) ? 'index.lock exists' : lineError(errorMessage(error))}`)
      }
      copyIndex(index, original)
      if (expectedHead) copyIndex(original, next)
      const read = this.indexGit(next, ['read-tree', ...(expectedHead ? ['-m', head] : []), newOid])
      requireOk(!read.code, `salvage advance failed (index): ${lineError(commandText(read)) || 'index swap failed'}`)
      renameSync(next, index)
      swapped = true
      this.hook('SALVAGE_RACE', retryEnv)
      const checks = expectedHead ? `option no-deref\nupdate refs/heads/main ${newOid} ${head}\noption no-deref\nverify ${upName} ${up}\n` :
        `update refs/heads/main ${newOid} ${head}\n`
      tx = this.transaction(checks, `fleet-sync salvage ${dirt ? this.salvage!.branch : ''}`, 120)
      try { await tx.prepare() } catch (error) {
        throw new Error(`salvage advance failed (update-ref): ${errorMessage(error)}`)
      }
      this.hook('SALVAGE_TRANSITION', retryEnv)
      if (dirt) {
        let recheck: string
        try { recheck = this.snapshot(original, 'recheck') } catch { throw new Error('range dirt unreadable') }
        requireOk(this.equalSnapshot(recheck, dirt), 'range concurrent dirt changed')
      }
      if (expectedHead) {
        requireOk(this.probe('symbolic-ref', '-q', 'HEAD') === 'refs/heads/main', 'range checkout identity changed')
        try { this.rangeGuard(head, up, original) } catch { throw new Error('range dirt carry refused') }
      }
      try {
        copyIndex(original, work)
        if (expectedHead) {
          const checkoutDir = join(scratch, 'checkout')
          const common = this.gitText('rev-parse', '--path-format=absolute', '--git-common-dir')
          mkdirSync(checkoutDir)
          writeFileSync(join(checkoutDir, 'HEAD'), head + '\n')
          writeFileSync(join(checkoutDir, 'commondir'), common + '\n')
          data(this.git(['-c', 'core.hooksPath=/dev/null', 'checkout', '--detach', '--no-overwrite-ignore', up], {
            env: { GIT_DIR: checkoutDir, GIT_COMMON_DIR: common, GIT_WORK_TREE: this.root, GIT_INDEX_FILE: work },
          }))
        } else {
          data(this.indexGit(work, ['read-tree', '--reset', '-u', target]))
        }
        const moved = this.paths('diff-tree', '-r', '-z', '--no-renames', '--diff-filter=d', '--no-commit-id', '--name-only', head, expectedHead ? up : target)
        data(this.indexGit(work, ['checkout-index', '-f', '-z', '--stdin'], rawPaths([...moved, ...reverted])))
      } catch (error) {
        throw new Error(`salvage advance failed (read-tree reset): ${lineError(errorMessage(error))}`)
      }
      try { await tx.finish(true) } catch (error) {
        throw new Error(`salvage advance failed (update-ref): ${errorMessage(error)}`)
      }
      committed = true
    } finally {
      await tx?.finish(false)
      if (swapped && !committed) renameSync(original, index)
      if (lock !== undefined) {
        closeSync(lock)
        remove(ilock)
      }
      rmSync(scratch, { recursive: true, force: true })
    }
  }

  // dirt nobody has touched for idle_hours leaves the checkout once the remote holds its exact bytes.
  async clearStale({ idle_hours, keep }: { idle_hours: number; keep: string[] }) {
    const cutoff = Date.now() - idle_hours * 3_600_000
    // a path staged and then edited again holds two versions, so it stays, as unmerged paths do.
    const idle = this.paths('status', '--porcelain', '-z', '--no-renames', '--untracked-files=all')
      .filter(record => /^( |\?|. )/.test(record)).map(record => record.slice(3)).filter(path => {
        const st = lstatSync(this.file(path), { throwIfNoEntry: false })
        return st && !st.isDirectory() && st.mtimeMs < cutoff && (st.isSymbolicLink() || st.size < maxFileSize) &&
          !protectedName.test(basename(path)) && !keep.some(prefix => path.startsWith(prefix))
      })
    const entries = (tree: string, names: string[]) => new Map([...batches(names)].flatMap(batch =>
      this.paths('--literal-pathspecs', 'ls-tree', '-r', '-z', tree, '--', ...batch)).map(line => [line.slice(line.indexOf('\t') + 1), line]))
    // only the idle paths are uploaded; other dirt never leaves this machine.
    const preserve = (message: string) => {
      const scratch = temp()
      try {
        const index = join(scratch, 'index')
        data(this.indexGit(index, ['read-tree', 'HEAD']))
        const present = idle.filter(path => entry(this.file(path)))
        // an empty pathspec file would add everything.
        if (present.length) data(this.indexGit(index, ['--literal-pathspecs', 'add', '-A', '--pathspec-from-file=-', '--pathspec-file-nul'], rawPaths(present)))
        return this.commitTree(text(data(this.indexGit(index, ['write-tree']))), ['HEAD'], message)
      } finally {
        rmSync(scratch, { recursive: true, force: true })
      }
    }
    if (!idle.length) return ''
    const dirt = preserve(`chore(salvage): preserve ${host} ~/${this.repo} stale dirt

Files untouched for ${idle_hours} hours, cleared from the primary once this was on origin.

Validation: none (preservation only)`)
    const saved = entries(dirt, idle)
    const branch = `tm/salvage-${host}-${this.repo}-${stamp()}-stale`
    await this.pushSalvage(branch, dirt)
    const now = entries(preserve('recheck'), [...saved.keys()])
    const clear = [...saved.keys()].filter(path => now.get(path) === saved.get(path))
    const committed = entries('HEAD', clear)
    for (const batch of batches(clear.filter(path => committed.has(path)))) {
      data(this.git(['--literal-pathspecs', 'checkout', '-q', 'HEAD', '--', ...batch]))
    }
    const added = clear.filter(path => !committed.has(path))
    for (const batch of batches(added)) data(this.git(['--literal-pathspecs', 'rm', '-q', '--cached', '--ignore-unmatch', '--', ...batch]))
    for (const path of added) remove(this.file(path))
    for (const parent of [...new Set(added.flatMap(parentsOf))].sort((a, b) => b.length - a.length)) {
      try { rmdirSync(this.file(parent)) } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== 'ENOTEMPTY') throw error
      }
    }
    return `; cleared ${clear.length} stale files (salvaged ${branch} ${dirt})`
  }

  async advanceInPlace(target: string, head: string) {
    const sha = this.gitText('rev-parse', target)
    const pin = `refs/fleet-sync/pins/${sha}`
    data(this.git(['update-ref', pin, sha]))
    try {
      await this.advance(sha, head, pin)
    } finally {
      this.git(['update-ref', '-d', pin, sha])
    }
  }

  async mergeAndAdvance(target: string, head: string) {
    requireOk(this.head === head, 'range identity changed: a co-tenant committed since the pass read HEAD')
    const tree = this.gitText('merge-tree', '--write-tree', head, target)
    const tip = this.gitText('-c', 'commit.gpgsign=false', 'commit-tree', tree, '-p', head, '-p', target, '-m', `Merge remote-tracking branch '${target}'`)
    const ref = `refs/fleet-sync/merges/${tip}`
    data(this.git(['update-ref', ref, tip, zeroOid]))
    try {
      requireOk(this.head === head, 'range identity changed: a co-tenant committed during merge preparation')
      await this.advanceInPlace(ref, head)
    } finally {
      this.git(['update-ref', '-d', ref, tip])
    }
  }

  async salvageAndAdvance(up: string, why: string, exact?: { head: string; ref: string }) {
    for (let attempt = 1; ; attempt++) {
      try {
        await this.advance(up, exact?.head, exact?.ref, why, attempt)
        return `${this.salvage!.branch} ${this.salvage!.tip}`
      } catch (error) {
        if (attempt >= 3 || !errorMessage(error).endsWith('salvage concurrent edit: tree changed')) throw error
      }
    }
  }

  async salvageAsidingIgnored() {
    const archive = this.asideIncoming(this.up, true)
    try {
      if (archive && !this.status() && this.gitText('rev-list', '--count', `${this.up}..HEAD`) === '0') {
        await this.advanceInPlace(this.gitText('rev-parse', this.up), this.head)
        return { archive }
      }
      const why = `blocked ${host} ~/${this.repo} from moving onto\n${this.up} for over ${Math.trunc(salvageAfter / 60)} minutes`
      return { branch: await this.salvageAndAdvance(this.up, why) }
    } catch (error) {
      if (archive) this.restoreAside(archive)
      throw error
    }
  }

  private activeIndexOperation() {
    const processes = processRun(['ps', '-eo', 'pid,comm,args'], this.root, this.env)
    if (processes.code) return 'process evidence unreadable (ps failed)'
    if (!Bun.which('lsof', { PATH: this.env.PATH })) return 'process evidence unreadable (lsof missing)'
    const root = this.probe('rev-parse', '--show-toplevel')
    if (!root) return 'process evidence unreadable (toplevel)'
    const gitReads = new Set(['', 'fetch', 'ls-remote', 'rev-parse', 'rev-list', 'cat-file', 'for-each-ref', 'hash-object',
      'write-tree', 'commit-tree', 'ls-files', 'var', 'config', 'show', 'log', 'status', 'diff', 'branch'])
    const helpers = new Set(['remote-http', 'remote-https', 'remote-ftp', 'remote-ftps', 'fetch-pack', 'http-fetch',
      'index-pack', 'unpack-objects', 'receive-pack', 'upload-pack', 'upload-archive', 'http-backend', 'credential',
      'credential-cache', 'credential-store', 'credential-osxkeychain'])
    for (const line of lines(text(processes.stdout))) {
      const match = /^\s*(\d+)\s+(\S+)\s+(\S+)(?:\s+(.*))?$/.exec(line)
      if (!match) continue
      const [, pid, comm, argv0, rest] = match
      const binary = basename(argv0)
      if (binary === 'git') {
        const args = rest?.split(/\s+/) ?? []
        let subcommand = ''
        for (let i = 0; i < args.length; i++) {
          const arg = args[i]
          if (arg === '--') { subcommand = args[i + 1] ?? ''; break }
          if (!arg.startsWith('-')) { subcommand = arg; break }
          if (['-C', '-c', '--git-dir', '--work-tree', '--namespace', '--config-env', '--super-prefix'].includes(arg)) i++
        }
        if (gitReads.has(subcommand)) continue
      } else if (binary.startsWith('git-')) {
        if (helpers.has(binary.slice(4))) continue
      } else if (!/^git(?:-|$)/.test(basename(comm))) {
        continue
      }
      const cwd = processRun(['lsof', '-p', pid, '-a', '-d', 'cwd'], this.root, this.env)
      const location = /\bcwd\s+\S+\s+\S+\s+\S+\s+\S+\s+(.+)$/.exec(cwd.stdout.toString().trimEnd().split('\n').at(-1) ?? '')?.[1]
      if (!location) {
        if (processRun(['ps', '-p', pid], this.root, this.env).code) continue
        return `process evidence unreadable (cwd ${pid})`
      }
      if (location === root || location.startsWith(root + '/')) return `active git index operation (${pid})`
    }
    return ''
  }

  private lockHolder(lock: string) {
    if (!Bun.which('lsof', { PATH: this.env.PATH })) return 'process evidence unreadable (lsof missing)'
    const output = processRun(['lsof', lock], this.root, this.env)
    if (!entry(lock)) return 'lock gone'
    const detail = commandText(output)
    if (output.code === 1 && !detail) return ''
    if (!output.code || /COMMAND.*PID/.test(detail)) return 'active holder'
    return `process evidence unreadable (${detail})`
  }

  diagnose(gd: string) {
    const lock = join(gd, 'index.lock')
    const missing = 'index.lock diagnosis: absent at diagnosis (transient)'
    const st = entry(lock)
    if (!st) return missing
    if (st.isSymbolicLink()) return 'index.lock diagnosis: symlink (refused)'
    if (!st.isFile()) return 'index.lock diagnosis: not a regular file (refused)'
    const [inode, mtime, size] = lockIdentity(lock).split(' ')
    const holder = this.lockHolder(lock)
    if (holder === 'lock gone') return missing
    const evidence = !holder ? 'no holder' : holder === 'active holder' ? holder : `holder unknown (${lineError(holder, 80)})`
    const active = this.activeIndexOperation() || 'no active git index operation'
    return `index.lock diagnosis: present inode ${inode} mtime ${mtime} size ${size}; ${evidence}; ${lineError(active, 80)}`
  }

  recoverLock(spec: Json) {
    requireOk((environment.FLEET_SYNC_WORKER_VERSION || '2') === '2', 'unsupported worker version')
    requireOk(['machine', 'repo', 'branch'].every(key => typeof spec[key] === 'string' && spec[key]) &&
      ['inode', 'mtime', 'size'].every(key => Number.isSafeInteger(spec[key])), 'invalid lock guard')
    requireOk(spec.machine === (environment.FLEET_SYNC_MACHINE || host) && spec.repo === this.repo && spec.branch === this.want, 'unsupported lock guard scope')
    requireOk(this.branch === this.want, 'unsupported branch for lock recovery')
    const gd = this.gd
    // an index lock is empty; a main ref lock holds the one object id its interrupted update was about to write.
    const name = spec.lock ?? 'index.lock'
    requireOk(name === 'index.lock' || name === 'refs/heads/main.lock', 'unsupported lock guard file')
    const lock = join(gd, name)
    const base = basename(name)
    const st = entry(lock)
    if (!st) return ''
    requireOk(st.isFile(), 'not a regular file')
    const op = this.operation(gd)
    requireOk(!op, `${op} in progress`)
    const body = readFileSync(lock, 'utf8')
    requireOk(name === 'index.lock' ? st.size === 0n && !body : /^[0-9a-f]{40}(?:[0-9a-f]{24})?\n$/.test(body), 'unexpected contents')
    const identity = `${spec.inode} ${spec.mtime} ${spec.size}`
    requireOk(lockIdentity(lock) === identity, 'identity changed')
    const holder = this.lockHolder(lock)
    if (holder === 'lock gone') return ''
    requireOk(!holder, holder)
    const active = this.activeIndexOperation()
    requireOk(!active, active)
    mkdirSync(asideDir, { recursive: true })
    const lockArchive = statSync(asideDir).dev === Number(st.dev) ? asideDir : join(gd, 'tm-realign-aside')
    const aside = join(lockArchive, `${host}:${this.repo}-${stamp().slice(0, -2)}`)
    mkdirSync(aside, { recursive: true })
    const preserved = join(aside, `${base}.preserved.inode-${spec.inode}.mtime-${spec.mtime}`)
    const retired = join(aside, `${base}.retired.inode-${spec.inode}.mtime-${spec.mtime}`)
    try { linkSync(lock, preserved) } catch { copyIndex(lock, preserved) }
    try {
      requireOk(sameFile(lock, preserved), 'preservation mismatch')
      requireOk(lockIdentity(lock) === identity, 'identity changed')
      renameSync(lock, retired)
    } catch (error) {
      remove(preserved)
      throw error
    }
    requireOk(sameFile(preserved, retired), 'retire mismatch')
    const receipt = join(aside, `${base}.receipt.json`)
    writeFileSync(receipt, JSON.stringify({
      worker: 2, host, repo: this.repo, branch: this.want, guard: spec,
      identity: { inode: spec.inode, mtime: spec.mtime, size: spec.size },
      preserved, retired, at: new Date().toISOString().replace(/\.\d+Z$/, 'Z'),
    }) + '\n')
    return `retired orphan ${base} inode ${spec.inode} (receipt ${receipt})`
  }

  clearFinishedMerge(gd: string) {
    const marker = join(gd, 'MERGE_HEAD')
    if (!existsSync(marker) ||
        lines(text(readFileSync(marker))).some(parent => !this.ancestor(parent, 'HEAD')) ||
        this.probe('ls-files', '-u') || this.activeIndexOperation()) return
    this.git(['merge', '--quit'])
  }

  async recoverDetached(gd: string) {
    const root = this.probe('rev-parse', '--show-toplevel')
    requireOk(root, 'checkout unreadable')
    requireOk(this.probe('rev-parse', '--git-dir') === '.git' && this.probe('rev-parse', '--git-common-dir') === '.git' &&
      entry(this.file('.git'))?.isDirectory(), 'not a primary checkout')
    const head = this.probe('rev-parse', '--verify', 'HEAD^{commit}')
    const main = this.probe('rev-parse', '--verify', 'refs/heads/main^{commit}')
    const origin = this.probe('rev-parse', '--verify', `${this.up}^{commit}`)
    requireOk(head && main && origin, 'history unreadable')
    const index = join(gd, 'index')
    const ilock = index + '.lock'
    let identity = ''
    const guard = () => {
      for (const name of [...operationMarkers, 'REVERT_HEAD', 'BISECT_LOG', 'sequencer', 'index.lock', 'HEAD.lock', 'refs/heads/main.lock', 'packed-refs.lock']) {
        if (identity && name === 'index.lock') requireOk(lockIdentity(ilock) === identity, 'index lock identity changed')
        else requireOk(!entry(join(gd, name)), `${name} present`)
      }
      requireOk(!this.probe('symbolic-ref', '-q', 'HEAD') && this.head === head &&
        this.probe('rev-parse', 'refs/heads/main') === main && this.probe('rev-parse', this.up) === origin, 'checkout identity changed')
      requireOk(!this.probe('symbolic-ref', '-q', 'refs/heads/main'), 'main is symbolic')
      const worktrees = lines(this.gitText('worktree', 'list', '--porcelain'))
      requireOk(!worktrees.includes('branch refs/heads/main'), 'main held by another worktree')
      const active = this.activeIndexOperation()
      requireOk(!active, `lock refused: ${active}`)
    }
    guard()
    const incoming = new Set(this.paths('ls-tree', '-r', '--name-only', '-z', origin))
    const dirs = new Set([...incoming].flatMap(parentsOf))
    for (const entry of this.paths('ls-files', '--others', '-z')) {
      const path = entry.replace(/\/+$/, '')
      requireOk(!incoming.has(path) && !dirs.has(path) && !parentsOf(path).some(parent => incoming.has(parent)),
        `untracked/ignored incoming collision: '${path}'`)
    }
    const scratch = temp(join(gd, 'fleet-detached.'))
    const original = join(scratch, 'original')
    const next = join(scratch, 'next')
    const work = join(scratch, 'work')
    const headFile = join(gd, 'HEAD')
    const savedHead = join(scratch, 'head')
    let lock: number | undefined
    let swapped = false
    let moved = false
    let committed = false
    let tx: ReturnType<Checkout['transaction']> | undefined
    try {
      try { lock = openSync(ilock, 'wx') } catch { throw new Error('index.lock present') }
      identity = lockIdentity(ilock)
      copyIndex(headFile, savedHead)
      copyIndex(index, original)
      copyIndex(index, work)
      const precheck = this.indexGit(work, ['read-tree', '-n', '-m', '-u', head, origin])
      requireOk(!precheck.code, `checkout conflict: ${lineError(commandText(precheck))}`)
      const dirt = this.snapshot(index, `dirt snapshot: ${host}:${this.repo} detached recovery`)
      const saved = this.commitTree(this.gitText('rev-parse', `${dirt}^{tree}`), [dirt, main], `chore(salvage): preserve detached ${host} ~/${this.repo} and local main`)
      const branch = `tm/salvage-${host}-${this.repo}-${stamp()}-detached-${scratch.split('.').at(-1)}`
      data(this.git(['update-ref', `refs/heads/${branch}`, saved, zeroOid]))
      const push = this.git(['push', '-q', 'origin', `${saved}:refs/heads/${branch}`])
      requireOk(!push.code, `preserve push: ${lineError(commandText(push))}`)
      const receipt = this.remoteTip(`refs/heads/${branch}`)
      requireOk(!receipt.code && text(receipt.stdout).split('\t')[0] === saved, `preserve verify failed (${branch} ${saved})`)
      this.salvage = { branch, tip: saved, repeat: 0 }
      const variables = { gd, head, main, origin, up: this.up, ilock, td: scratch }
      this.hook('DETACHED_RACE', variables)
      guard()
      requireOk(sameFile(original, index), 'index changed')
      requireOk(this.equalSnapshot(this.snapshot(index, 'recheck'), dirt), 'dirt changed')
      copyIndex(original, next)
      const preparedIndex = this.indexGit(next, ['read-tree', '-m', head, origin])
      requireOk(!preparedIndex.code, `index merge: ${lineError(commandText(preparedIndex))}`)
      renameSync(next, index)
      swapped = true
      this.hook('DETACHED_PREPARE', variables)
      tx = this.transaction(`option no-deref\nupdate refs/heads/main ${origin} ${main}\nsymref-update HEAD refs/heads/main oid ${head}\n`,
        `fleet-sync detached recovery ${branch}`, 30)
      try { await tx.prepare() } catch (error) { throw new Error('ref prepare: ' + errorMessage(error)) }
      this.hook('DETACHED_TRANSITION', variables)
      requireOk(lockIdentity(ilock) === identity && sameFile(savedHead, headFile) &&
        !this.probe('symbolic-ref', '-q', 'refs/heads/main'), 'checkout identity changed under ref locks')
      const checkout = this.indexGit(work, ['read-tree', '-m', '-u', head, origin])
      requireOk(!checkout.code, `checkout refused: ${lineError(commandText(checkout))}`)
      moved = true
      try { await tx.finish(true) } catch (error) { throw new Error('ref commit: ' + errorMessage(error)) }
      committed = true
      return `salvaged ${branch} ${saved} (recovered detached primary->main)`
    } finally {
      await tx?.finish(false)
      if (swapped && !committed) {
        requireOk(!moved || this.indexGit(work, ['read-tree', '-m', '-u', origin, head]).code === 0, `rollback failed; retained ${scratch}`)
        renameSync(original, index)
      }
      if (lock !== undefined) {
        closeSync(lock)
        if (lockIdentity(ilock) === identity) remove(ilock)
      }
      rmSync(scratch, { recursive: true, force: true })
    }
  }

  ensurePackIndex() {
    const dir = resolve(this.root, this.gitText('rev-parse', '--git-common-dir'), 'objects/pack')
    const entries = existsSync(dir) ? readdirSync(dir) : []
    // rebuilding a partial clone's index can change which promisor pack serves an object.
    if (entries.some(name => name.endsWith('.promisor')) ||
        this.probe('config', '--get', 'extensions.partialClone')) return ''
    const index = join(dir, 'multi-pack-index')
    if (existsSync(index) && this.git(['multi-pack-index', 'verify']).code) remove(index)
    const before = entry(index)?.mtimeNs ?? -1n
    const packs = entries.filter(name => name.endsWith('.idx') && (entry(join(dir, name))?.mtimeNs ?? -1n) > before)
    if (packs.length < 128) return ''
    const outcome = this.git(['multi-pack-index', 'write'])
    requireOk(!outcome.code, `pack index unavailable: ${lineError(commandText(outcome))}`)
    return `indexed ${packs.length} packs`
  }

  private debugEntries() {
    const index = data(this.git(['ls-files', '--debug', '-z']))
    const fields = /  ctime: (\d+):(\d+)\n  mtime: (\d+):(\d+)\n  dev: \d+\s+ino: (\d+)\n  uid: \d+\s+gid: \d+\n  size: (\d+)\s+flags: [0-9a-fA-F]+\n/y
    const debug = decoder.decode(index)
    const records = []
    for (let pos = 0; pos < debug.length;) {
      const end = debug.indexOf('\0', pos)
      requireOk(end >= pos, 'unrecognized git index debug output')
      const path = debug.slice(pos, end)
      fields.lastIndex = end + 1
      const found = fields.exec(debug)
      requireOk(found, 'unrecognized git index debug output')
      const [ctime, cns, mtime, mns, inode, size] = found.slice(1).map(BigInt)
      records.push({ path, ctime, cns, mtime, mns, inode, size })
      pos = fields.lastIndex
    }
    return records
  }

  checkStatCache(record = false) {
    try {
      const gd = this.gd
      const root = this.gitText('rev-parse', '--show-toplevel')
      const known = join(gd, 'fleet-warm-known-dirty')
      const hash = createHash('sha256').update(readFileSync(resolve(root, this.gitText('rev-parse', '--git-path', 'index'))))
      let sampled = 0
      let relocated = 0
      let zero = 0
      let large = 0
      for (const cached of this.debugEntries()) {
        const cold = cached.inode === 0n && cached.size === 0n && cached.mtime === 0n
        if (sampled >= 32 && !cold) continue
        const st = entry(join(root, cached.path))
        if (!st) {
          if (cold) hash.update(cached.path + '\0missing\0')
          continue
        }
        if (cold) hash.update(`${cached.path}\0(${st.dev}, ${st.ino}, ${st.mode}, ${st.size}, ${st.mtimeNs}, ${st.ctimeNs})\0`)
        if (!st.isFile()) continue
        if (cold && st.size >= 1_048_576) large++
        if (sampled >= 32) continue
        sampled++
        if (cold) zero++
        if (BigInt.asUintN(32, st.ino) !== cached.inode && st.size === cached.size && st.mtimeNs / 1_000_000_000n === cached.mtime) relocated++
      }
      const observed = hash.digest('hex')
      if (record) {
        const next = known + '.' + process.pid
        writeFileSync(next, observed)
        renameSync(next, known)
      } else {
        if (relocated >= 8) return `stat cache warming pending: ${relocated}/${sampled} sampled entries relocated (inode changed, size/mtime same)`
        if ((zero >= 8 || large) && (!existsSync(known) || readFileSync(known, 'utf8') !== observed)) {
          return `stat cache warming pending: ${zero}/${sampled} sampled entries and ${large} large files have zero stat data`
        }
      }
    } catch {
      // the stat census is an optimization. unreadable evidence leaves Git to check the actual bytes.
    }
    return ''
  }

  async warmStatCache() {
    const timeout = environment.FLEET_SYNC_STAT_WARM_TIMEOUT || '120'
    requireOk(/^\d+$/.test(timeout) && Number(timeout) > 0, 'stat cache warming refused: invalid timeout')
    const gd = this.gd
    const op = this.operation(gd)
    requireOk(!op, `stat cache warming refused: ${op} in progress`)
    const index = join(gd, 'index')
    const ilock = index + '.lock'
    requireOk(!entry(ilock), 'stat cache warming refused: index.lock present')
    const head = this.probe('rev-parse', 'HEAD')
    requireOk(head, 'stat cache warming refused: HEAD unreadable')
    requireOk(entry(index)?.isFile(), 'stat cache warming refused: index unreadable')
    if (!this.checkStatCache()) return ''
    const scratch = temp(join(gd, 'fleet-warm-index.'))
    const original = join(scratch, 'orig')
    const next = join(scratch, 'next')
    let lock: number | undefined
    try {
      copyIndex(index, original)
      copyIndex(index, next)
      const deadline = performance.now() + Number(timeout) * 1000
      const nf = 1_000_000_000n
      const paths = this.debugEntries().flatMap(cached => {
        const st = entry(this.file(cached.path))
        if (!st) return []
        const valid = cached.ctime === st.ctimeNs / nf && cached.cns === st.ctimeNs % nf &&
          cached.mtime === st.mtimeNs / nf && cached.mns === st.mtimeNs % nf &&
          cached.inode === BigInt.asUintN(32, st.ino) && cached.size === BigInt.asUintN(32, st.size)
        return valid ? [] : [{ path: cached.path, size: Number(st.size) }]
      }).sort((a, b) => a.size - b.size || Buffer.compare(Buffer.from(a.path), Buffer.from(b.path)))
      const pending = `stat cache warming pending: refresh timed out after ${timeout}s`
      let batch: string[] = []
      let size = 0
      let expired = false
      const refresh = async () => {
        if (!batch.length) return false
        const remaining = Math.floor(deadline - performance.now())
        if (remaining <= 0) return true
        const outcome = await boundedRefresh(this.root, { ...this.env, GIT_INDEX_FILE: next }, rawPaths(batch), remaining)
        if (outcome.code === 124) return true
        requireOk(!outcome.code, `stat cache warming refused: refresh failed${commandText(outcome) ? ': ' + lineError(commandText(outcome)) : ''}`)
        batch = []
        size = 0
        return false
      }
      for (const { path, size: bytes } of paths) {
        if (batch.length && (batch.length >= 128 || size + bytes > 1_048_576) && (expired = await refresh())) break
        batch.push(path)
        size += bytes
      }
      expired ||= await refresh()
      remove(next + '.lock')
      this.hook('WARM_RACE', { gd, head, orig: original, next })
      const progress = !sameFile(original, next)
      requireOk(progress || !expired, pending)
      requireOk(sameFile(index, original), 'stat cache warming refused: concurrent index change')
      requireOk(this.head === head, 'stat cache warming refused: concurrent HEAD change')
      const before = this.gitText('ls-files', '-s')
      const after = text(data(this.indexGit(next, ['ls-files', '-s'])))
      requireOk(before === after, 'stat cache warming refused: entry identities changed')
      try { lock = openSync(ilock, 'wx') } catch { throw new Error('stat cache warming refused: index.lock present') }
      requireOk(sameFile(index, original) && this.head === head && this.gitText('ls-files', '-s') === after,
        'stat cache warming refused: concurrent change during publish')
      if (progress) renameSync(next, index)
      if (!expired) this.checkStatCache(true)
      requireOk(!expired, pending)
      return progress ? 're-warmed stat cache' : ''
    } finally {
      if (lock !== undefined) { closeSync(lock); remove(ilock) }
      rmSync(scratch, { recursive: true, force: true })
    }
  }

  private dispositionScope(spec: Json) {
    requireOk(!this.hold && this.repo === 'contrast' && this.want === 'main' &&
      spec.branch === this.want && spec.machine === (environment.FLEET_SYNC_MACHINE ?? '') && this.branch === this.want,
      'unsupported branch, machine, repo or hold')
    const path: string = spec.path
    requireOk(!path.startsWith('/') && !path.split('/').includes('..') && !path.startsWith('.git/') && path !== '.git', 'invalid path')
    const op = this.operation()
    requireOk(!op, `${op} in progress`)
    return { path, head: this.head }
  }

  private dispositionMain() {
    if (!this.dispositionHead) {
      requireOk(!this.fetch(`refs/heads/${this.want}`, 120_000, { tracking: `refs/remotes/${this.up}` }).code, 'fetch failed')
      this.dispositionHead = this.probe('rev-parse', '-q', '--verify', `${this.up}^{commit}`)
      requireOk(this.dispositionHead, 'origin unavailable')
    } else {
      const remote = this.remoteTip(`refs/heads/${this.want}`, true)
      requireOk(!remote.code, `archive verification transport failed: upstream: ${commandText(remote)}`)
      requireOk(text(remote.stdout).split('\t')[0] === this.dispositionHead &&
        this.probe('rev-parse', '-q', '--verify', `${this.up}^{commit}`) === this.dispositionHead, 'upstream changed during disposition batch')
    }
  }

  reconcile(spec: Json) {
    requireOk(['machine', 'repo', 'branch', 'path', 'archive_branch', 'task', 'reason']
      .every(key => typeof spec[key] === 'string' && spec[key]) && oid(spec.archive_tip) &&
      (spec.saved_blob === null || oid(spec.saved_blob)) && (spec.upstream_blob === null || oid(spec.upstream_blob)) &&
      (spec.saved_blob || spec.upstream_blob), 'invalid disposition')
    const { path, head } = this.dispositionScope(spec)
    const { archive_branch: archive, archive_tip: tip } = spec
    const saved = spec.saved_blob ?? ''
    const accepted = spec.upstream_blob ?? ''
    requireOk(archive.startsWith('tm/salvage-'), 'invalid salvage branch')
    this.dispositionMain()
    if (!this.archives.has(tip)) {
      requireOk(!this.fetch(`refs/heads/${archive}`, 120_000, { tracking: `refs/remotes/origin/${archive}` }).code, 'archive fetch failed')
      requireOk(!this.git(['cat-file', '-e', `${tip}^{commit}`]).code, 'archive unavailable')
      this.archives.add(tip)
    }
    const remote = this.remoteTip(`refs/heads/${archive}`, true)
    requireOk(!remote.code, remote.code === 2 ? 'remote archive tip mismatch: branch missing' : `archive verification transport failed: ${commandText(remote)}`)
    requireOk(text(remote.stdout).split('\t')[0] === tip, 'remote archive tip mismatch')
    const up = this.probe('rev-parse', '-q', '--verify', `${this.up}^{commit}`)
    requireOk(up, 'origin unavailable')
    requireOk(this.probe('rev-parse', '-q', '--verify', `${up}:${path}`) === accepted &&
      this.probe('rev-parse', '-q', '--verify', `HEAD:${path}`) === accepted, 'target blob changed')
    requireOk(!this.git(['--literal-pathspecs', 'diff', '--cached', '--quiet', 'HEAD', '--', path]).code, 'target staged changes')
    requireOk(this.probe('rev-parse', '-q', '--verify', `${tip}:${path}`) === saved, 'remote archive blob mismatch')
    const work = entry(this.file(path))
    const workBlob = work?.isFile() ? this.probe('hash-object', '--no-filters', '--', path) : ''
    if (!accepted && !work || work?.isFile() && workBlob === accepted) return `disposition already clean: ${path}`
    requireOk(saved ? work?.isFile() && workBlob === saved : !work, 'working bytes changed')
    requireOk(this.head === head && this.branch === this.want, 'HEAD changed')
    const result = processRun(['tm', 'git', 'recovery', 'reconcile', '--cwd', this.root, '--ref', tip,
      '--reason', `${spec.task}: ${spec.reason}`, '--json', '--', path], this.root, this.env)
    requireOk(!result.code, 'recovery refused: ' + commandText(result).replaceAll('\n', ' '))
    return `reconciled ${path} (${spec.task})`
  }

  preserveDisposition(spec: Json) {
    requireOk(spec.version === 1 && ['machine', 'repo', 'branch', 'path', 'task', 'reason']
      .every(key => typeof spec[key] === 'string' && spec[key]) && oid(spec.head_blob) && oid(spec.upstream_blob) &&
      typeof spec.working_sha256 === 'string' && /^[0-9a-f]{64}$/.test(spec.working_sha256),
      'unsupported preserve version or invalid preserve guard')
    const { path, head } = this.dispositionScope(spec)
    this.dispositionMain()
    const up = this.probe('rev-parse', '-q', '--verify', `${this.up}^{commit}`)
    requireOk(up, 'origin unavailable')
    requireOk(this.probe('rev-parse', '-q', '--verify', `${up}:${path}`) === spec.upstream_blob &&
      this.probe('rev-parse', '-q', '--verify', `HEAD:${path}`) === spec.head_blob, 'target blob changed')
    requireOk(!this.git(['--literal-pathspecs', 'diff', '--cached', '--quiet', 'HEAD', '--', path]).code, 'target staged changes')
    requireOk(entry(this.file(path))?.isFile() && digest(readFileSync(this.file(path))) === spec.working_sha256, 'working bytes changed')
    const saved = this.probe('hash-object', '-w', '--no-filters', '--', path)
    const captured = saved ? this.git(['cat-file', '-p', saved]) : null
    requireOk(captured && !captured.code && digest(captured.stdout) === spec.working_sha256, 'working bytes changed')
    const mode = this.probe('--literal-pathspecs', 'ls-tree', 'HEAD', '--', path).split(' ')[0]
    requireOk(mode, 'target blob changed')
    const scratch = temp()
    const index = join(scratch, 'index')
    let tip: string
    try {
      data(this.indexGit(index, ['read-tree', 'HEAD']))
      data(this.indexGit(index, ['update-index', '--add', '--cacheinfo', `${mode},${saved},${path}`]))
      const tree = text(data(this.indexGit(index, ['write-tree'])))
      tip = this.commitTree(tree, ['HEAD'], `chore(salvage): preserve ${host} ~/${this.repo} ${path} for ${spec.task}

${spec.reason}
working sha256 ${spec.working_sha256} saved blob ${saved}; HEAD and origin blob ${spec.upstream_blob}.`)
    } catch (error) {
      throw new Error(`preserve failed: ${lineError(errorMessage(error))}`)
    } finally {
      rmSync(scratch, { recursive: true, force: true })
    }
    requireOk(this.probe('rev-parse', `${tip}:${path}`) === saved, 'preserve failed: blob mismatch')
    const branch = `tm/salvage-${host}-${this.repo}-${stamp()}-${path.replace(/[^A-Za-z0-9_-]/g, '-')}`
    const push = this.git(['push', '-q', 'origin', `${tip}:refs/heads/${branch}`])
    requireOk(!push.code, 'preserve push failed' + (commandText(push) ? ': ' + lineError(commandText(push)) : ''))
    const remote = this.remoteTip(`refs/heads/${branch}`)
    requireOk(!remote.code, 'preserve verify failed' + (commandText(remote) ? ': ' + lineError(commandText(remote)) : ''))
    requireOk(text(remote.stdout).split('\t')[0] === tip, 'preserve verify failed: tip mismatch')
    requireOk(this.head === head && this.branch === this.want, 'HEAD changed')
    return { ...spec, archive_branch: branch, archive_tip: tip, saved_blob: saved }
  }

  private proveRange(spec: Json, head: string, up: string) {
    const git = (...args: string[]) => this.gitText(...args).trim()
    const equal = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b)
    const sameSet = (left: string[], right: string[]) => equal([...new Set(left)].sort(), [...new Set(right)].sort())
    const identity = (value: unknown) => { requireOk(oid(value), 'invalid object identity'); return value }
    const ancestor = (old: string, next: string) => requireOk(this.ancestor(old, next), `required ancestor missing: ${old} -> ${next}`)
    requireOk(spec.version === 2 && spec.repo === this.repo && this.repo === 'contrast' &&
      spec.machine === (environment.FLEET_SYNC_MACHINE ?? '') && spec.branch === this.want && this.want === 'main' &&
      this.probe('symbolic-ref', 'HEAD') === 'refs/heads/main', 'range scope mismatch')
    requireOk(typeof spec.task === 'string' && spec.task && typeof spec.reason === 'string' && spec.reason, 'missing disposition')
    const anchor = identity(spec.anchor)
    const tip = identity(spec.tip)
    ancestor(anchor, up)
    ancestor(anchor, tip)
    ancestor(tip, head)
    const ids: string[] = spec.census.map(identity)
    requireOk(ids.length && ids.length === new Set(ids).size, 'duplicate or empty census')
    requireOk(sameSet(lines(git('rev-list', '--topo-order', `${anchor}..${tip}`)), ids), 'audited census changed')
    requireOk(git('diff', '--raw', '--no-abbrev', '--no-renames', anchor, tip) === spec.residue, 'unexpected residue')
    const sources: string[] = []
    for (const entry of spec.commits) {
      const commit = entry.commit
      requireOk(ids.includes(commit) && !sources.includes(commit), 'source outside census or duplicated')
      requireOk(git('show', '-s', '--format=%s', commit) === entry.subject, 'source subject changed')
      requireOk(git('rev-parse', commit + '^{tree}') === identity(entry.tree), 'source tree changed')
      const parents = git('show', '-s', '--format=%P', commit).split(/\s+/).filter(Boolean)
      requireOk(equal(parents, entry.parents) && [1, 2].includes(parents.length), 'source parents changed')
      if (parents.length !== 1) continue
      sources.push(commit)
      requireOk(entry.disposition === 'superseded' || entry.disposition === 'patch-match', 'unknown disposition')
      ancestor(identity(entry.replacement), identity(entry.landing))
      ancestor(entry.landing, up)
      if (Object.hasOwn(entry, 'corrected_source')) {
        const corrected = identity(entry.corrected_source)
        ancestor(commit, corrected)
        const paths = entry.delivered_paths
        requireOk(Array.isArray(paths) && paths.length && paths.every(path => typeof path === 'string' && path && !/^[:/]/.test(path)), 'invalid delivered paths')
        requireOk(this.git(['--literal-pathspecs', 'diff', '--quiet', corrected, entry.landing, '--', ...paths]).code === 0, 'corrected source differs from landing')
      }
      if (entry.disposition === 'patch-match') {
        const patch = this.patch(commit)
        requireOk(patch && patch === this.patch(entry.replacement), 'replacement patch changed')
      }
    }
    const laterRange = `${tip}..${head}`
    const later = lines(git('rev-list', '--topo-order', laterRange, '^' + up))
    const chain = lines(git('rev-list', '--topo-order', '--first-parent', laterRange, '^' + up))
    requireOk(sameSet(later, chain), 'later history has foreign side content')
    if (chain.length) requireOk(git('rev-parse', chain.at(-1)! + '^1') === tip, 'audited tip is not on first-parent chain')
    const laterSources = lines(git('rev-list', '--topo-order', '--no-merges', laterRange, '^' + up))
    requireOk(sameSet(lines(git('rev-list', '--topo-order', '--no-merges', `${up}..${head}`)), [...sources, ...laterSources]),
      'ahead content is not exactly the qualified sources')
    for (const commit of laterSources) {
      const cherry = lines(git('cherry', up, commit, tip))
      requireOk(this.patch(commit) && cherry.includes(`- ${commit}`), `later source lacks upstream patch proof: ${commit}`)
    }
    for (const merge of lines(git('rev-list', '--topo-order', '--merges', `${up}..${head}`))) {
      const parents = git('show', '-s', '--format=%P', merge).split(/\s+/)
      requireOk(parents.length === 2, 'merge is not two-parent')
      ancestor(parents[1], up)
      requireOk(git('merge-tree', '--write-tree', ...parents) === git('rev-parse', merge + '^{tree}'), 'merge tree adds content')
    }
    const docs = spec.docs_merge
    requireOk(ids.includes(docs.commit), 'docs merge outside census')
    requireOk(git('rev-parse', docs.commit + '^{tree}') === identity(docs.tree), 'docs merge tree changed')
    requireOk(git('diff-tree', '--cc', '--raw', '--no-abbrev', docs.commit) === docs.combined, 'docs merge contribution changed')
  }

  async superseded() {
    let specs: Json[]
    try { specs = policy('FLEET_SYNC_SUPERSEDED_DISPOSITIONS', this.repo) } catch { return '' }
    if (!specs.length) return ''
    if (specs.length > 1) return 'superseded refused: ambiguous specs'
    const [spec] = specs
    const version = spec.version ?? 1
    if (version !== 1 && version !== 2) return 'superseded refused: unknown version'
    const upName = this.up
    const up = this.probe('rev-parse', '-q', '--verify', upName + '^{commit}')
    const head = this.probe('rev-parse', 'HEAD')
    try {
      if (version === 1) {
        requireOk(['machine', 'repo', 'branch', 'task', 'reason', 'dropped_commit', 'dropped_subject',
          'replacement_ticket', 'replacement_branch', 'replacement_commit'].every(key => typeof spec[key] === 'string' && spec[key]) &&
          oid(spec.dropped_commit) && oid(spec.replacement_commit), 'invalid superseded guard')
        if (spec.machine !== (environment.FLEET_SYNC_MACHINE ?? '') || spec.branch !== this.want ||
            this.repo !== 'contrast' || this.branch !== this.want) return ''
      }
      const op = this.operation()
      requireOk(!op, `${op} in progress`)
      requireOk(up, 'origin unavailable')
      requireOk(head, 'HEAD unreadable')
      if (this.gitText('rev-list', '--count', `${up}..${head}`) === '0') return ''
      if (version === 2) {
        try { this.proveRange(spec, head, up) } catch { return '' }
        const result = await this.salvageAndAdvance(up, `were exactly qualified as superseded (${spec.task})`, { head, ref: upName })
        remove(this.blocked)
        return `salvaged ${result} (retired exact superseded range: ${spec.task})`
      }
      const dropped = spec.dropped_commit
      requireOk(!this.git(['cat-file', '-e', dropped + '^{commit}']).code, 'dropped commit absent')
      requireOk(this.probe('log', '-1', '--format=%s', dropped) === spec.dropped_subject, 'dropped subject changed')
      requireOk(this.ancestor(dropped, 'HEAD'), 'dropped commit not on branch')
      requireOk(this.aheadCommits(up, 'HEAD').join('\n') === dropped, 'ahead is not exactly the dropped source')
      for (const merge of lines(this.gitText('rev-list', '--merges', `${up}..HEAD`))) {
        const parents = this.gitText('show', '-s', '--format=%P', merge).split(' ')
        requireOk(parents.slice(1).every(parent => this.ancestor(parent, up)), 'merge brings foreign content')
        requireOk(parents.length === 2 && this.probe('merge-tree', '--write-tree', ...parents) === this.probe('rev-parse', merge + '^{tree}'),
          'merge tree adds content')
      }
      requireOk(this.head === head && this.probe('rev-parse', '-q', '--verify', upName + '^{commit}') === up, 'concurrent change')
      const result = await this.salvageAndAdvance(up, `were owner-dropped as superseded (${spec.task}) and held ${host} ~/${this.repo} off origin`)
      remove(this.blocked)
      return `salvaged ${result} (retired superseded ${dropped.slice(0, 7)}: ${spec.task})`
    } catch (error) {
      const detail = lineError(errorMessage(error))
      if (version === 2 && (detail.startsWith('range ') || detail.includes('range dirty carry conflict'))) return ''
      return `superseded refused: ${detail}`
    }
  }

  private blockedLongEnough() {
    mkdirSync(stateDir, { recursive: true })
    if (!existsSync(this.blocked)) writeFileSync(this.blocked, `${epoch()}\n`)
    return epoch() - Number(readFileSync(this.blocked, 'utf8').trim()) >= salvageAfter
  }

  async realign(fast: boolean): Promise<{ result: string; code: number }> {
    const answer = (result: string, code = 0) => ({ result, code })
    const gd = this.gd
    const fetchTimeout = fast ? 30 : 120
    const fetch = () => this.fetch(`refs/heads/${this.want}`, fetchTimeout * 1000, { tracking: `refs/remotes/${this.up}` })
    let fetched = fetch()
    if (fetched.code) {
      if (fetched.stderr.length) process.stderr.write(fetched.stderr)
      await sleep(2000)
      fetched = fetch()
      if (fetched.code) {
        if (fast && (fetched.code === 124 || commandText(fetched).includes('cannot lock ref'))) {
          return answer(`left to the next run: fetch contended (exit ${fetched.code})`)
        }
        console.error(`fetch retry exited ${fetched.code} (timeout ${fetchTimeout}s)`)
        return answer('fetch failed', 1)
      }
    }
    const cur = this.branch
    if (cur !== this.want) {
      const off = `off branch (on ${cur || 'detached'})`
      if (fast) return answer('left to the full pass: ' + off)
      if (!cur && this.want === 'main') {
        try { return answer(await this.recoverDetached(gd)) } catch (error) { return answer('detached recovery blocked: ' + errorMessage(error)) }
      }
      return answer(off)
    }
    this.clearFinishedMerge(gd)
    if (this.probe('ls-files', '-u')) {
      remove(this.blocked)
      return answer('unmerged paths in progress')
    }
    const op = this.operation(gd)
    if (op) return answer(`${op} in progress`)
    const head = this.head
    let behind: string
    let ahead: string
    let dirty: string
    try { [behind, ahead] = this.counts(`${this.up}...${head}`) } catch { return answer('checkout unreadable: rev-list failed') }
    try { dirty = this.status() } catch { return answer('checkout unreadable: status failed') }
    if (ahead !== '0') {
      if (fast) return answer(`left to the full pass: ahead of origin by ${ahead}`)
      if (this.queued() && behind === '0') {
        remove(this.blocked)
        return answer('pending land queue')
      }
    }
    const superseded = await this.superseded()
    if (superseded) return answer(superseded)
    let same = false
    if (ahead !== '0') {
      if (this.git(['diff', '--quiet', this.up, this.want, '--']).code === 0) same = true
      else {
        const base = this.probe('merge-base', this.up, this.want)
        same = Boolean(base && this.git(['diff', '--quiet', base, this.want, '--']).code === 0 &&
          !this.aheadHasEmpty(this.up, this.want))
      }
    }
    const retire = async (why: string, result: string) => {
      try {
        const branch = await this.salvageAndAdvance(this.up, why)
        remove(this.blocked)
        return answer(`salvaged ${branch} (retired ${result})`)
      } catch (error) {
        const detail = lineError(errorMessage(error), 200)
        return answer(`retire failed${detail ? ': ' + detail : ''}`)
      }
    }
    if (behind === '0' && ahead !== '0') {
      let unique: number
      try { unique = this.aheadCommits(this.up, this.want).length } catch { return answer('realign failed (patch evidence unreadable)') }
      let reason = ''
      if (same && (!unique || !this.aheadHasEmpty(this.up, this.want))) {
        reason = unique ? `${ahead} commits, ${unique} superseded, tree equal to origin` : `${ahead} duplicate commits`
      } else if (unique && this.aheadUnlanded(this.up, this.want) === 0) {
        reason = `${ahead} commits, ${unique} landed under new commits`
      }
      if (reason) return retire(`were already landed upstream (${reason}) and held ${host} ~/${this.repo} off origin`, reason)
      remove(this.blocked)
      return answer(unique ? 'retained unique ahead; landing owner required' : `duplicate history with tree delta; preserved for owner (ahead ${ahead})`)
    }
    if (behind === '0' && !same) {
      remove(this.blocked)
      return answer('current')
    }

    let aside = ''
    try { aside = this.asideIncoming(this.up, false) } catch { return answer('realign failed: untracked preservation refused') }
    try {
      if (behind !== '0' && dirty) {
        for (const path of this.paths('diff', '-z', '--name-only', '--diff-filter=M', 'HEAD', '--')) {
          if (!this.git(['--literal-pathspecs', 'diff', '--quiet', this.up, '--', path]).code) {
            this.git(['--literal-pathspecs', 'add', '--', path])
          }
        }
        try { dirty = this.status() } catch { return answer('checkout unreadable: status failed') }
      }
      let blocker = ''
      let collision = false
      let dirt = ''
      if (dirty) {
        const when = stamp()
        try {
          dirt = this.snapshot(join(gd, 'index'), `dirt snapshot: ${host}:${this.repo} ${when.slice(4, -2)}`)
        } catch { return answer('checkout unreadable: dirt snapshot failed') }
        const merged = this.mergedTree(this.up, dirt)
        if (merged.code > 1) return answer(`checkout unreadable: merge-tree failed rc=${merged.code}`)
        if (merged.code) {
          blocker = 'dirt conflict'
          const paths = text(merged.stdout).split('\0\0')[0].split('\0').slice(1).filter(Boolean)
          collision = paths.length > 0 && paths.every(path => this.git(['cat-file', '-e', `HEAD:${path}`]).code !== 0)
        }
      }
      let keep: number
      try { keep = this.aheadCommits(this.up, this.want).length } catch { return answer('checkout unreadable: patch evidence unreadable') }
      if (same) keep = 0
      const landed = keep > 0 && this.aheadUnlanded(this.up, this.want) === 0
      if (landed) keep = 0
      if (!blocker && keep) {
        const merge = this.git(['merge-tree', '--write-tree', this.want, this.up])
        if (merge.code > 1) return answer(`checkout unreadable: merge-tree failed rc=${merge.code}`)
        if (merge.code) blocker = 'commit conflict'
      }

      const salvage = async (failure: string) => {
        const [failedAt, lastError] = existsSync(this.salvageFailed) ? readFileSync(this.salvageFailed, 'utf8').split('\n') : ['0']
        if (epoch() - Number(failedAt) < salvageRetryAfter) {
          return answer(`${failure}, salvage held after a failed attempt${lastError ? ` (${lastError})` : ''} until ${new Date((Number(failedAt) + salvageRetryAfter) * 1000).toISOString()}`)
        }
        try {
          const result = await this.salvageAsidingIgnored()
          remove(this.blocked)
          remove(this.salvageFailed)
          return answer(result.archive ? `realigned ${behind} (ignored collisions set aside in ${result.archive})` : `salvaged ${result.branch}`)
        } catch (error) {
          mkdirSync(stateDir, { recursive: true })
          const detail = lineError(errorMessage(error), 200)
          writeFileSync(this.salvageFailed, `${epoch()}\n${detail}\n`)
          return answer(`${failure}, salvage failed${detail ? ': ' + detail : ''}`)
        }
      }
      if (blocker) {
        const due = this.blockedLongEnough()
        if (!collision && !due) return answer(blocker)
        return await salvage(blocker)
      }
      if (landed) return retire(`were already landed upstream under new commits (${ahead} ahead) and held ${host} ~/${this.repo} off origin`,
        `${ahead} commits landed upstream under new commits`)

      const target = this.probe('rev-parse', this.up)
      if (!target) return answer('checkout unreadable: advance target unavailable')
      let detail = ''
      let rc = 0
      try {
        if (keep) await this.mergeAndAdvance(target, head)
        else await this.advanceInPlace(target, head)
      } catch (error) {
        rc = 1
        detail = lines(errorMessage(error)).slice(-2).join(' ') + ' '
      }
      let behindAfter: string
      try { [behindAfter] = this.counts(`${target}...${this.want}`) } catch { return answer('checkout unreadable after move: rev-list failed') }
      let unmerged: number
      try { unmerged = lines(this.status()).filter(line => /^(UU|AA|DU|UD)/.test(line)).length } catch { return answer('checkout unreadable after move: status failed') }
      if (rc || unmerged || behindAfter !== '0') {
        if (detail.includes('range identity changed')) return answer(`realign failed rc=${rc} uu=${unmerged}: ${detail}`)
        const due = this.blockedLongEnough()
        if (/untracked or ignored collision|untracked working tree files would be overwritten by/.test(detail) || due) return await salvage('realign failed')
        let result = `realign failed rc=${rc} uu=${unmerged}${dirt ? ', dirt snapshot ' + dirt : ''}: ${detail}`
        if (/index\.lock|could not write index|Cannot autostash/.test(detail)) {
          this.hook('DIAGNOSE', { gd, repo: this.repo })
          result += '; ' + this.diagnose(gd)
        }
        return answer(result)
      }
      remove(this.blocked)
      return answer(`realigned ${behind}`)
    } finally {
      if (aside) this.restoreAside(aside)
    }
  }
}

function reportRow(row: Json) {
  console.log('JSON:' + JSON.stringify(row))
}

function present(checkout: Checkout) {
  const git = checkout.file('.git')
  try { const st = statSync(git); return st.isDirectory() || st.isFile() } catch { return false }
}

function reportOnly(checkout: Checkout) {
  return Boolean(checkout.hold || checkout.repo === 'one' || checkout.repo === 'tamagui')
}

function reportHeld(checkout: Checkout) {
  const { repo, want, hold } = checkout
  checkout.env.GIT_OPTIONAL_LOCKS = '0'
  const cur = checkout.branch
  let behind = '?'
  let ahead = '?'
  let dirty = '?'
  try { [behind, ahead] = checkout.counts() } catch {}
  try { dirty = String(lines(checkout.status()).length) } catch {}
  const result = 'report only' + (cur === want ? '' : `; off branch (on ${cur || 'detached'})`) + (hold ? `; hold: ${hold}` : '')
  reportRow({ repo, cur, want, behind, ahead, dirty, age_min: checkout.age(), owners: checkout.owners(), result,
    salvage_ref: '', salvage_tip: '', retained_tip: '' })
}

async function report(checkout: Checkout, warmers: (() => Promise<void>)[], warmNote?: string) {
  const { repo, want } = checkout
  if (!present(checkout)) return reportRow({ repo, status: 'absent' })
  console.error(`TRACE:${epoch()} report ${repo}`)
  if (reportOnly(checkout)) return reportHeld(checkout)
  try { checkout.setSsh() } catch (error) { return reportRow({ repo, unreached: errorMessage(error) }) }
  let pack: string
  try { pack = checkout.ensurePackIndex() } catch (error) { return reportRow({ repo, want, unreached: errorMessage(error) }) }
  const notes = [warmNote, pack].filter(Boolean) as string[]
  let locks: Json[]
  try { locks = policy('FLEET_SYNC_LOCK_GUARDS', repo) } catch { locks = []; notes.splice(0, notes.length, 'lock refused: invalid lock guards') }
  const lock = join(checkout.gd, 'index.lock')
  const lockStat = entry(lock)
  if (lockStat?.isFile() && lockStat.size === 0n) {
    const boot = bootEpoch()
    const mtime = lockStat.mtimeNs / 1_000_000_000n
    if (boot && mtime < boot) {
      locks.unshift({ machine: environment.FLEET_SYNC_MACHINE || host, repo, branch: want,
        inode: Number(lockStat.ino), mtime: Number(mtime), size: 0 })
    }
  }
  for (const spec of locks) {
    try {
      const result = checkout.recoverLock(spec)
      if (result) notes.push(result)
    } catch (error) {
      notes.push('lock refused: ' + errorMessage(error))
    }
  }
  const pending = warmNote === undefined ? checkout.checkStatCache() : ''
  if (pending) {
    const prior = notes.join('; ')
    reportRow({ repo, want, unreached: `${pending}; warming in background${prior ? '; ' + prior : ''}` })
    const warmed = startWarmer(checkout)
    const i = warmers.length
    warmers.push(async () => {
      console.error(`TRACE:${epoch()} warm-join ${i}`)
      const reason = await warmed
      if (reason) reportRow({ repo, want, unreached: reason + (prior ? '; ' + prior : '') })
      else await report(checkout, warmers, prior)
    })
    return
  }

  const priorOwners = checkout.owners()
  for (const [name, preserve] of [['FLEET_SYNC_DISPOSITIONS', false], ['FLEET_SYNC_PRESERVE_DISPOSITIONS', true]] as const) {
    let specs: Json[]
    try { specs = policy(name, repo) } catch {
      notes.push(`disposition refused: invalid ${preserve ? 'preserve ' : ''}dispositions`)
      continue
    }
    for (const spec of specs) {
      let archived = ''
      try {
        const disposition = preserve ? checkout.preserveDisposition(spec) : spec
        if (preserve) archived = ` (preserved ${disposition.archive_branch})`
        notes.push(checkout.reconcile(disposition) + archived)
      } catch (error) {
        notes.push(`disposition refused: ${errorMessage(error)}${archived}`)
      }
    }
  }
  let result = ''
  for (let attempt = 1; attempt <= 3; attempt++) {
    try { result = (await checkout.realign(false)).result } catch (error) { result = errorMessage(error) }
    if (!result.includes('range identity changed')) break
  }
  const suffix = notes.length ? '; ' + notes.join('; ') : ''
  const stale = JSON.parse(environment.FLEET_SYNC_STALE_DIRT || 'null')
  if (stale?.repo === repo && checkout.branch === want && /^(current$|realigned )/.test(result)) {
    try { result += await checkout.clearStale(stale) } catch (error) { result += `; stale dirt kept: ${lineError(errorMessage(error))}` }
  }
  result += suffix
  const cur = checkout.branch
  let behind: string
  let ahead: string
  let dirty: string
  try {
    const counts = checkout.counts()
    behind = counts[0]
    ahead = counts[1]
    dirty = String(lines(checkout.status()).length)
  } catch { return reportRow({ repo, want, unreached: `checkout unreadable: ${result.slice(0, 40)}` }) }
  let owners = checkout.owners()
  const receipt = checkout.salvage
  const salvage = receipt && receipt.branch.startsWith('tm/salvage-') && oid(receipt.tip) ? receipt : null
  if (salvage) owners = [...new Set([priorOwners, owners].join(',').split(',').filter(Boolean))].sort().join(',')
  let retainedTip = ''
  if (/^(current|realigned |retained unique ahead;)/.test(result) && cur === want && behind === '0' && ahead !== '0' && !salvage) {
    try {
      if (checkout.aheadCommits(checkout.up, 'HEAD').length) {
        retainedTip = checkout.head
        result = 'retained unique ahead; landing owner required' + suffix
      }
    } catch {}
  }
  reportRow({ repo, cur, want, behind, ahead, dirty, age_min: checkout.age(), owners, result,
    salvage_ref: salvage ? 'refs/heads/' + salvage.branch : '', salvage_tip: salvage?.tip || '',
    salvage_repeat: salvage?.repeat || 0, retained_tip: retainedTip })
}

function bootEpoch() {
  const boot = processRun(['sysctl', '-n', 'kern.boottime'], undefined, environment)
  const mac = /\{ sec = (\d+)/.exec(boot.stdout.toString())
  if (mac) return Number(mac[1])
  if (existsSync('/proc/stat')) return Number(/^btime (\d+)/m.exec(readFileSync('/proc/stat', 'utf8'))?.[1]) || 0
  return 0
}

function startWarmer(checkout: Checkout) {
  return checkout.warmStatCache().then(() => '', errorMessage)
}

async function salvageTree(repo: string, worktree: string, base: string, label: string, skips: string, published: boolean) {
  const checkout = new Checkout(basename(repo), 'main', '', resolve(repo))
  checkout.env.GIT_SSH_COMMAND = process.env.GIT_SSH_COMMAND
  const main = checkout.probe('rev-parse', '-q', '--verify', 'refs/remotes/origin/HEAD') ||
    checkout.probe('rev-parse', '-q', '--verify', 'refs/remotes/origin/main')
  // chaining to the last salvage tip would otherwise republish a replaced history.
  if (main) requireOk(checkout.probe('merge-base', main, base), 'unrelated archive base; retaining the tree locally')
  const common = resolve(checkout.root, checkout.gitText('rev-parse', '--git-common-dir'))
  const scratch = temp()
  const index = join(scratch, 'index')
  try {
    const tree = new Checkout(basename(repo), 'main', '', resolve(worktree))
    Object.assign(tree.env, checkout.env, { GIT_DIR: common, GIT_WORK_TREE: tree.root, GIT_INDEX_FILE: index })
    requireOk(!tree.git(['read-tree', base]).code, 'salvage base unreadable')
    const skip = existsSync(skips) ? readFileSync(skips) : Buffer.alloc(0)
    if (skip.length) requireOk(!tree.git(['update-index', '--skip-worktree', '-z', '--stdin'], { input: skip }).code, 'salvage skip list refused')
    let dirt: string
    try {
      dirt = tree.snapshot(index, `chore(salvage): preserve ${host} ${label} before worktree removal

Uncommitted source of a worktree being removed. Team Machine pushed it here before
deleting the tree; the owner lands what is still wanted.

Validation: none (preservation only)`, base)
    } catch (error) { throw new Error('salvage snapshot failed: ' + lineError(errorMessage(error))) }
    const changed = data(tree.git(['diff-tree', '-r', '--no-renames', '-z', '--name-only', base, dirt]))
    const attrs = nul(data(tree.git(['check-attr', '-z', '--stdin', 'merge'], { input: changed })))
    const kept: string[] = []
    for (let i = 0; i < attrs.length; i += 3) {
      const path = attrs[i]
      if (attrs[i + 2] === 'unset' || /(^|\/)\.build\/|(?:package-lock\.json|bun\.lockb?|yarn\.lock|pnpm-lock\.yaml|Cargo\.lock|Package\.resolved|\.lock\.json)$/.test(path)) continue
      kept.push(path)
    }
    if (published && (!kept.length || main && [...batches(kept)].every(batch =>
      !tree.git(['--literal-pathspecs', 'diff', '--quiet', main, dirt, '--', ...batch]).code))) return 'clean'
    const branch = `tm/salvage-${host}-${basename(repo)}`
    const parents = checkout.gitText('rev-list', '--parents', '-n1', dirt).split(' ').slice(1)
    const when = stamp()
    for (let attempt = 1; ; attempt++) {
      const previous = checkout.remoteTip(`refs/heads/${branch}`)
      requireOk(!previous.code, 'salvage ref lookup failed: ' + lineError(commandText(previous)))
      const prev = text(previous.stdout).split('\t')[0]
      if (prev && checkout.git(['--no-lazy-fetch', 'cat-file', '-e', `${prev}^{commit}`]).code) {
        requireOk(!checkout.fetch(prev, 120_000, { tracking: `refs/remotes/origin/${branch}` }).code, 'salvage previous tip unreadable')
      }
      const tip = checkout.commitTree(dirt + '^{tree}', [...parents, ...(prev ? [prev] : [])], `chore(salvage): preserve ${host} ${label} before worktree removal (${when})

Uncommitted source of a worktree being removed. Team Machine pushed it here before
deleting the tree; the owner lands what is still wanted. The first parent is the
commit the tree was retired from.

Validation: none (preservation only)`)
      try {
        await checkout.pushSalvage(branch, tip)
        return `${branch} ${tip}`
      } catch (error) {
        if (attempt >= 3) throw error
      }
    }
  } finally {
    rmSync(scratch, { recursive: true, force: true })
  }
}

async function boundedRefresh(cwd: string, env: Env, input: Buffer, timeout: number): Promise<Outcome> {
  const git = spawn('git', ['--literal-pathspecs', 'add', '--refresh', '--pathspec-from-file=-', '--pathspec-file-nul'],
    { cwd, env, detached: true, stdio: 'pipe' })
  const stdout: Buffer[] = []
  const stderr: Buffer[] = []
  git.stdout.on('data', chunk => stdout.push(chunk))
  git.stderr.on('data', chunk => stderr.push(chunk))
  git.stdin.on('error', () => {})
  let expired = false
  const timer = setTimeout(() => {
    expired = true
    if (git.pid) {
      try { process.kill(-git.pid, 'SIGKILL') } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== 'ESRCH') throw error
      }
    }
    git.stdout.destroy()
    git.stderr.destroy()
  }, timeout)
  try {
    const exit = new Promise<number>(resolve => {
      git.once('error', error => { stderr.push(Buffer.from(errorMessage(error))); resolve(1) })
      git.once('close', code => resolve(code ?? 1))
    })
    git.stdin.end(input)
    const code = await exit
    return { code: expired ? 124 : code, stdout: Buffer.concat(stdout), stderr: Buffer.concat(stderr) }
  } finally {
    clearTimeout(timer)
  }
}

function textWithSurrogateEscape(input: Uint8Array): string {
  let text = ''
  for (let i = 0; i < input.length;) {
    const first = input[i]
    if (first < 0x80) { text += String.fromCharCode(first); i++; continue }
    const length = first >= 0xc2 && first <= 0xdf ? 2 : first >= 0xe0 && first <= 0xef ? 3 : first >= 0xf0 && first <= 0xf4 ? 4 : 0
    if (length && i + length <= input.length) {
      try { text += decoder.decode(input.subarray(i, i + length)); i += length; continue } catch {}
    }
    text += String.fromCharCode(0xdc00 + first); i++
  }
  return text
}
function census(repo: string, branch: string) {
  const checkout = new Checkout(repo, branch, '')
  checkout.env.GIT_OPTIONAL_LOCKS = '0'
  const upstream = checkout.up
  const git = (...args: string[]) => data(checkout.git(args))
  const gitText = (...args: string[]) => textWithSurrogateEscape(git(...args)).trim()
  const records = textWithSurrogateEscape(git('status', '--porcelain=v1', '-z', '--untracked-files=all')).split('\0')
  const dirty: { status: string, path: string, from?: string }[] = []
  for (let i = 0; i < records.length && records[i]; i++) {
    const row = records[i], status = row.slice(0, 2)
    const item: { status: string, path: string, from?: string } = { status, path: row.slice(3) }
    if (status.includes('R') || status.includes('C')) item.from = records[++i]
    dirty.push(item)
  }
  const commits = lines(gitText('rev-list', '--reverse', `${upstream}..HEAD`)).map(sha => ({
    sha,
    identity: gitText('show', '-s', '--format=%an <%ae>%n%s%n%(trailers:key=Team-Machine-Session,valueonly)', sha),
    paths: lines(gitText('diff-tree', '--no-commit-id', '--name-only', '-r', sha)),
  }))
  console.log(JSON.stringify({ head: gitText('rev-parse', 'HEAD'), upstream: gitText('rev-parse', upstream), counts: gitText('rev-list', '--left-right', '--count', `${upstream}...HEAD`), dirty, commits, patch_equivalence: lines(gitText('cherry', '-v', upstream, 'HEAD')) }, null, 2).replace(/[\u007f-\uffff]/g, char => '\\u' + char.charCodeAt(0).toString(16).padStart(4, '0')))
}

function passLock() {
  const lock = join(stateDir, 'pass.lock')
  const pidFile = join(lock, 'pid')
  const acquire = async () => {
    for (let attempt = 0; ; attempt++) {
      try { mkdirSync(lock); break } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error
        if (attempt < 30) { await sleep(2000); continue }
        let holder = 0
        try { holder = Number(readFileSync(pidFile, 'utf8').trim()) } catch {}
        let live = false
        if (Number.isSafeInteger(holder) && holder > 0) {
          try { process.kill(holder, 0); live = true } catch {}
        }
        if (live && Date.now() - statSync(lock).mtimeMs < 21 * 60_000) throw new Error(`fleet-sync pass already running on ${host} (pid ${holder})`)
        rmSync(lock, { recursive: true, force: true })
        mkdirSync(lock)
        break
      }
    }
    writeFileSync(pidFile, `${process.pid}\n`)
    return () => {
      if (existsSync(pidFile) && Number(readFileSync(pidFile, 'utf8')) === process.pid) rmSync(lock, { recursive: true, force: true })
    }
  }
  return acquire()
}

async function fastForward(checkouts: Checkout[]) {
  let code = 0
  for (const checkout of checkouts) {
    const { repo } = checkout
    if (!present(checkout) || reportOnly(checkout)) { console.log(`${repo} skipped`); continue }
    try { checkout.setSsh() } catch (error) { console.error(`${repo} ${errorMessage(error)}`); code = 1; continue }
    if (checkout.checkStatCache()) { console.log(`${repo} left to the full pass: stat cache warming pending`); continue }
    const owners = checkout.owners()
    try {
      const outcome = await checkout.realign(true)
      if (outcome.code) { console.error(`${repo} ${outcome.result}`); code = 1 }
      else console.log(`${repo} ${outcome.result}`)
    } catch (error) {
      console.error(`${repo} ${errorMessage(error)}`)
      code = 1
    }
    const receipt = checkout.salvage
    if (receipt) reportRow({ repo, owners, salvage_ref: 'refs/heads/' + receipt.branch, salvage_tip: receipt.tip, salvage_repeat: receipt.repeat })
  }
  return code
}

async function main(args: string[]) {
  const [mode] = args
  const targets: Target[] = []
  mkdirSync(stateDir, { recursive: true })
  if (mode === '--census') {
    requireOk(args.length === 3, 'usage: fleet-sync-realign.ts --census <repo> <branch>')
    census(args[1], args[2])
    return 0
  }
  if (mode === '--salvage-tree') {
    requireOk(args.length === 7 && ['published', 'unpublished'].includes(args[6]), 'usage: fleet-sync-realign.ts --salvage-tree <repo> <tree> <base> <label> <skips> <published|unpublished>')
    console.log(await salvageTree(args[1], args[2], args[3], args[4], args[5], args[6] === 'published'))
    return 0
  }
  if (mode === '--warm-stat-cache') {
    requireOk(args.length === 2, 'usage: fleet-sync-realign.ts --warm-stat-cache <repo>')
    const checkout = new Checkout(args[1], 'main', '')
    requireOk(present(checkout), `absent: ${args[1]}`)
    const note = await checkout.warmStatCache()
    if (note) console.log(note)
    return 0
  }
  const fast = mode === '--fast-forward'
  if (!fast && args.length <= 2) {
    requireOk(mode, 'fleet-sync-realign.ts: missing repository')
    targets.push([mode, args[1] || 'main', ''])
  } else {
    for (let i = fast ? 1 : 0; i + 2 < args.length; i += 3) targets.push([args[i], args[i + 1], args[i + 2]])
  }
  const checkouts = targets.map(target => new Checkout(...target))
  let unlock: () => void
  try { unlock = await passLock() } catch (error) { console.error(errorMessage(error)); return 75 }
  try {
    if (fast) return await fastForward(checkouts)
    const warmers: (() => Promise<void>)[] = []
    for (const checkout of checkouts) await report(checkout, warmers)
    for (const wait of warmers) await wait()
  } finally {
    unlock()
  }
  return 0
}

if (import.meta.main) {
  const args = process.argv.slice(2)
  try {
    process.exitCode = await main(args)
  } catch (error) {
    const usageMode = args[0] === '--warm-stat-cache' || args[0] === '--census' && args.length !== 3
    const print = usageMode ? console.log : console.error
    print(errorMessage(error))
    process.exitCode = 1
  }
}
