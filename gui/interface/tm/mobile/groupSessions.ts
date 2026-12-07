import type { MachineKind } from '~/features/tm/types'
import type {
  MachineRow,
  ProjectRow,
  SessionRow,
  WorktreeRow,
} from '~/features/tm/zeroSchema'
import { machineKind } from '~/features/tm/sessionView'
import { compareSessions } from '../sessionStatus'
import {
  projectForSession,
  projectGroupOwner,
  projectIdForSession,
  treeDisplayName,
  treeForSession,
  treeIsPrimary,
} from '../workspaceModel'

export type GroupBy = 'project' | 'machine' | 'user'
export type GroupGlyph = 'desktop' | 'laptop' | 'server' | 'project' | 'user'

export type SessionGroupData = {
  key: string
  label: string
  glyph: GroupGlyph
  online?: boolean
  projectId?: string
  spawnTreeId?: string
  treeLabel?: string
  sessions: SessionRow[]
}

function machineGlyph(kind?: MachineKind): GroupGlyph {
  if (kind === 'laptop') return 'laptop'
  if (kind === 'server') return 'server'
  return 'desktop'
}

export function buildSessionGroups(
  groupBy: GroupBy,
  sessions: readonly SessionRow[],
  machines: readonly MachineRow[],
  projects: readonly ProjectRow[],
  worktrees: readonly WorktreeRow[] = []
): SessionGroupData[] {
  const buckets = new Map<string, SessionRow[]>()
  for (const session of sessions) {
    const owner =
      groupBy === 'project' ? projectGroupOwner(session, sessions, projects, worktrees) : session
    const key = keyFor(groupBy, owner, projects, worktrees)
    const existing = buckets.get(key)
    if (existing) existing.push(session)
    else buckets.set(key, [session])
  }

  const projectById = new Map(projects.map((project) => [project.project_id, project]))
  const groups: SessionGroupData[] = []
  for (const [key, bucket] of buckets) {
    bucket.sort(compareSessions)
    groups.push(metaFor(groupBy, key, bucket, machines, projectById, worktrees))
  }

  groups.sort((a, b) => {
    const awaiting =
      Number(b.sessions.some((session) => session.awaiting_answer)) -
      Number(a.sessions.some((session) => session.awaiting_answer))
    if (awaiting) return awaiting
    return b.sessions.length - a.sessions.length || a.label.localeCompare(b.label)
  })
  return groups
}

function keyFor(
  groupBy: GroupBy,
  session: SessionRow,
  projects: readonly ProjectRow[],
  worktrees: readonly WorktreeRow[]
): string {
  if (groupBy === 'machine') return session.machine_id || 'no-machine'
  if (groupBy === 'user') return session.harness || 'unknown'
  return (
    projectForSession(session, projects, worktrees)?.project_id ||
    projectIdForSession(session, worktrees) ||
    'no-project'
  )
}

function metaFor(
  groupBy: GroupBy,
  key: string,
  sessions: SessionRow[],
  machines: readonly MachineRow[],
  projectById: Map<string, ProjectRow>,
  worktrees: readonly WorktreeRow[]
): SessionGroupData {
  const target = spawnTargetFor(groupBy, key, sessions, projectById, worktrees)
  if (groupBy === 'machine') {
    const machine = machines.find((m) => m.machine_id === key)
    return {
      key,
      label: machine?.label || (key === 'no-machine' ? 'Local' : key),
      glyph: machineGlyph(machine ? machineKind(machine) : undefined),
      online: machine?.online,
      ...target,
      sessions,
    }
  }
  if (groupBy === 'user') {
    return { key, label: key === 'unknown' ? 'Unknown' : key, glyph: 'user', ...target, sessions }
  }
  const project = projectById.get(key)
  return {
    key,
    label: project?.name || (key === 'no-project' ? 'No project' : key),
    glyph: 'project',
    ...target,
    sessions,
  }
}

function spawnTargetFor(
  groupBy: GroupBy,
  key: string,
  sessions: SessionRow[],
  projectById: Map<string, ProjectRow>,
  worktrees: readonly WorktreeRow[]
) {
  const sessionTree = sessions
    .map((session) => treeForSession(session, worktrees))
    .find((tree) => tree && (groupBy !== 'project' || tree.project_id === key))
  const project =
    groupBy === 'project'
      ? projectById.get(key)
      : sessionTree
        ? projectById.get(sessionTree.project_id)
        : undefined
  const projectTree = primaryProjectTree(project, worktrees)
  const tree = groupBy === 'project' ? projectTree || sessionTree : sessionTree || projectTree
  return {
    projectId: project?.project_id,
    spawnTreeId: tree?.worktree_id,
    treeLabel: tree ? treeDisplayName(tree) : undefined,
  }
}

export function primaryProjectTree(
  project: ProjectRow | undefined,
  worktrees: readonly WorktreeRow[]
): WorktreeRow | undefined {
  if (!project) return undefined
  const projectTrees = worktrees.filter(
    (tree) =>
      tree.project_id === project.project_id &&
      !tree.hidden &&
      !tree.worktree_deleted &&
      tree.kind !== 'plain' &&
      tree.kind !== 'task'
  )
  return (
    projectTrees.find((tree) => treeIsPrimary(tree)) ||
    projectTrees.find((tree) => treeDisplayName(tree) === project.branch) ||
    projectTrees.find((tree) => treeDisplayName(tree) === 'main')
  )
}
