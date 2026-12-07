#!/usr/bin/env bun
import { spawnSync } from 'node:child_process'
import { watch, type FSWatcher } from 'node:fs'
import { join } from 'node:path'
import { parseArgs } from 'node:util'

async function watchTask(): Promise<number> {
  const { positionals, values } = parseArgs({
    options: {
      repo: { type: 'string' },
      after: { type: 'string', default: '0' },
      'initial-claimer': { type: 'string' },
    },
    allowPositionals: true,
  })
  const [task] = positionals
  const repo = values.repo
  const after = Number(values.after)
  if (!task || positionals.length !== 1 || !repo || !/^-?\d+$/.test(values.after!) || !Number.isSafeInteger(after)) {
    throw Error('usage: git-task.ts <task-id> --repo <checkout> [--after <updated-at>] [--initial-claimer <session>]')
  }

  const execute = (argv: string[], timeout?: number) =>
    spawnSync(argv[0]!, argv.slice(1), { cwd: repo, encoding: 'utf8', timeout })
  const common = execute(['git', 'rev-parse', '--path-format=absolute', '--git-common-dir'])
  if (common.error) throw common.error
  if (common.status !== 0) {
    process.stderr.write(common.stderr)
    return common.status ?? 1
  }
  const gitDir = common.stdout.trim()
  const reference = 'refs/team-machine/tasks/' + task
  function version(): string {
    const result = execute(['git', 'rev-parse', '--verify', '--quiet', reference])
    if (result.error) throw result.error
    if (result.status !== 0 && result.status !== 1) {
      throw Error(result.stderr.trim() || 'could not read the task Git reference')
    }
    return result.stdout.trim()
  }

  let previousClaimer = values['initial-claimer']
  let previousStatus: string | undefined
  let previousVersion: string | undefined
  while (true) {
    const watchers: FSWatcher[] = []
    const changed = Promise.withResolvers<void>()
    let watchError: Error | undefined
    try {
      // arm the ancestors first so loose ref recreation and packed-refs replacement both wake us.
      for (const relative of ['', 'refs', 'refs/team-machine', 'refs/team-machine/tasks']) {
        try {
          const watcher = watch(join(gitDir, relative), () => changed.resolve())
          watcher.on('error', (error: Error) => {
            watchError = error
            changed.resolve()
          })
          watchers.push(watcher)
        } catch (error) {
          if (!relative || (error as NodeJS.ErrnoException).code !== 'ENOENT') throw error
        }
      }

      const before = version()
      if (!before || before !== previousVersion) {
        const result = execute(['tm', 'task', 'show', task, '--json', '--no-notes'], 45_000)
        if ((result.error as NodeJS.ErrnoException | undefined)?.code === 'ETIMEDOUT') {
          console.log(`${task}: task read timed out, retrying`)
          continue
        }
        if (result.error) throw result.error
        if (result.status !== 0) {
          process.stderr.write(result.stderr)
          return result.status ?? 1
        }
        const record = JSON.parse(result.stdout)
        if (record.id !== task) throw Error('task read returned a different identity')
        if (record.backend !== 'git') throw Error('task does not use the watched Git lane')
        const status: string = record.status
        if (status !== previousStatus) console.log(`${task}: ${status}`)
        if (status === 'done' || status === 'blocked') {
          if (record.updated_at <= after) return 80
          console.log(JSON.stringify({ task, status, commits: record.commits ?? [] }))
          return 0
        }
        if (status === 'canceled') throw Error('task canceled without completing the condition')
        if (previousClaimer && !record.claimed_by) {
          console.log(JSON.stringify({ task, status, released_by: previousClaimer }))
          return 0
        }
        previousStatus = status
        previousClaimer = record.claimed_by
        previousVersion = before
        if (version() !== before) continue
      }
      await changed.promise
      if (watchError) throw watchError
    } finally {
      for (const watcher of watchers) watcher.close()
    }
  }
}

try {
  process.exitCode = await watchTask()
} catch (error) {
  console.error(error instanceof Error ? error.message : error)
  process.exitCode = 1
}
