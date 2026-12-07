export const CONFORMANCE_LAUNCH_PHASES = [
  'native-splash',
  'first-complete-frame',
  'settled-frame',
] as const

export type ConformanceLaunchPhase = typeof CONFORMANCE_LAUNCH_PHASES[number]

declare global {
  var __TEAM_MACHINE_CONFORMANCE_LAUNCH_PHASE__: ConformanceLaunchPhase | undefined
}

export function parseConformanceLaunchPhase(value: unknown): ConformanceLaunchPhase | undefined {
  if (
    value === 'native-splash'
    || value === 'first-complete-frame'
    || value === 'settled-frame'
  ) {
    return value
  }
  return undefined
}

export function configureConformanceLaunchPhase(value: unknown): void {
  globalThis.__TEAM_MACHINE_CONFORMANCE_LAUNCH_PHASE__ = parseConformanceLaunchPhase(value)
}

export function configuredConformanceLaunchPhase(): ConformanceLaunchPhase | undefined {
  return globalThis.__TEAM_MACHINE_CONFORMANCE_LAUNCH_PHASE__
}

export function conformanceLaunchPhaseMarkerId(phase: ConformanceLaunchPhase): string {
  return `launch-phase-${phase}`
}

export function conformanceLaunchPhaseBehavior(phase: ConformanceLaunchPhase | undefined): {
  holdNativeSplash: boolean
  waitForInteractions: boolean
  reactMarker: ConformanceLaunchPhase | undefined
} {
  switch (phase) {
    case 'native-splash':
      return {
        holdNativeSplash: true,
        waitForInteractions: false,
        reactMarker: 'native-splash',
      }
    case 'first-complete-frame':
      return {
        holdNativeSplash: false,
        waitForInteractions: false,
        reactMarker: 'first-complete-frame',
      }
    case 'settled-frame':
      return {
        holdNativeSplash: false,
        waitForInteractions: true,
        reactMarker: 'settled-frame',
      }
    default:
      return { holdNativeSplash: false, waitForInteractions: false, reactMarker: undefined }
  }
}
