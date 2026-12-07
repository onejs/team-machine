import {
  streamActiveCloudResource,
  streamActiveCloudWorkspaceFile,
} from '../tm/cloud/cloudConnectionRuntime'
import type { ShareItem } from '../tm/types'
import {
  cacheShareFileFromStream,
  type CachedShareFile,
  type CachedShareFileProgress,
} from './shareCache.native'

export function cacheCloudShareFile(
  item: ShareItem,
  options: {
    readonly forceRefresh?: boolean
    readonly onProgress?: (progress: CachedShareFileProgress) => void
  } = {},
): Promise<CachedShareFile> {
  return cacheShareFileFromStream(
    item,
    async ({ onExpectedSize, write }) => {
      const sink = {
        onPrelude(prelude: { readonly status: number; readonly headers: Readonly<Record<string, string>> }) {
          if (prelude.status < 200 || prelude.status >= 300) {
            throw new Error(`cloud shared file read failed: ${prelude.status}`)
          }
          const rawLength = prelude.headers['content-length']
          onExpectedSize(rawLength === undefined ? null : Number(rawLength))
        },
        onChunk: write,
      }
      if (item.sessionId) {
        if (!item.machineId) throw new Error(`shared file ${item.id} has no owning machine`)
        const shareId = item.sourceShareId ?? item.id
        const childPath =
          item.sourceShareId && item.path
            ? `/${item.path.split('/').map(encodeURIComponent).join('/')}`
            : ''
        await streamActiveCloudResource({
          machineID: item.machineId,
          resourceKind: 'share',
          resourceID: shareId,
          path: `/api/share/item/${encodeURIComponent(shareId)}/view${childPath}`,
          ...sink,
        })
        return
      }
      if (!item.projectId || !item.path) {
        throw new Error('cloud workspace file is missing its project or path')
      }
      const encodedPath = item.path.split('/').map(encodeURIComponent).join('/')
      await streamActiveCloudWorkspaceFile({
        projectID: item.projectId,
        path: item.path,
        requestPath: `/api/share/view/${encodedPath}`,
        query: `?${new URLSearchParams({ project_id: item.projectId, ...(item.worktreeId ? { worktree_id: item.worktreeId } : {}) })}`,
        ...sink,
      })
    },
    options,
  )
}
