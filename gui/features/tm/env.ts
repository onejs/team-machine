type ExpoPublicEnvKey =
  | 'EXPO_PUBLIC_TM_NATIVE_ZERO'
  | 'EXPO_PUBLIC_TM_CONFORMANCE_BUILD'
  | 'EXPO_PUBLIC_TM_CONFORMANCE_SCENARIO'
  | 'EXPO_PUBLIC_TM_FIXED_NOW'
  | 'EXPO_PUBLIC_TM_FIXTURE'
  | 'EXPO_PUBLIC_TM_FIXTURE_ONLY'
  | 'EXPO_PUBLIC_TM_FIXTURE_ROWS'
  | 'EXPO_PUBLIC_TM_PERF_LIVE'
  | 'EXPO_PUBLIC_TM_PERF_MESSAGE_COUNT'
  | 'EXPO_PUBLIC_TM_PERF_SESSION_COUNT'
  | 'EXPO_PUBLIC_TM_URL'

export type TeamMachineEnvKey =
  | 'ONE_PUBLIC_TM_DEMO'
  | 'ONE_PUBLIC_TM_SHOWCASE'
  | 'VITE_TM_NATIVE_ZERO'
  | 'TM_CONFORMANCE_BUILD'
  | 'TM_CONFORMANCE_SCENARIO'
  | 'TM_FIXED_NOW'
  | 'TM_FIXTURE'
  | 'TM_FIXTURE_ONLY'
  | 'TM_FIXTURE_ROWS'
  | 'TM_PERF_LIVE'
  | 'TM_PERF_MESSAGE_COUNT'
  | 'TM_PERF_SESSION_COUNT'
  | 'TM_URL'
  | 'EXPO_OS'
  | 'VITE_TM_CONFORMANCE_BUILD'
  | 'VITE_TM_CONFORMANCE_SCENARIO'
  | 'VITE_TM_FIXED_NOW'
  | 'VITE_TM_FIXTURE'
  | 'VITE_TM_FIXTURE_ONLY'
  | 'VITE_TM_FIXTURE_ROWS'
  | 'VITE_TM_PERF_LIVE'
  | 'VITE_TM_PERF_MESSAGE_COUNT'
  | 'VITE_TM_PERF_SESSION_COUNT'
  | 'VITE_TM_URL'

export function isFixtureLaunch() {
  return import.meta.env.VITE_TM_FIXTURE_ONLY === '1' || !!import.meta.env.VITE_TM_CONFORMANCE_BUILD
}

export const MAC_SHOWCASE = import.meta.env.ONE_PUBLIC_TM_SHOWCASE === '1'

function expoPublicEnv(key: ExpoPublicEnvKey) {
  if (typeof process === 'undefined') return undefined
  return (process.env as Record<string, string | undefined>)[key]
}

export function envValue(key: TeamMachineEnvKey) {
  switch (key) {
    case 'ONE_PUBLIC_TM_DEMO':
      return import.meta.env.ONE_PUBLIC_TM_DEMO
    case 'ONE_PUBLIC_TM_SHOWCASE':
      return import.meta.env.ONE_PUBLIC_TM_SHOWCASE
    case 'VITE_TM_NATIVE_ZERO':
      return import.meta.env.VITE_TM_NATIVE_ZERO || expoPublicEnv('EXPO_PUBLIC_TM_NATIVE_ZERO')
    case 'VITE_TM_CONFORMANCE_BUILD':
      return (
        import.meta.env.VITE_TM_CONFORMANCE_BUILD ||
        expoPublicEnv('EXPO_PUBLIC_TM_CONFORMANCE_BUILD')
      )
    case 'TM_CONFORMANCE_BUILD':
      return typeof process !== 'undefined' ? process.env.TM_CONFORMANCE_BUILD : undefined
    case 'VITE_TM_CONFORMANCE_SCENARIO':
      return (
        import.meta.env.VITE_TM_CONFORMANCE_SCENARIO ||
        expoPublicEnv('EXPO_PUBLIC_TM_CONFORMANCE_SCENARIO')
      )
    case 'TM_CONFORMANCE_SCENARIO':
      return typeof process !== 'undefined' ? process.env.TM_CONFORMANCE_SCENARIO : undefined
    case 'VITE_TM_URL':
      return (
        import.meta.env.VITE_TM_URL ||
        expoPublicEnv('EXPO_PUBLIC_TM_URL')
      )
    case 'TM_URL':
      return typeof process !== 'undefined' ? process.env.TM_URL : undefined
    case 'VITE_TM_FIXTURE':
      return (
        import.meta.env.VITE_TM_FIXTURE ||
        expoPublicEnv('EXPO_PUBLIC_TM_FIXTURE')
      )
    case 'TM_FIXTURE':
      return typeof process !== 'undefined' ? process.env.TM_FIXTURE : undefined
    case 'VITE_TM_FIXTURE_ONLY':
      return (
        import.meta.env.VITE_TM_FIXTURE_ONLY ||
        expoPublicEnv('EXPO_PUBLIC_TM_FIXTURE_ONLY')
      )
    case 'TM_FIXTURE_ONLY':
      return typeof process !== 'undefined' ? process.env.TM_FIXTURE_ONLY : undefined
    case 'VITE_TM_FIXTURE_ROWS':
      return (
        import.meta.env.VITE_TM_FIXTURE_ROWS ||
        expoPublicEnv('EXPO_PUBLIC_TM_FIXTURE_ROWS')
      )
    case 'TM_FIXTURE_ROWS':
      return typeof process !== 'undefined' ? process.env.TM_FIXTURE_ROWS : undefined
    case 'VITE_TM_PERF_LIVE':
      return (
        import.meta.env.VITE_TM_PERF_LIVE ||
        expoPublicEnv('EXPO_PUBLIC_TM_PERF_LIVE')
      )
    case 'TM_PERF_LIVE':
      return typeof process !== 'undefined' ? process.env.TM_PERF_LIVE : undefined
    case 'VITE_TM_PERF_MESSAGE_COUNT':
      return (
        import.meta.env.VITE_TM_PERF_MESSAGE_COUNT ||
        expoPublicEnv('EXPO_PUBLIC_TM_PERF_MESSAGE_COUNT')
      )
    case 'TM_PERF_MESSAGE_COUNT':
      return typeof process !== 'undefined' ? process.env.TM_PERF_MESSAGE_COUNT : undefined
    case 'VITE_TM_PERF_SESSION_COUNT':
      return (
        import.meta.env.VITE_TM_PERF_SESSION_COUNT ||
        expoPublicEnv('EXPO_PUBLIC_TM_PERF_SESSION_COUNT')
      )
    case 'TM_PERF_SESSION_COUNT':
      return typeof process !== 'undefined' ? process.env.TM_PERF_SESSION_COUNT : undefined
    case 'VITE_TM_FIXED_NOW':
      return (
        import.meta.env.VITE_TM_FIXED_NOW ||
        expoPublicEnv('EXPO_PUBLIC_TM_FIXED_NOW')
      )
    case 'TM_FIXED_NOW':
      return typeof process !== 'undefined' ? process.env.TM_FIXED_NOW : undefined
    case 'EXPO_OS':
      return typeof process !== 'undefined' ? process.env.EXPO_OS : undefined
  }
}
