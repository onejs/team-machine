import { memo, useCallback, useMemo, useState } from 'react'
import { useRouter, useSafeAreaInsets, style } from 'one'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { useShares } from '~/features/share/useShare'
import { useSites } from '~/features/site/useSite'
import { useProjects } from '~/features/workspace/useWorkspace'
import type { ShareItem } from '~/features/tm/types'
import { ShareFolderBrowser } from '../ShareFolderBrowser'
import { ShareList } from '../ShareList'
import { ShareStageView } from '../ShareStageView'
import { buildShareRootRows } from '../shareModel'
import { shareStageRequest, type ShareStageRequest } from '../shareStage'
import type { ShareFolderRouteParams } from '../shareNavigation'
import { navigateBack } from './navBack'
import { column, fill } from '~/interface/layout'

const shareStage = style(column, fill)

const shareScreenColumn = style(column, fill, { backgroundColor: 'var(--color1)' })

// web Share screen. the root lists one row per shared WORKSPACE (plus live
// Sites + Sessions), not a flat dump of every file. opening a row hands it to
// ShareStageView, which drills into a folder, opens a live site, or types a
// file into the right viewer — the same surface the desktop Share stage uses.

const ShareScreen = memo(function ShareScreen() {
  const connection = useTeamMachineConnectionValue()
  const shares = useShares()
  const { sites } = useSites()
  const projects = useProjects()
  const insets = useSafeAreaInsets()
  const [stage, setStage] = useState<ShareStageRequest | null>(null)

  const projectName = useCallback(
    (projectId: string) => projects.rows.find((p) => p.project_id === projectId)?.name ?? projectId,
    [projects.rows]
  )

  const rows = useMemo(
    () => buildShareRootRows(shares.items, projectName, { sites }),
    [shares.items, projectName, sites]
  )

  const openItem = useCallback((item: ShareItem) => {
    setStage(shareStageRequest({ connection, sites, item }))
  }, [connection, sites])
  const closeStage = useCallback(() => setStage(null), [])

  if (stage) {
    // no bg on this wrapper: ShareStageView's viewers paint their own surface,
    // and one of them is a WebView the renderer can composite UNDER the app.
    return (
      <div {...shareStage} style={{ paddingTop: insets.top }}>
        <ShareStageView request={stage} onBack={closeStage} />
      </div>
    )
  }

  return (
    <div {...shareScreenColumn}>
      <ShareList
        rows={rows}
        onOpenItem={openItem}
        onOpenFolder={openItem}
        topInset={insets.top + 8}
      />
    </div>
  )
})

export default ShareScreen

export const ShareFolderScreen = memo(function ShareFolderScreen(params: ShareFolderRouteParams) {
  const router = useRouter()
  const insets = useSafeAreaInsets()
  const root = useMemo<ShareItem>(
    () => ({
      id: params.shareId ?? `folder:${params.projectId}:${params.path ?? ''}`,
      kind: 'folder',
      title: params.title ?? params.path?.split('/').filter(Boolean).pop() ?? 'Folder',
      path: params.path,
      projectId: params.projectId,
      sessionId: params.sessionId,
      machineId: params.machineId,
      sourceShareId: params.shareId,
      createdAtMs: 0,
    }),
    [params.machineId, params.path, params.projectId, params.sessionId, params.shareId, params.title],
  )
  return (
    <div {...shareScreenColumn} style={{ paddingTop: insets.top }}>
      <ShareFolderBrowser root={root} onBack={() => navigateBack(router)} />
    </div>
  )
})
