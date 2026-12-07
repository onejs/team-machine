import { expect, test } from 'bun:test'

import {
  conformanceLaunchPhaseBehavior,
  conformanceLaunchPhaseMarkerId,
  parseConformanceLaunchPhase,
} from './conformanceLaunchPhase'

test('launch phase accepts only the three named B01 lifecycle phases', () => {
  expect(parseConformanceLaunchPhase('native-splash')).toBe('native-splash')
  expect(parseConformanceLaunchPhase('first-complete-frame')).toBe('first-complete-frame')
  expect(parseConformanceLaunchPhase('settled-frame')).toBe('settled-frame')
  expect(parseConformanceLaunchPhase('overview')).toBeUndefined()
  expect(parseConformanceLaunchPhase(' settled-frame ')).toBeUndefined()
  expect(parseConformanceLaunchPhase(undefined)).toBeUndefined()
})

test('launch phase exposes one phase-specific semantic endpoint', () => {
  expect(conformanceLaunchPhaseMarkerId('native-splash')).toBe('launch-phase-native-splash')
  expect(conformanceLaunchPhaseMarkerId('first-complete-frame')).toBe(
    'launch-phase-first-complete-frame',
  )
  expect(conformanceLaunchPhaseMarkerId('settled-frame')).toBe('launch-phase-settled-frame')
})

test('launch phase holds the named lifecycle boundary', () => {
  expect(conformanceLaunchPhaseBehavior('native-splash')).toEqual({
    holdNativeSplash: true,
    waitForInteractions: false,
    reactMarker: 'native-splash',
  })
  expect(conformanceLaunchPhaseBehavior('first-complete-frame')).toEqual({
    holdNativeSplash: false,
    waitForInteractions: false,
    reactMarker: 'first-complete-frame',
  })
  expect(conformanceLaunchPhaseBehavior('settled-frame')).toEqual({
    holdNativeSplash: false,
    waitForInteractions: true,
    reactMarker: 'settled-frame',
  })
  expect(conformanceLaunchPhaseBehavior(undefined)).toEqual({
    holdNativeSplash: false,
    waitForInteractions: false,
    reactMarker: undefined,
  })
})
