import { useMemo } from 'react'
import { useTeamMachineBoardRowData } from '~/features/tm/store'
import { overviewWorkspaceGroupKey } from '../overviewModel'
import type { OverviewEmptyProject } from '../overviewGridNativeTypes'
import { overviewWorkspaceThemeName } from '../repoTheme'
import type { WorkspaceMenuItem } from '../WorkspaceMenu'
import { treeDisplayName } from '../workspaceModel'
import type { SpawnTarget } from './overview/constants'
import { useStableValue } from './useStableMenuActions'
import { rankedWorkspaceProjectOptions } from './workspacePickerModel'

// the board's empty-project rows read the same launch destinations as the
// create sheet: every target with a checkout. the board model drops the ones
// a session already represents; a host with a machine filter narrows the
// targets before mapping. one mapping so every board host agrees.
export function emptyBoardProjects(targets: readonly SpawnTarget[]): OverviewEmptyProject[] {
  return targets
    .filter((target) => target.treeId)
    .map((target) => ({
      projectId: target.projectId,
      name: target.projectName || target.groupLabel,
      workspaceGroupKey: target.groupKey,
      themeName: overviewWorkspaceThemeName(target.groupKey),
    }))
}

// the ranked launch destinations plus the new-chat menu built on them. one
// implementation for the overview and every sibling-sheet host: the rows tick
// constantly, so the targets hold referentially stable until they truly move.
export function useSpawnMenuItems() {
  return useSpawnMenuItemsForRows(useTeamMachineBoardRowData())
}

export function spawnTargetsForRows({ projectRows, worktreeRows, machineRows, sessionRows }: ReturnType<typeof useTeamMachineBoardRowData>): SpawnTarget[] {
  return rankedWorkspaceProjectOptions(projectRows, worktreeRows, machineRows, sessionRows).map(({ project, tree }) => ({
    groupKey: overviewWorkspaceGroupKey(project.name, undefined, project.project_id),
    groupLabel: project.name,
    projectId: project.project_id,
    projectName: project.name,
    treeId: tree?.worktree_id,
    treeName: (tree ? treeDisplayName(tree) : '') || project.branch || 'main',
  }))
}

export function useSpawnMenuItemsForRows(overviewRows: ReturnType<typeof useTeamMachineBoardRowData>) {
  const spawnTargets = useStableValue(
    useMemo(() => spawnTargetsForRows(overviewRows), [overviewRows]),
  )
  const newChatMenuItems = useMemo<WorkspaceMenuItem[]>(
    () =>
      spawnTargets.map((t) => ({
        id: t.groupKey,
        title: t.projectName || t.groupLabel,
        subtitle: t.treeName || (t.treeId ? undefined : 'No tree available'),
        disabled: !t.treeId,
      })),
    [spawnTargets]
  )
  return { spawnTargets, newChatMenuItems }
}
