import { execFileSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readdirSync, renameSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import { parseArgs } from 'node:util'

const args = process.argv.slice(2)
const { values } = parseArgs({ args, strict: false, options: { 'app-repo': { type: 'string' } } })
const repo = values['app-repo']
if (!repo) throw new Error('specify --app-repo')

const env = { ...process.env, GIT_TERMINAL_PROMPT: '0' }
const git = (args: string[]) => execFileSync('git', args, { cwd: repo, encoding: 'utf8', env, timeout: 45_000 }).trim()
const ref = 'refs/team-machine/phone-updater/main'
git(['fetch', '--quiet', '--no-tags', '--no-write-fetch-head', '--no-auto-maintenance', '--refmap=', 'origin', `refs/heads/main:${ref}`])
const revision = git(['rev-parse', '--verify', `${ref}^{commit}`])
const tree = git(['rev-parse', '--verify', `${revision}:gui/scripts`])
const cache = join(import.meta.dir, 'scripts')
const snapshot = join(cache, tree)
if (!existsSync(snapshot)) {
  mkdirSync(cache, { recursive: true, mode: 0o700 })
  const staging = mkdtempSync(join(cache, '.incoming-'))
  try {
    const archive = Bun.spawn(['git', 'archive', '--format=tar', tree], { cwd: repo, env, stdout: 'pipe', stderr: 'inherit' })
    const extract = Bun.spawn(['tar', '-xf', '-', '-C', staging], { stdin: archive.stdout, stderr: 'inherit' })
    const [archived, extracted] = await Promise.all([archive.exited, extract.exited])
    if (archived || extracted || !existsSync(join(staging, 'ios-v3-watch.ts'))) {
      throw new Error(`could not extract phone updater scripts from Team Machine ${revision} (git ${archived}, tar ${extracted})`)
    }
    renameSync(staging, snapshot)
  } finally {
    rmSync(staging, { recursive: true, force: true })
  }
  for (const old of readdirSync(cache)) {
    if (old !== tree && /^(?:[0-9a-f]{40}|\.incoming-\w+)$/.test(old)) {
      rmSync(join(cache, old), { recursive: true, force: true })
    }
  }
}

const updater = Bun.spawn([process.execPath, '--no-env-file', join(snapshot, 'ios-v3-watch.ts'), ...args], {
  env: { ...env, TM_PHONE_UPDATER_REVISION: revision },
  stdin: 'inherit', stdout: 'inherit', stderr: 'inherit',
})
process.exit(await updater.exited)
