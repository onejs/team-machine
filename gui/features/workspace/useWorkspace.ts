import { useMemo } from 'react'
import { useHeldValue } from '~/interface/tm/mobile/useStableMenuActions'

import { preload, useQuery } from '../tm/zeroClient'
import { zeroClientAvailable } from '../tm/zeroClientGate'
import { useFixtureRows } from '../tm/conformanceScenarioContext'
import { useMacStartupSettled } from '../tm/macLaunchState'
import { machines, machineStorage } from '../tm/data/machine/queries'
import { withMachineStorage } from '../tm/machineStorage'
import {
  machineConfigCatalogByMachineProject,
  machineConfigCatalogGlobals,
} from '../tm/data/machineConfigCatalog/queries'
import { projects } from '../tm/data/project/queries'
import { worktrees } from '../tm/data/worktree/queries'
import { localServers } from '../tm/data/localServer/queries'
import type { LocalServerRow, MachineConfigCatalogRow, MachineWithStorage, ProjectRow, WorktreeRow } from '../tm/zeroSchema'

const COMPLETE_RESULT = Object.freeze({ type: 'complete' as const })

const EMPTY_PROJECT_ROWS: readonly ProjectRow[] = Object.freeze([])
const EMPTY_MACHINE_ROWS: readonly MachineWithStorage[] = Object.freeze([])
const EMPTY_MACHINE_CONFIG_CATALOG_ROWS: readonly MachineConfigCatalogRow[] = Object.freeze([])
const EMPTY_WORKTREE_ROWS: readonly WorktreeRow[] = Object.freeze([])
const EMPTY_LOCAL_SERVER_ROWS: readonly LocalServerRow[] = Object.freeze([])

const compareProjects = (left: ProjectRow, right: ProjectRow) =>
  left.name.localeCompare(right.name) ||
  left.project_id.localeCompare(right.project_id)

function useZeroProjects() {
  const [rows, result] = useQuery(projects)
  const stableRows = rows ?? EMPTY_PROJECT_ROWS
  const sorted = useMemo(() => stableRows.slice().sort(compareProjects), [stableRows])
  return useMemo(() => ({ rows: sorted, result }), [sorted, result])
}

export function useProjects() {
  const zeroRows = useZeroProjects()
  const fixtureRows = useFixtureRows()
  return useMemo(() => {
    if (fixtureRows) {
      return {
        rows: fixtureRows.projects.slice().sort(compareProjects),
        result: COMPLETE_RESULT,
      }
    }
    return zeroRows
  }, [fixtureRows, zeroRows])
}

export function useZeroMachines() {
  const [rows, result] = useQuery(machines)
  const [storage] = useQuery(machineStorage, undefined, { enabled: useMacStartupSettled() })
  const stableRows = rows ?? EMPTY_MACHINE_ROWS
  const merged = useHeldValue<MachineWithStorage[]>(
    (previous) => withMachineStorage(stableRows, storage ?? [], previous ?? []),
    [stableRows, storage],
  )
  return useMemo(() => ({ rows: merged, result }), [merged, result])
}

export function useMachines() {
  const zeroRows = useZeroMachines()
  const fixtureRows = useFixtureRows()
  return useMemo(
    () =>
      fixtureRows
        ? { rows: fixtureRows.machines, result: COMPLETE_RESULT }
        : zeroRows,
    [fixtureRows, zeroRows],
  )
}

// One catalog row for a (machine, project) pair, or the machine-level global
// row when projectId is undefined. Screens that need one catalog must use
// this instead of the whole-set useMachineConfigCatalogs: whole-set
// subscribers re-pull every ~119KB row on each rewrite.
export function useMachineConfigCatalogRow(
  machineId: string | undefined,
  projectId: string | undefined,
) {
  const startupSettled = useMacStartupSettled()
  const [row, result] = useQuery(
    machineConfigCatalogByMachineProject,
    { machine_id: machineId || '', project_id: projectId },
    { enabled: !!machineId && startupSettled, ttl: '5m' },
  )
  const fixtureRows = useFixtureRows()
  return useMemo(
    () =>
      fixtureRows
        ? {
            row: fixtureRows.machineConfigCatalogs.find(
              (candidate) =>
                candidate.machine_id === machineId &&
                (candidate.project_id ?? undefined) === projectId,
            ),
            result: COMPLETE_RESULT,
          }
        : { row, result },
    [fixtureRows, machineId, projectId, result, row],
  )
}

// warms the catalog a new chat sheet opens with, so the sheet's first frame
// already has its launch options instead of the empty catalog.
export function preloadMachineConfigCatalogRow(machineId: string, projectId: string | undefined) {
  if (!zeroClientAvailable()) return
  return preload(
    machineConfigCatalogByMachineProject,
    { machine_id: machineId, project_id: projectId },
    { ttl: 5 * 60_000 },
  ).cleanup
}

// Machine-level (project_id null) rows only: the pinned-agent source for the
// overview board. One small row per machine instead of the whole set.
export function useMachineConfigCatalogGlobals(enabled = true) {
  const [rows, result] = useQuery(machineConfigCatalogGlobals, { enabled })
  const stableRows = rows ?? EMPTY_MACHINE_CONFIG_CATALOG_ROWS
  const fixtureRows = useFixtureRows()
  return useMemo(
    () =>
      fixtureRows
        ? {
            rows: fixtureRows.machineConfigCatalogs.filter(
              (candidate) => candidate.project_id == null,
            ),
            result: COMPLETE_RESULT,
          }
        : { rows: stableRows, result },
    [fixtureRows, result, stableRows],
  )
}

function useZeroWorktrees() {
  const [rows, result] = useQuery(worktrees)
  const stableRows = rows ?? EMPTY_WORKTREE_ROWS
  return useMemo(() => ({ rows: stableRows, result }), [stableRows, result])
}

export function useWorktrees() {
  const zeroRows = useZeroWorktrees()
  const fixtureRows = useFixtureRows()
  return useMemo(
    () =>
      fixtureRows
        ? { rows: fixtureRows.worktrees, result: COMPLETE_RESULT }
        : zeroRows,
    [fixtureRows, zeroRows],
  )
}

export function useLocalServers() {
  const [rows, result] = useQuery(localServers, undefined, { enabled: useMacStartupSettled() })
  const stableRows = rows ?? EMPTY_LOCAL_SERVER_ROWS
  const fixtureRows = useFixtureRows()
  return useMemo(
    () => fixtureRows
      ? { rows: fixtureRows.localServers, result: COMPLETE_RESULT }
      : { rows: stableRows, result },
    [fixtureRows, result, stableRows],
  )
}
