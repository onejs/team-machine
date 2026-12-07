import { describe, expect, test } from 'bun:test'
import { join } from 'node:path'

const ENTRY = join(import.meta.dir, '..', 'service-settle.ts')

async function runSettleCase(stub: string, timeoutMs = 8000): Promise<{ code: number | null; ms: number }> {
  const script = [
    `import { settleServiceRuntime } from ${JSON.stringify(ENTRY)}`,
    `await settleServiceRuntime(${stub})`,
  ].join('\n')
  const started = Date.now()
  const child = Bun.spawn(['bun', '-e', script], { stdout: 'ignore', stderr: 'ignore' })
  const winner = await Promise.race([
    child.exited.then((code) => ({ code, timedOut: false as const })),
    Bun.sleep(timeoutMs).then(() => ({ code: null, timedOut: true as const })),
  ])
  if (winner.timedOut) child.kill()
  return { code: winner.code, ms: Date.now() - started }
}

describe('settleServiceRuntime', () => {
  test('a settled bridge with dangling handles still exits 0', async () => {
    const { code, ms } = await runSettleCase('async () => { setInterval(() => {}, 1000) }')
    expect(code).toBe(0)
    expect(ms).toBeLessThan(8000)
  }, 10000)

  test('a throwing bridge exits 1', async () => {
    const { code } = await runSettleCase('async () => { throw new Error("boom") }')
    expect(code).toBe(1)
  }, 10000)
})
