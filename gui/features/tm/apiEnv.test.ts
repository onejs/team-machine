import { envValue } from './env'

let failures = 0

function check(name: string, pass: boolean, detail?: unknown) {
  if (pass) {
    console.log(`ok   ${name}`)
    return
  }
  failures += 1
  console.error(`FAIL ${name}`, detail ?? '')
}

const previousFixtureOnly = process.env.EXPO_PUBLIC_TM_FIXTURE_ONLY
const previousUrl = process.env.EXPO_PUBLIC_TM_URL
const previousConformanceBuild = process.env.EXPO_PUBLIC_TM_CONFORMANCE_BUILD
const previousConformanceScenario = process.env.EXPO_PUBLIC_TM_CONFORMANCE_SCENARIO
const previousPerfSessionCount = process.env.EXPO_PUBLIC_TM_PERF_SESSION_COUNT

try {
  process.env.EXPO_PUBLIC_TM_FIXTURE_ONLY = '1'
  process.env.EXPO_PUBLIC_TM_URL = 'http://fixture.local:7777'
  process.env.EXPO_PUBLIC_TM_CONFORMANCE_BUILD = 'abc123'
  process.env.EXPO_PUBLIC_TM_CONFORMANCE_SCENARIO = 'core-empty'
  process.env.EXPO_PUBLIC_TM_PERF_SESSION_COUNT = '400'

  check(
    'expo public fixture-only env is visible through vite key',
    envValue('VITE_TM_FIXTURE_ONLY') === '1',
    envValue('VITE_TM_FIXTURE_ONLY')
  )
  check(
    'expo public url env is visible through vite key',
    envValue('VITE_TM_URL') === 'http://fixture.local:7777',
    envValue('VITE_TM_URL')
  )
  check(
    'expo public conformance build env is visible through vite key',
    envValue('VITE_TM_CONFORMANCE_BUILD') === 'abc123',
    envValue('VITE_TM_CONFORMANCE_BUILD')
  )
  check(
    'expo public conformance scenario env is visible through vite key',
    envValue('VITE_TM_CONFORMANCE_SCENARIO') === 'core-empty',
    envValue('VITE_TM_CONFORMANCE_SCENARIO')
  )
  check(
    'expo public perf session count is visible through vite key',
    envValue('VITE_TM_PERF_SESSION_COUNT') === '400',
    envValue('VITE_TM_PERF_SESSION_COUNT')
  )
} finally {
  if (previousFixtureOnly === undefined) delete process.env.EXPO_PUBLIC_TM_FIXTURE_ONLY
  else process.env.EXPO_PUBLIC_TM_FIXTURE_ONLY = previousFixtureOnly
  if (previousUrl === undefined) delete process.env.EXPO_PUBLIC_TM_URL
  else process.env.EXPO_PUBLIC_TM_URL = previousUrl
  if (previousConformanceBuild === undefined) delete process.env.EXPO_PUBLIC_TM_CONFORMANCE_BUILD
  else process.env.EXPO_PUBLIC_TM_CONFORMANCE_BUILD = previousConformanceBuild
  if (previousConformanceScenario === undefined) {
    delete process.env.EXPO_PUBLIC_TM_CONFORMANCE_SCENARIO
  } else process.env.EXPO_PUBLIC_TM_CONFORMANCE_SCENARIO = previousConformanceScenario
  if (previousPerfSessionCount === undefined) {
    delete process.env.EXPO_PUBLIC_TM_PERF_SESSION_COUNT
  } else process.env.EXPO_PUBLIC_TM_PERF_SESSION_COUNT = previousPerfSessionCount
}

if (failures) {
  console.error(`${failures} failure(s)`)
  process.exit(1)
}

console.log('apiEnv.test passed')
