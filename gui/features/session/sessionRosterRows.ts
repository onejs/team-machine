import type { SessionRow } from '../tm/zeroSchema'
import { deepEqual } from '../tm/storeModel'

function mergeRow(metadata: SessionRow, detail: SessionRow | undefined, previous?: SessionRow) {
  const activity_status = detail?.activity_status ?? null
  const last_action = detail?.last_action ?? null
  const runner_schema = detail?.runner_schema ?? null
  const launch_receipt = detail?.launch_receipt ?? null
  const agent_commands = detail?.agent_commands ?? null
  if (
    previous &&
    previous.activity_status === activity_status &&
    previous.last_action === last_action &&
    previous.runner_schema === runner_schema &&
    previous.launch_receipt === launch_receipt &&
    previous.agent_commands === agent_commands
  ) return previous
  return { ...metadata, activity_status, last_action, runner_schema, launch_receipt, agent_commands }
}

// keep roster authority for lifecycle/sort/attention, and add only the fields
// it deliberately omits. a detail query cannot repaint a newer roster state.
export class SessionRosterRows {
  private metadata: readonly SessionRow[] | undefined
  private positions = new Map<string, number>()
  private details = new Map<string, SessionRow>()
  private rows: SessionRow[] = []

  merge(metadataRows: readonly SessionRow[], details: readonly SessionRow[]): SessionRow[] {
    const byId = new Map<string, SessionRow>()
    for (const detail of details) byId.set(detail.id, detail)
    if (metadataRows === this.metadata) {
      let rows = this.rows
      const update = (id: string, detail: SessionRow | undefined) => {
        const position = this.positions.get(id)
        if (position === undefined) return
        const row = rows[position]
        const next = mergeRow(metadataRows[position], detail, row)
        if (next === row) return
        if (rows === this.rows) rows = rows.slice()
        rows[position] = next
      }
      for (const [id, detail] of byId) {
        if (detail !== this.details.get(id)) update(id, detail)
      }
      for (const id of this.details.keys()) {
        if (!byId.has(id)) update(id, undefined)
      }
      this.rows = rows
    } else {
      const positions = new Map<string, number>()
      let changed = metadataRows.length !== this.rows.length
      const rows = metadataRows.map((metadata, index) => {
        const previous = this.positions.get(metadata.id)
        const row = mergeRow(
          metadata,
          byId.get(metadata.id),
          previous !== undefined && deepEqual(this.metadata?.[previous], metadata)
            ? this.rows[previous]
            : undefined,
        )
        positions.set(metadata.id, index)
        changed ||= row !== this.rows[index]
        return row
      })
      this.metadata = metadataRows
      this.positions = positions
      if (changed) this.rows = rows
    }
    this.details = byId
    return this.rows
  }
}
