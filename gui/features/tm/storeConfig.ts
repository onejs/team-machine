import { envValue } from './env'
import { getConformanceScenario } from './conformanceScenario'
import { buildFixtureRows, fixtureSessionScale, type FixtureRows } from './fixtureRows'
import { fixtureLogUrl, fixtureReadmeUrl, fixtureSampleFiles } from './fixtureShareAssets'
import * as FIXTURE_MOCK from './mock'
import { frozenDemo } from './frozenDemo'
import { buildDemoFixture, demoTaskRows } from './demoFixture'
import { fixtureReads } from './fixtureReads'
import { getBrowserLocation } from './browserLocation'
import { demoFixtureEnabled } from './demoLaunch'

export type UseTeamMachineOptions = {
  selectedSessionId?: string
  deferInitialLoad?: boolean
}

export type DefaultChatTarget = {
  enabled: boolean
  sessionId: string | undefined
  agentId: string | undefined
}

export const ALLOW_FIXTURE = ((): boolean => {
  const flag = (envValue('VITE_TM_FIXTURE') || envValue('TM_FIXTURE') || '')
    .toString()
    .toLowerCase()
  return flag === '1' || flag === 'true'
})()

export const DEMO_FIXTURE = (() => {
  if (!demoFixtureEnabled()) return null
  const demo = buildDemoFixture()
  for (const [path, body] of Object.entries(demo.reads)) fixtureReads.set(path, body)
  return demo
})()

export const FIXTURE_ONLY = ((): boolean => {
  if (DEMO_FIXTURE) return true
  if (frozenDemo) return true
  if (getConformanceScenario()) return true
  const query = getBrowserLocation()?.search
  if (query) {
    const params = new URLSearchParams(query)
    if (params.get('fixture') === '1' || params.get('mock') === '1') return true
  }
  const flag = (envValue('VITE_TM_FIXTURE_ONLY') || envValue('TM_FIXTURE_ONLY') || '')
    .toString()
    .toLowerCase()
  return flag === '1' || flag === 'true'
})()

export const FORCE_FIXTURE_ROWS = ((): boolean => {
  const flag = (envValue('VITE_TM_FIXTURE_ROWS') || envValue('TM_FIXTURE_ROWS') || '')
    .toString()
    .toLowerCase()
  return flag === '1' || flag === 'true'
})()

const FIXTURE_SESSION_SCALE = fixtureSessionScale()

// deterministic per-session activity length for scroll/perf conformance.
// 0 (unset) keeps the authored fixture sizes. read through envValue so the
// native bundle (EXPO_PUBLIC_*) and web (VITE_*) both see it.
export const FIXTURE_MESSAGE_SCALE = (() => {
  const raw = envValue('VITE_TM_PERF_MESSAGE_COUNT') || envValue('TM_PERF_MESSAGE_COUNT')
  const parsed = Number(raw)
  return Number.isFinite(parsed) && parsed > 0 ? Math.floor(parsed) : 0
})()

const LEGACY_FIXTURE_ROWS =
  !DEMO_FIXTURE && !frozenDemo && !getConformanceScenario() && (FIXTURE_ONLY || FORCE_FIXTURE_ROWS)
    ? buildFixtureRows(FIXTURE_MOCK, FIXTURE_SESSION_SCALE)
    : null

const DEMO_ROWS = DEMO_FIXTURE && {
  ...buildFixtureRows(DEMO_FIXTURE.mock),
  tasks: demoTaskRows(),
  shareItems: DEMO_FIXTURE.shareItems,
  inboxItems: DEMO_FIXTURE.inboxItems,
}

export function getFixtureRows(): FixtureRows | null {
  return frozenDemo?.rows ?? getConformanceScenario()?.core.rows ?? DEMO_ROWS ?? LEGACY_FIXTURE_ROWS
}

const legacyShareAssets: Record<string, string> = {
  'fixture-share-readme': fixtureReadmeUrl,
  'fixture-share-log': fixtureLogUrl,
  'conformance-share-file': fixtureReadmeUrl,
  ...Object.fromEntries(Object.entries(fixtureSampleFiles).map(([id, { viewUrl }]) => [
    `fixture-share-${id}`, viewUrl,
  ])),
}

export function getFixtureShareViewUrl(id: string): string | undefined {
  if (frozenDemo) return frozenDemo.assets[id]
  if (DEMO_FIXTURE) return DEMO_FIXTURE.assets[id]
  return FIXTURE_ONLY || FORCE_FIXTURE_ROWS ? legacyShareAssets[id] : undefined
}

export const WS_FRAME_FLUSH_MS = 48
export const WS_BACKGROUND_FRAME_FLUSH_MS = 180
export const SESSION_SNAPSHOT_THROTTLE_MS = 60_000
// the query shared by press-in preloading and a cold chat's first paint.
export const MESSAGE_PAGE = 30
export const MESSAGE_MAX = 500
