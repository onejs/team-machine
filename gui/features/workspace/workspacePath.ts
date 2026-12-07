// a "." segment is a single-dot path the WHATWG parser removes, so
// /api/share/view/. arrives empty and 404s. ".%2F" survives and decodes to "./".
export const workspacePath = (path: string) =>
  path
    .split('/')
    .map((segment) => (segment === '.' ? '.%2F' : encodeURIComponent(segment)))
    .join('/')

export type WorkspaceReadOptions = { worktreeId?: string; preview?: boolean }

export function workspaceReadQuery(projectId: string, content: 'tree' | 'source', options?: WorkspaceReadOptions) {
  const query = new URLSearchParams({ project_id: projectId, content })
  if (options?.worktreeId) query.set('worktree_id', options.worktreeId)
  if (options?.preview) query.set('preview', 'true')
  return query
}
