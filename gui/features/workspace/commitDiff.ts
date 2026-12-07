import type { ApiCommitDiff, TeamMachineClient } from '../tm/api'
import {
  cloudConnectionMode,
  fetchActiveCloudResourceJSON,
  machineForActiveCloudProject,
} from '../tm/cloud/cloudConnectionRuntime'
import { changeSetFilesToFiles } from './changeModel'
import { parseCommitDiffInBackground } from './commitDiffWorker'

// a commit's patch from its project's machine: through the cloud edge when the
// app is connected that way, else straight from the daemon.
export async function fetchCommitDiff(client: TeamMachineClient, sha: string, projectId?: string, patchOnly = false) {
  const { files, ...commit } = await readCommitDiff(client, sha, projectId)
  if (patchOnly) return { ...commit, files: changeSetFilesToFiles(files, true) }
  const patchSize = files.reduce((size, file) => size + (file.patch?.length ?? 0), 0)
  return {
    ...commit,
    files: patchSize >= 128 * 1024
      ? await parseCommitDiffInBackground(files)
      : changeSetFilesToFiles(files),
  }
}

async function readCommitDiff(client: TeamMachineClient, sha: string, projectId?: string) {
  if (cloudConnectionMode() !== 'edge') return client.commitDiff(sha, projectId)
  if (!projectId) throw new Error('Cloud commit diff requires its project')
  return fetchActiveCloudResourceJSON<ApiCommitDiff>({
    machineID: await machineForActiveCloudProject(projectId),
    resourceKind: 'commit',
    resourceID: sha,
    path: `/api/commits/${encodeURIComponent(sha)}/diff`,
    query: `?project_id=${encodeURIComponent(projectId)}`,
  })
}
