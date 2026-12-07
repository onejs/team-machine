import { useMemo } from 'react'

import type { FixtureRows } from './fixtureRows'
import type { useZeroSessionRuntime } from '../session/useSessionCollection'
import {
  useLocalServers,
  type useZeroMachines,
  useProjects,
  useWorktrees,
} from '../workspace/useWorkspace'

export function useTeamMachineOverviewRowSources(
  fixtureRows: FixtureRows | null,
  sessions: Pick<ReturnType<typeof useZeroSessionRuntime>['summary'], 'result' | 'count'>,
  machines: ReturnType<typeof useZeroMachines>,
) {
  const projects = useProjects()
  const worktrees = useWorktrees()
  const localServers = useLocalServers()

  const projectRows = fixtureRows?.projects ?? projects.rows
  const machineRows = fixtureRows?.machines ?? machines.rows
  const worktreeRows = fixtureRows?.worktrees ?? worktrees.rows
  const localServerRows = localServers.rows

  const zeroSessionRowsResult = sessions.result
  const zeroSessionRowsCount = sessions.count
  const source = fixtureRows ? ('fixture' as const) : ('zero' as const)

  // stable identity: a fresh object here rebuilt overviewData and re-rendered every consumer on each provider render
  return useMemo(
    () => ({
      source,
      projectRows,
      machineRows,
      worktreeRows,
      localServerRows,
      zeroSessionRowsResult,
      zeroSessionRowsCount,
    }),
    [
      source,
      projectRows,
      machineRows,
      worktreeRows,
      localServerRows,
      zeroSessionRowsResult,
      zeroSessionRowsCount,
    ]
  )
}
