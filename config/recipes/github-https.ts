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
  for (const path of candidates) {
    try {
      accessSync(path, fsConstants.X_OK)
      return path
    } catch {
      // keep searching
    }
  }
  return null
}

/**
 * Route GitHub SSH remotes over HTTPS using the host's existing `gh` login.
 * Creates no credentials and does nothing when `gh` is absent or signed out.
 */
export default (() => {
  const gh = findGh()
  if (!gh) return
  if (spawnSync(gh, ['auth', 'status'], { stdio: 'ignore' }).status !== 0) return
  spawnSync(gh, ['auth', 'setup-git'], { stdio: 'ignore' })
  const cfg = spawnSync(
    'git',
    ['config', '--global', 'url.https://github.com/.insteadOf', 'git@github.com:'],
    { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] },
  )
  if (cfg.status !== 0) {
    throw new Error((cfg.stderr || cfg.stdout || 'git config failed').trim())
  }
})
