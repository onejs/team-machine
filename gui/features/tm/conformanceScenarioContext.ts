// Platform-neutral half of the conformance scenario boundary: the context and its
// hooks. Kept out of ConformanceScenarioBoundary.tsx because that file pulls
// react-native, expo, and reanimated, and headless consumers (zeroClient, and the
// bun tests that import it) must not drag the native surface in to read a scenario.
import { createContext, useContext } from 'react'

import type { ConformanceScenario } from './conformanceScenario'
import { useLiveFixtureRows } from './fixtureLive'
import { getFixtureRows } from './storeConfig'

export const ConformanceScenarioContext = createContext<ConformanceScenario | null>(null)

export function useConformanceScenario(): ConformanceScenario | null {
  return useContext(ConformanceScenarioContext)
}

export function useFixtureRows() {
  const liveRows = useLiveFixtureRows()
  return useConformanceScenario()?.core.rows ?? liveRows ?? getFixtureRows()
}
