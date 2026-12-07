import { resolveLaunchOptions } from './playwright-launch.ts'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`PW_LAUNCH_FAIL ${message}`)
    process.exit(1)
  }
}

const envHad = process.env.TM_PW_NO_SANDBOX
delete process.env.TM_PW_NO_SANDBOX

// sandbox on by default
assert(resolveLaunchOptions().chromiumSandbox === true, 'sandbox defaults on')
assert(
  resolveLaunchOptions({ args: ['--use-fake-ui-for-media-stream'] }).chromiumSandbox === true,
  'sandbox stays on with custom args'
)

// a caller-supplied sandbox flag wins over the default
assert(
  resolveLaunchOptions({ chromiumSandbox: false }).chromiumSandbox === false,
  'explicit chromiumSandbox:false wins'
)

// --no-sandbox never reaches the browser: it would silently undo the default
{
  const resolved = resolveLaunchOptions({ args: ['--no-sandbox', '--mute-audio'] })
  assert(!resolved.args.includes('--no-sandbox'), 'strips --no-sandbox')
  assert(resolved.args.includes('--mute-audio'), 'keeps other args')
  assert(resolved.chromiumSandbox === true, 'sandbox on after stripping --no-sandbox')
}

// env escape hatch for environments without userns (rootful linux CI)
process.env.TM_PW_NO_SANDBOX = '1'
assert(resolveLaunchOptions().chromiumSandbox === false, 'TM_PW_NO_SANDBOX=1 disables default')
assert(
  resolveLaunchOptions({ chromiumSandbox: true }).chromiumSandbox === true,
  'explicit chromiumSandbox:true wins over env opt-out'
)
if (envHad === undefined) delete process.env.TM_PW_NO_SANDBOX
else process.env.TM_PW_NO_SANDBOX = envHad

console.log(`PW_LAUNCH_PASS ${cases} cases`)
