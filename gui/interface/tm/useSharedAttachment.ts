import { useCallback, useMemo } from 'react'
import { useRouter } from 'one'
import type { ShareItem } from '~/features/tm/types'
import { IS_MACOS, IS_NON_MAC_DESKTOP } from '~/features/tm/platform'
import { useOptionalTeamMachineConnectionValue } from '~/features/tm/store'
import { getFixtureShareViewUrl } from '~/features/tm/storeConfig'
import { openExternalUrl } from '~/interface/platform/siteActions'
import { setShareFileViewer } from './shareStore'
import { shareFileViewUrl, shareItemBrowseUrl, shareItemViewUrl } from './shareUrls'
import { isSplitShareable, openShareInSideSplit } from './workspace/splitState'
import { useWorkspaceInsets } from './workspace/insets'

export function useSharedAttachmentUrls(
  items: readonly ShareItem[],
  _options?: { cacheDirect?: boolean }
): string[] {
  const connection = useOptionalTeamMachineConnectionValue()
  return useMemo(
    () => (connection ? items.map((item) => shareFileViewUrl(connection, item) ?? '') : []),
    [connection, items]
  )
}

// desktop and web open shared files and folders in split view beside the chat
// when wide, falling back to an in-place sheet in narrow windows.
export const opensFilesInPlace = true

export function useOpenSharedAttachment(): (item: ShareItem) => void {
  const connection = useOptionalTeamMachineConnectionValue()
  const router = useRouter()
  const { wide } = useWorkspaceInsets()
  const canSplit = (IS_MACOS || IS_NON_MAC_DESKTOP) && wide
  return useCallback(
    (item: ShareItem) => {
      if (canSplit && isSplitShareable(item)) {
        openShareInSideSplit(item)
        return
      }
      if (item.kind === 'url') {
        if (item.url) void openExternalUrl(item.url)
        return
      }
      if (!connection) return
      const fixtureUrl = getFixtureShareViewUrl(item.id)
      if (item.kind === 'file' && fixtureUrl) {
        setShareFileViewer({ item, viewUrl: fixtureUrl })
        router.push('/share/file-viewer')
        return
      }
      const url = item.kind === 'folder' ? shareItemBrowseUrl(connection, item) : shareItemViewUrl(connection, item)
      void openExternalUrl(url)
    },
    [canSplit, connection, router]
  )
}
