import { execFileSync } from 'node:child_process'
import { realpathSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { FIXTURE_OPENED_MS } from '../tests/phoneChat.frames'

// the phone chat guard runs both layers against the release's One checkout.
const [runtimePath, ...extra] = process.argv.slice(2)
if (extra.length) throw new Error('Run test-phone-chat.ts [One Stage runtime]')
if (!process.env.ONE_V3_ROOT) throw new Error('Set ONE_V3_ROOT to the One checkout')
const gui = resolve(import.meta.dirname, '..')
const framework = realpathSync(process.env.ONE_V3_ROOT)
const cache = join(framework, 'scripts/ops/one-v3-release/test-runtime-cache.ts')
// cold artifact preparation uses the same source-addressed cache as One's CI.
const stageKey = runtimePath ? '' : execFileSync(process.execPath, [
  '--no-env-file', cache, 'prepare', 'stage',
], { cwd: framework, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }).trim()
const deadline = performance.now() + 175_000
function run(args: string[], env: Record<string, string> = {}, capture = false) {
  const remaining = Math.floor(deadline - performance.now())
  if (remaining <= 0) throw new Error('The phone chat guard exceeded its time budget')
  return execFileSync(process.execPath, ['--no-env-file', ...args], {
    cwd: gui,
    stdio: ['inherit', capture ? 'pipe' : 'inherit', 'inherit'],
    encoding: 'utf8',
    timeout: remaining,
    env: { ...process.env, ...env, ONE_V3_ROOT: framework },
  })
}

const runtime = realpathSync(runtimePath ?? run([cache, 'restore', 'stage', stageKey], {}, true).trim())
const tests = [join(framework, 'packages/one-v3/bin/one.js'), 'test', 'tests/phoneChat.one.test.ts']
const fixture = {
  TM_FIXTURE_ONLY: '1',
  VITE_TM_FIXTURE_ONLY: '1',
  VITE_TM_PROFILE_TELEMETRY: '0',
  VITE_TM_FIXED_NOW: String(FIXTURE_OPENED_MS),
}
// the row fixture records Honolulu time, while the formatter uses the local timezone.
run(['interface/tm/mobile/phoneChatRows.test.ts'], { ONE_PLATFORM: 'ios', TZ: 'Pacific/Honolulu', VITE_TM_FIXED_NOW: fixture.VITE_TM_FIXED_NOW })
run([...tests, '--platform', 'ios', '--runtime', runtime], {
  ...fixture,
  TM_ONE_STANDALONE_IOS: '1',
  TM_IOS_DEV_SIMULATOR: '1',
  TM_IOS_DIRECT_INSTALL: '0',
})
run([...tests, '--target', 'web'], fixture)
