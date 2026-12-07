import { useMemo } from 'react'

import { fleetLoops } from './data/fleetLoop/queries'
import { observeMutation, useQuery, zero } from './zeroClient'
import { zeroClientAvailable } from './zeroClientGate'
import type { FleetLoopRow } from './zeroSchema'

const EMPTY_FLEET_LOOPS: readonly FleetLoopRow[] = Object.freeze([])

export function useFleetLoops() {
  const [rows, result] = useQuery(fleetLoops)
  const stableRows = rows ?? EMPTY_FLEET_LOOPS
  return useMemo(() => ({ rows: stableRows, result }), [stableRows, result])
}

export function setFleetLoopEnabled(loopID: string, enabled: boolean) {
  if (!zeroClientAvailable()) return
  observeMutation(zero.mutate.fleet_loop.setEnabled({ loop_id: loopID, enabled }))
}

export function runFleetLoopNow(loopID: string) {
  if (!zeroClientAvailable()) return
  observeMutation(zero.mutate.fleet_loop.runNow({ loop_id: loopID }))
}
