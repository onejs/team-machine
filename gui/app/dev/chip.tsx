import { style } from 'one'
import { buildDemoFixture } from '~/features/tm/demoFixture'
import { buildFixtureRows } from '~/features/tm/fixtureRows'
import { nowMs } from '~/features/tm/now'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { column } from '~/interface/layout'
import { compactMachineLabels, sessionMetaCard } from '~/interface/tm/overviewModel'
import { SessionRowMeta } from '~/interface/tm/SessionRowMeta'

// a hidden design board for the info chip, captured by `scripts/capture.ts chip`.
// demo rows with fixed ages, so each case holds one look between captures.
const MINUTE = 60_000
const rows = buildFixtureRows(buildDemoFixture().mock)
const machines = new Map(rows.machines.map((machine) => [machine.machine_id, machine]))
const labels = compactMachineLabels(rows.machines)

const CASES: { id: string; session: number; active: number; total: number; speed?: 'fast' | 'ultrafast' }[] = [
  { id: 'chip-working', session: 0, active: 2, total: 3 * 60 },
  { id: 'chip-idle', session: 5, active: 15, total: 26 * 60 },
  { id: 'chip-waiting', session: 3, active: 45, total: 9 * 24 * 60 },
  { id: 'chip-fast', session: 5, active: 15, total: 26 * 60, speed: 'fast' },
  { id: 'chip-ultrafast', session: 3, active: 45, total: 9 * 24 * 60, speed: 'ultrafast' },
]

const board = style(column, { flex: 1, gap: 16, padding: 24, alignItems: 'flex-start', backgroundColor: 'var(--background)' })
const frame = style(column, { padding: 6, alignItems: 'flex-start' })

export default function ChipDesignRoute() {
  const now = nowMs()
  return (
    <div {...board}>
      {CASES.map((entry) => {
        const row = rows.sessions[entry.session] as SessionRow
        const session: SessionRow = { ...row, runner_options: entry.speed ? { 'service-tier': entry.speed } : {} }
        const card = sessionMetaCard(session, entry.id, machines, labels)
        return (
          <div key={entry.id} {...frame} data-testid={entry.id}>
            <SessionRowMeta
              card={{ ...card, startedAtMs: now - entry.total * MINUTE, statusSinceMs: now - entry.active * MINUTE }}
              hideDuration
            />
          </div>
        )
      })}
    </div>
  )
}
