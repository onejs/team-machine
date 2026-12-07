import type { HookScript } from 'team-machine'
import { spawnSync } from 'node:child_process'
import { existsSync, readFileSync, unlinkSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

/**
 * Run `tm account login-audit` and emit output only when the report differs
 * from the previous run on this machine, so unchanged issues alert once.
 */
export default (({ ctx }) => {
  const lastPath = join(ctx.stateDir, 'login-audit.last')
  const run = spawnSync('tm', ['account', 'login-audit'], {
    cwd: ctx.cwd,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  const report = `${run.stdout ?? ''}${run.stderr ?? ''}`.trim()

  let output: string | undefined
  if (!report) {
    if (existsSync(lastPath)) unlinkSync(lastPath)
  } else if (!existsSync(lastPath) || readFileSync(lastPath, 'utf8') !== report) {
    writeFileSync(lastPath, report)
    output = report
  }

  if (run.status !== 0) {
    throw new Error(output || report || `tm account login-audit exited ${run.status ?? 1}`)
  }
  return output ? { output } : undefined
}) satisfies HookScript
