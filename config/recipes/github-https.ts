import { spawnSync } from 'node:child_process'
import { accessSync, constants as fsConstants } from 'node:fs'
import { delimiter, join } from 'node:path'

function findGh(): string | null {
  const candidates = [
    ...(process.env.PATH ?? '')
      .split(delimiter)
      .filter(Boolean)
      .map((dir) => join(dir, 'gh')),
    '/opt/homebrew/bin/gh',
    '/usr/local/bin/gh',
  ]
  return candidates.find(executable) ?? null
}

function executable(path: string): boolean {
  try {
    accessSync(path, fsConstants.X_OK)
    return true
  } catch {
    return false
  }
}

/**
 * Route GitHub SSH remotes over HTTPS using the host's existing `gh` login.
 * Creates no credentials and does nothing when `gh` is absent or signed out.
 */
export default (() => {
  const gh = findGh()
  if (!gh) return
  if (spawnSync(gh, ['auth', 'status'], { stdio: 'ignore' }).status !== 0) return
  // `setup-git` empties the helper list and adds `gh` in a second write, and git
  // reading between the two has no credentials, so only run it when `gh` is missing.
  const helpers = spawnSync(
    'git',
    ['config', '--global', '--get-all', 'credential.https://github.com.helper'],
    { encoding: 'utf8' },
  )
  const configured = helpers.stdout?.match(/^!'?(.+?)'? auth git-credential$/m)?.[1]
  if (!configured || !executable(configured)) {
    spawnSync(gh, ['auth', 'setup-git'], { stdio: 'ignore' })
  }
  const cfg = spawnSync(
    'git',
    ['config', '--global', 'url.https://github.com/.insteadOf', 'git@github.com:'],
    { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] },
  )
  if (cfg.status !== 0) {
    throw new Error((cfg.stderr || cfg.stdout || 'git config failed').trim())
  }
})
