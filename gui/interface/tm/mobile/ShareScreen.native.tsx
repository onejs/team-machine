import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useSafeAreaInsets, style } from 'one'
import { useRouter } from 'one'
import { cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { useShares } from '~/features/share/useShare'
import { useSites } from '~/features/site/useSite'
import { useProjects } from '~/features/workspace/useWorkspace'
import { isLoopbackUrl } from '~/features/tm/shareUrl'
import type { ShareItem, Site } from '~/features/tm/types'
import { useFloatingPip } from '../FloatingPip'
import { pipPressOrigin, type PipPressEvent } from '../floatingPipStack'
import { buildShareFolderRows, buildShareRootRows, workspaceShareItems } from '../shareModel'
import { shareFolderHref, type ShareFolderRouteParams } from '../shareNavigation'
import { fetchShareFolderItems } from '../shareFolderItems'
import { findLiveSiteForShareUrl } from '../sharePip'
import { shareFileViewUrl } from '../shareUrls'
import { setShareFileViewer } from '../shareStore'
import { repoThemeName } from '../repoTheme'
import { BackChip } from './SitesList'
import { MobileAnimatedHeader, mobileHeaderTotalHeight, useMobileHeaderScrollY } from './MobileAnimatedHeader'
import { MobilePaneHeaderCountSubtitle, MobilePaneHeaderTitle } from './MobileHeaderTitleContent'
import { MobileOverviewList } from './MobileOverviewList'
import type { MobileOverviewListItem } from './mobileOverviewTypes'
import { navigateBack } from './navBack'
import { useBottomChromeInset } from './bottomChromeInset'
import { useConformanceScenario } from '~/features/tm/conformanceScenarioContext'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'

const listContentText = style(textSize[3], { color: 'var(--color9)' })

const titleContentRow = style(row, { alignItems: 'center', gap: 'var(--c-space-2)' })

const titleContentText = style(textSize[9], singleLine, { fontWeight: '800', color: 'var(--color12)' })

const folderMessage = style(column, fill, { alignItems: 'center', justifyContent: 'center' })

const mobileShareScreen = style(column, fill, { backgroundColor: 'var(--color1)' })

const SHARE_TITLE_HEIGHT = 76
const SHARE_COMPACT_HEIGHT = 52

// A url share outlives its route: sites::read_live drops a site when its owning
// session ends, not when the port dies. So "Live" has to be asked, not assumed —
// otherwise every dead endpoint keeps a green dot and a live badge.
function shareItemBadge(item: ShareItem, liveSite: Site | undefined) {
  if (item.kind === 'folder') return 'Folder'
  if (item.kind === 'url') {
    if (liveSite) return 'Live'
    return isLoopbackUrl(item.url) ? 'Offline' : 'Link'
  }
  if (item.kind === 'session') return 'Session'
  if (item.mimeType?.startsWith('image/')) return 'Image'
  if (item.mimeType?.startsWith('video/')) return 'Video'
  return 'File'
}

function shareItemSummary(item: ShareItem) {
  if (item.kind === 'folder') return 'Browse the current shared workspace contents'
  if (item.kind === 'url') return item.url ? `Open ${item.url}` : 'Open the live shared endpoint'
  if (item.kind === 'session') return 'Open the shared agent session'
  return item.mimeType || 'Open the shared file'
}

export default function ShareScreen() {
  return <ShareListScreen />
}

export function ShareFolderScreen(props: ShareFolderRouteParams) {
  return <ShareListScreen folder={props} />
}

function ShareListScreen({ folder }: { folder?: ShareFolderRouteParams }) {
  const conformanceScenario = useConformanceScenario()
  const connection = useTeamMachineConnectionValue()
  const shares = useShares()
  const { sites } = useSites()
  const projects = useProjects()
  const pip = useFloatingPip()
  const router = useRouter()
  const insets = useSafeAreaInsets()
  const scrollY = useMobileHeaderScrollY()
  const headerScrollViewRef = useRef(null)
  const tabBarInset = useBottomChromeInset()
  const [folderState, setFolderState] = useState<
    { status: 'loading' } | { status: 'loaded'; items: ShareItem[] } | { status: 'error'; message: string }
  >({ status: 'loading' })
  const folderProjectId = folder?.projectId
  const effectivePath = folder?.path
  const fixtureFolder = conformanceScenario?.drive?.catalogId.startsWith('H')
  const workspaceProjectId = !effectivePath && !folder?.sessionId && !fixtureFolder ? folderProjectId : undefined
  const loadingFolder = !!folder && !workspaceProjectId && folderState.status === 'loading'
  const folderError = folder && !workspaceProjectId && folderState.status === 'error'
    ? folderState.message
    : undefined

  const projectName = useCallback(
    (projectId: string) => projects.rows.find((p) => p.project_id === projectId)?.name ?? projectId,
    [projects.rows]
  )

  useEffect(() => {
    if (!folderProjectId || workspaceProjectId) return
    if (fixtureFolder && conformanceScenario?.drive) {
      const items: ShareItem[] = conformanceScenario.drive.catalogId === 'H06' ? [] : [{
        id: 'conformance-folder-file',
        kind: 'file',
        title: conformanceScenario.drive.checkpointLabel,
        subtitle: conformanceScenario.drive.stateId,
        path: `${effectivePath ?? ''}/checkpoint.md`,
        mimeType: 'text/markdown',
        projectId: folderProjectId,
        sessionId: 's-codex',
        createdAtMs: conformanceScenario.nowMs,
      }]
      setFolderState({ status: 'loaded', items })
      return
    }

    let active = true
    setFolderState({ status: 'loading' })
    fetchShareFolderItems({
      connection,
      folder: {
        id: folder.shareId ?? `share-workspace-${folderProjectId}`,
        kind: 'folder',
        title: folder.title ?? folderProjectId,
        projectId: folderProjectId,
        path: effectivePath,
        sourceShareId: folder.shareId,
        sessionId: folder.sessionId,
        machineId: folder.machineId,
        createdAtMs: 0,
      },
    })
      .then((children) => {
        if (!active) return
        setFolderState({ status: 'loaded', items: children })
      })
      .catch((error: unknown) => {
        if (!active) return
        const detail = error instanceof Error ? error.message.trim() : ''
        setFolderState({
          status: 'error',
          message: detail ? `Couldn’t read this folder: ${detail}` : 'Couldn’t read this folder',
        })
      })
    return () => {
      active = false
    }
  }, [conformanceScenario, connection, folderProjectId, effectivePath, fixtureFolder, folder?.shareId, folder?.sessionId, folder?.machineId, folder?.title, workspaceProjectId])

  const rows = useMemo(() => {
    if (!folder) return buildShareRootRows(shares.items, projectName, { sites })
    if (workspaceProjectId) return buildShareFolderRows(workspaceShareItems(shares.items, workspaceProjectId))
    return buildShareFolderRows(folderState.status === 'loaded' ? folderState.items : [])
  }, [folder, folderState, shares.items, projectName, sites, workspaceProjectId])
  const overviewItems = useMemo<MobileOverviewListItem[]>(
    () => rows.map((row) => {
      if (row.kind === 'section') {
        return { type: 'section', id: row.id, title: row.label }
      }
      const item = row.item
      const liveSite = item.kind === 'url' ? findLiveSiteForShareUrl(sites, item) : undefined
      const project = item.projectId
        ? projects.rows.find((candidate) => candidate.project_id === item.projectId)
        : undefined
      const glyph = item.kind === 'folder'
        ? 'folder'
        : item.kind === 'url'
          ? 'url'
          : item.kind === 'session'
            ? 'session'
            : item.mimeType?.startsWith('image/')
              ? 'image'
              : 'file'
      return {
        type: 'card',
        id: item.id,
        title: item.title,
        subtitle: item.subtitle ?? item.url,
        summary: shareItemSummary(item),
        detail: item.kind === 'folder' ? 'Browse' : undefined,
        badge: shareItemBadge(item, liveSite),
        glyph,
        statusColor:
          item.kind === 'url'
            ? liveSite
              ? 'green9'
              : 'color8'
            : item.autoOpen
              ? 'blue9'
              : 'color8',
        accentTheme: project ? repoThemeName(project.color_slot) : undefined,
        accessibilityLabel: `Open ${item.title}`,
      }
    }),
    [projects.rows, rows, sites]
  )
  const itemById = useMemo(
    () => new Map(rows.flatMap((row) => row.kind === 'item' ? [[row.item.id, row.item] as const] : [])),
    [rows]
  )

  const headerHeight = mobileHeaderTotalHeight({
    topInset: insets.top + 8,
    titleHeight: SHARE_TITLE_HEIGHT,
    subHeaderHeight: 0,
    subHeaderGap: 0,
    contentGap: 12,
  })

  useEffect(() => {
    scrollY.set(0)
  }, [folderProjectId, effectivePath, scrollY])

  useEffect(() => {
    if (loadingFolder || rows.length === 0) scrollY.set(0)
  }, [loadingFolder, rows.length, scrollY])

  const handleOpenItem = useCallback((item: ShareItem, event?: PipPressEvent) => {
    const origin = pipPressOrigin(event)
    if (item.kind === 'url') {
      pip.openShare(item, { origin })
      return
    }
    if (item.kind === 'file') {
      if (item.autoOpen) {
        pip.openShare(item, { origin })
      } else {
        setShareFileViewer({
          item,
          viewUrl: cloudConnectionMode() === 'edge'
            ? undefined
            : shareFileViewUrl(connection, item) || undefined,
          initialContent: conformanceScenario?.drive?.catalogId === 'H04'
            ? `# ${conformanceScenario.drive.checkpointLabel}\n\n${conformanceScenario.drive.semanticAssertions.join('\n')}`
            : undefined,
        })
        router.push('/share/file-viewer')
      }
      return
    }
  }, [conformanceScenario, connection, pip, router])

  const handleOpenFolder = useCallback((item: ShareItem, event?: PipPressEvent) => {
    if (item.autoOpen) {
      pip.openShare(item, { origin: pipPressOrigin(event) })
      return
    }
    const href = shareFolderHref(item)
    if (href) router.push(href)
  }, [connection, pip, router, sites])
  const handleOpenOverviewItem = useCallback((id: string, event?: PipPressEvent) => {
    const item = itemById.get(id)
    if (!item) return
    if (item.kind === 'folder') handleOpenFolder(item, event)
    else handleOpenItem(item, event)
  }, [handleOpenFolder, handleOpenItem, itemById])

  const listContent = loadingFolder ? (
    <div data-testid="share-folder-loading" {...folderMessage} style={{ paddingTop: headerHeight }}>
      <span {...listContentText}>Loading…</span>
    </div>
  ) : folderError ? (
    <div data-testid="share-folder-error" {...folderMessage} style={{ paddingTop: headerHeight }}>
      <span {...listContentText}>{folderError}</span>
    </div>
  ) : folder && rows.length === 0 ? (
    <div data-testid="share-folder-empty" {...folderMessage} style={{ paddingTop: headerHeight }}>
      <span {...listContentText}>This folder is empty</span>
    </div>
  ) : (
    <MobileOverviewList
      items={overviewItems}
      topInset={headerHeight}
      bottomInset={Math.max(tabBarInset, insets.bottom) + 16}
      emptyTitle={folder ? 'This folder is empty' : 'Nothing shared yet'}
      emptyBody={folder ? 'This shared folder has no visible items.' : 'Shared files, folders, and live ports appear here.'}
      onOpenItem={handleOpenOverviewItem}
      scrollOffset={scrollY}
      scrollViewRef={headerScrollViewRef}
      testID="mobile-share-overview-list"
    />
  )

  const itemCount = rows.filter((r) => r.kind === 'item').length
  const singular = 'item'
  const plural = 'items'
  const title = folder?.title || 'Share'

  const titleContent = folder ? (
    <div {...titleContentRow}>
      <BackChip onPress={() => navigateBack(router)} label="Share" />
      <span {...titleContentText}>
        {title}
      </span>
    </div>
  ) : (
    <MobilePaneHeaderTitle title={title} />
  )

  return (
    <div {...mobileShareScreen} data-testid="mobile-share-screen">
      {listContent}
      <MobileAnimatedHeader
        scrollY={scrollY}
        topInset={insets.top + 8}
        titleHeight={SHARE_TITLE_HEIGHT}
        compactHeight={SHARE_COMPACT_HEIGHT}
        leftCompactScale={0.84}
        subHeaderHeight={0}
        subHeaderGap={0}
        scrollViewRef={headerScrollViewRef}
        titleLeftContent={titleContent}
        titleSubtitleContent={
          <MobilePaneHeaderCountSubtitle count={itemCount} singular={singular} plural={plural} />
        }
      />
    </div>
  )
}
