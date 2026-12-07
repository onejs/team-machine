import { markSingularQuery, zql } from '../queryBuilder'

// derived worktrees the daemon projects to PG each reconcile tick — the trees
// sidebar reads these instead of polling GET /api/worktrees. Active, non-hidden
// trees first; the store groups them under their project.
export const worktrees = () =>
  zql.worktree.where('worktree_deleted', false).orderBy('last_active_ms', 'desc').limit(2_000)

export const fleetWorktrees = () =>
  zql.worktree.orderBy('last_active_ms', 'desc').limit(8_192)

export const worktreesByProject = (props: { project_id: string }) =>
  zql.worktree
    .where('project_id', props.project_id)
    .where('worktree_deleted', false)
    .orderBy('last_active_ms', 'desc')
    .limit(200)

export const worktreeById = (props: { worktree_id: string }) =>
  zql.worktree.where('worktree_id', props.worktree_id).one()
markSingularQuery(worktreeById)
