import type {
  MachineRow,
  ProjectRow,
  SessionRow,
  WorktreeRow,
} from '~/features/tm/zeroSchema'
import { dedupeProjectsAcrossMachines } from '~/features/launch/machinePicker'
import { primaryProjectTree } from './groupSessions'

export function isInternalConversationScopeName(name: string) {
  return name.startsWith('tmconv_')
}

export type WorkspaceProjectOption = {
  project: ProjectRow
  tree: WorktreeRow
  usageCount: number
  lastUsedMs: number
}

// the picker is project-first. Worktree rows remain available for spawning and
// session attribution, but only the canonical project's primary checkout is the
// launch target shown here. Session frequency is computed from replicated durable
// rows and aggregated across every machine checkout of the same project identity.
export function rankedWorkspaceProjectOptions(
  projects: readonly ProjectRow[],
  worktrees: readonly WorktreeRow[],
  machines: readonly MachineRow[],
  sessions: readonly SessionRow[]
): WorkspaceProjectOption[] {
  // Model API conversation scopes register project rows named tmconv_<hex>
  // (src/commands/model_api.rs). they are internal workflow scopes, not places
  // a person launches chats, so no picker, spawn target, or workspace dock
  // ever offers them.
  const canonicalProjects = dedupeProjectsAcrossMachines(projects, machines).filter(
    (project) => !isInternalConversationScopeName(project.name)
  )
  const projectById = new Map(projects.map((project) => [project.project_id, project]))
  const projectIdByWorktree = new Map(
    worktrees.map((worktree) => [worktree.worktree_id, worktree.project_id])
  )
  const usageByName = new Map<string, { count: number; lastUsedMs: number }>()

  for (const session of sessions) {
    const projectId = session.project_id ||
      (session.worktree_id ? projectIdByWorktree.get(session.worktree_id) : undefined)
    const project = projectId ? projectById.get(projectId) : undefined
    if (!project) continue
    const usage = usageByName.get(project.name) ?? { count: 0, lastUsedMs: 0 }
    usage.count += 1
    usage.lastUsedMs = Math.max(
      usage.lastUsedMs,
      Number(session.last_state_change_ms || session.started_at_ms || 0)
    )
    usageByName.set(project.name, usage)
  }

  return canonicalProjects
    .map((project) => {
      const usage = usageByName.get(project.name)
      const tree = primaryProjectTree(project, worktrees)
      if (!tree) return undefined
      return {
        project,
        tree,
        usageCount: usage?.count ?? 0,
        lastUsedMs: usage?.lastUsedMs ?? 0,
      }
    })
    .filter((option): option is WorkspaceProjectOption => !!option)
    .sort(
      (a, b) =>
        b.usageCount - a.usageCount ||
        b.lastUsedMs - a.lastUsedMs ||
        a.project.name.localeCompare(b.project.name) ||
        a.project.project_id.localeCompare(b.project.project_id)
    )
}
