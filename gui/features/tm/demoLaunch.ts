import { envValue } from './env'
import { frozenDemo } from './frozenDemo'
import { getConformanceScenario } from './conformanceScenario'
import { getBrowserLocation } from './browserLocation'
import { storedDemoLaunch } from './demoLaunchFlag'

// a leaf: storeConfig evaluates this while connectionConfig is still mid-import.
export function demoFixtureEnabled(): boolean {
  if (frozenDemo || getConformanceScenario()) return false
  const query = getBrowserLocation()?.search
  return envValue('ONE_PUBLIC_TM_DEMO') === '1' || new URLSearchParams(query).get('demo') === '1' || storedDemoLaunch()
}
