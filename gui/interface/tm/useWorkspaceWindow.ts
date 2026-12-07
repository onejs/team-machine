import { useRouter } from 'one'
import { useOptionalTeamMachineConnectionValue } from '~/features/tm/store'
import { openExternalUrl } from '../platform/siteActions'
import { shareFolderHref } from './shareNavigation'
import { shareFileViewUrl } from './shareUrls'
import { getCachedSplitShare } from './workspace/splitState'
import type { WorkspaceWindow } from './workspace/windowTypes'

export { useWorkspaceWide } from './useWorkspaceWide'

export function useWorkspaceWindow() {
  const router = useRouter()
  const connection = useOptionalTeamMachineConnectionValue()
  return (window: WorkspaceWindow) => {
    if (window.kind === 'settings') router.push('/settings')
    else if (window.kind === 'chat') router.push({ pathname: '/session/[id]', params: { id: window.id } })
    else if (window.kind === 'share') {
      const item = getCachedSplitShare(window.id)
      if (!item) return
      if (item.kind === 'folder') {
        const href = shareFolderHref(item)
        if (typeof href === 'string' && process.env.ONE_PLATFORM === 'web') void openExternalUrl(`${location.origin}${href}`)
      } else if (item.kind === 'url') {
        if (item.url) void openExternalUrl(item.url)
      } else if (item.sourceShareId || !item.sessionId) {
        const url = connection && shareFileViewUrl(connection, item)
        if (url) void openExternalUrl(url)
      } else if (process.env.ONE_PLATFORM === 'web') {
        void openExternalUrl(`${location.origin}/share/file-viewer?shareId=${encodeURIComponent(item.id)}`)
      }
    } else router.push({ pathname: '/session/[id]/terminal', params: { id: window.id } })
  }
}
