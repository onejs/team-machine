import { closeSync, fsyncSync, openSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { randomUUID } from 'node:crypto'
import { join } from 'node:path'

export function writeAtomicPrivate(path: string, bytes: Buffer): void {
  const tmp = `${path}.${randomUUID()}.tmp`
  const fd = openSync(tmp, 'wx', 0o600)
  try {
    try {
      writeFileSync(fd, bytes)
      fsyncSync(fd)
    } finally {
      closeSync(fd)
    }
    renameSync(tmp, path)
  } finally {
    rmSync(tmp, { force: true })
  }
}

function readObject(path: string, recoverInvalid = false): Record<string, unknown> {
  try {
    const value: unknown = JSON.parse(readFileSync(path, 'utf8'))
    return value && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : {}
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT' || (recoverInvalid && error instanceof SyntaxError)) return {}
    throw error
  }
}

function pick(value: unknown, keys: string[]): Record<string, unknown> {
  if (!value || typeof value !== 'object') return {}
  return Object.fromEntries(Object.entries(value).filter(([key]) => keys.includes(key)))
}

export default function prepareIsolatedHome({ source, target, cwd }: { source: string; target: string; cwd: string }) {
  const config = readObject(source)
  const project = config.projects && typeof config.projects === 'object' && Object.hasOwn(config.projects, cwd)
    ? (config.projects as Record<string, unknown>)[cwd] : undefined
  const trust = { hasTrustDialogAccepted: true }
  const minimal = {
    ...pick(config, ['oauthAccount', 'userID', 'hasCompletedOnboarding', 'lastOnboardingVersion', 'claudeCodeFirstTokenDate']),
    projects: {
      [target]: trust,
      [cwd]: {
        ...pick(project, ['allowedTools', 'disabledMcpjsonServers', 'enabledMcpjsonServers', 'exampleFiles',
          'exampleFilesGeneratedAt', 'hasClaudeMdExternalIncludesApproved', 'hasClaudeMdExternalIncludesWarningShown',
          'mcpContextUris', 'mcpServers', 'projectOnboardingSeenCount']),
        ...trust,
      },
    },
  }
  const settingsPath = join(target, 'settings.json')
  const settings = readObject(settingsPath, true)
  if (settings.tui !== 'default' || settings.skipDangerousModePermissionPrompt !== true) {
    writeAtomicPrivate(settingsPath, Buffer.from(JSON.stringify({ ...settings, tui: 'default', skipDangerousModePermissionPrompt: true })))
  }
  writeAtomicPrivate(join(target, '.claude.json'), Buffer.from(JSON.stringify(minimal)))
  return null
}
