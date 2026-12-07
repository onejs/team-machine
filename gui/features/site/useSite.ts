import { useMemo } from 'react'
import { sites } from '../tm/data/site/queries'
import { parseSiteUrl } from '../tm/shareUrl'
import type { Site } from '../tm/types'
import { useQuery } from '../tm/zeroClient'
import type { SiteRow } from '../tm/zeroSchema'
import { useFixtureRows } from '../tm/conformanceScenarioContext'

const EMPTY_SITE_ROWS: readonly SiteRow[] = Object.freeze([])
const EMPTY_SITES: Site[] = []
const COMPLETE_RESULT = Object.freeze({ type: 'complete' as const })

export function useSites(enabled = true) {
  const [rows, result] = useQuery(sites, { enabled })
  const fixtureRows = useFixtureRows()
  const stableRows = fixtureRows?.sites ?? rows ?? EMPTY_SITE_ROWS
  const fixtureSites = useMemo(
    () => fixtureRows ? rowsToSites(fixtureRows.sites) : null,
    [fixtureRows],
  )
  const siteItems = useMemo(() => rowsToSites(stableRows), [stableRows])
  const siteRows = fixtureSites ?? siteItems
  return useMemo(
    () => ({ rows: stableRows, sites: siteRows, result: fixtureRows ? COMPLETE_RESULT : result }),
    [fixtureRows, stableRows, siteRows, result],
  )
}

function rowsToSites(rows: readonly SiteRow[]): Site[] {
  if (!rows.length) return EMPTY_SITES
  return rows.map(siteRowToSite)
}

function siteRowToSite(row: SiteRow): Site {
  const parsed = parseSiteUrl(row.url || row.origin)
  return {
    id: row.site_id,
    sessionId: row.session_id ?? '',
    machineId: row.machine_id ?? undefined,
    title: row.name || parsed.title,
    scheme: parsed.scheme,
    host: parsed.host,
    port: parsed.port,
    url: row.url || row.origin,
    exposedAtMs: Number(row.created_at_ms || 0),
  }
}
