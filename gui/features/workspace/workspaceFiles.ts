import type { TeamMachineClient } from '../tm/api'
import { workspacePath, workspaceReadQuery, type WorkspaceReadOptions } from './workspacePath'
import { cloudConnectionMode, fetchActiveCloudWorkspaceFile } from '../tm/cloud/cloudConnectionRuntime'

export type WorkspaceEntry = { name: string; dir: boolean; size?: number | null }

// a checkout read from its project's machine: through the cloud edge when the
// app is connected that way, else straight from the daemon. the root folder is
// '.', since the route needs a path.
async function read(client: TeamMachineClient, projectId: string, path: string, content: 'tree' | 'source', options?: WorkspaceReadOptions) {
  if (cloudConnectionMode() !== 'edge') return client.workspaceRead(projectId, path, content, options)
  const response = await fetchActiveCloudWorkspaceFile({
    projectID: projectId,
    path,
    requestPath: `/api/share/view/${workspacePath(path)}`,
    query: `?${workspaceReadQuery(projectId, content, options)}`,
  })
  const text = new TextDecoder('utf-8').decode(response.body)
  if (response.prelude.status < 200 || response.prelude.status >= 300) throw new Error(text || `read failed: ${response.prelude.status}`)
  return text
}

export async function fetchWorkspaceTree(client: TeamMachineClient, projectId: string, path: string) {
  const { entries } = JSON.parse(await read(client, projectId, path || '.', 'tree')) as { entries: WorkspaceEntry[] }
  return entries
}

const previewRequests: Promise<unknown>[] = [Promise.resolve(), Promise.resolve()]

async function readSource(client: TeamMachineClient, projectId: string, path: string, options?: WorkspaceReadOptions) {
  if (!options?.worktreeId) return read(client, projectId, path, 'source', options)
  try {
    return await read(client, projectId, path, 'source', options)
  } catch {
    // if the worktree is retired, on another machine, or lacks this file,
    // fall back to the project's primary checkout so code previews still load.
    return read(client, projectId, path, 'source', { preview: options.preview })
  }
}

export function fetchWorkspaceSource(client: TeamMachineClient, projectId: string, path: string, options?: WorkspaceReadOptions) {
  if (!options?.preview) return readSource(client, projectId, path, options)
  const request = previewRequests.shift()!.then(() => readSource(client, projectId, path, options))
  previewRequests.push(request.catch(() => undefined))
  return request
}
