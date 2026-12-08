import { memo, useCallback, useMemo, type ReactNode, type RefObject } from 'react'
import type { PipPressEvent } from '../floatingPipStack'
import { useSafeAreaInsets, type Value, style } from 'one'
import { useScrollOffset } from 'one/values'
import * as UI from 'one/ui'
import { ChevronLeft, ChevronRight, Clipboard, ExternalLink, Ellipsis, RefreshCw, Webhook } from '~/interface/icons/lucide'
import type { Site } from '~/features/tm/types'
import { useSessions } from '~/features/session/useSession'
import { useSites } from '~/features/site/useSite'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { GlobeIcon } from '~/interface/icons/phosphor/GlobeIcon'
import { copyText, openExternalUrl, popOutSiteUrl } from '~/interface/platform/siteActions'
import { sessionDisplayTitle } from '../workspaceModel'
import { MOBILE_BACK_CARET_SIZE, MOBILE_BACK_CHIP_SIZE } from './mobileVisualTokens'
import { column, fill, quietScroll, row, scrollY, singleLine, textSize } from '~/interface/layout'
import { menuPopup } from '../menuActions'

const sitesScroll = style(scrollY, quietScroll)

const sitesContent = style(column, {
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  gap: 'var(--c-space-4)',
})
const emptySitesContent = style(sitesContent, fill, { backgroundColor: 'var(--color1)' })

const headerRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  paddingTop: 'var(--c-space-1-5)',
})

const headerCopy = style(column, fill, { minWidth: 0 })

const headerTitle = style(textSize[9], { fontWeight: '800', color: 'var(--color12)' })

const headerSubtitle = style(textSize[3], singleLine, { color: 'var(--color10)' })

const mobileSitesEmpty = style(column, fill, { alignItems: 'center', justifyContent: 'center' })

const sitesEmptyMessage = style(textSize[4], { color: 'var(--color9)', textAlign: 'center' })

const sitesScreen = style(column, fill, { backgroundColor: 'var(--color1)' })

const siteRowButton = style(column, {
  position: 'relative',
  width: 36,
  height: 36,
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 'var(--c-radius-10)',
  backgroundColor: { default: 'var(--color4)', active: 'var(--color6)' },
  userSelect: 'none',
  '--one-hit-slop': 8,
})

const siteRowMenuButton = style(siteRowButton, {
  backgroundColor: { default: 'var(--color3)', active: 'var(--color6)' },
})

const backChip = style(column, {
  position: 'relative',
  width: MOBILE_BACK_CHIP_SIZE,
  height: MOBILE_BACK_CHIP_SIZE,
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 999,
  backgroundColor: { default: 'var(--color3)', active: 'var(--color5)' },
  userSelect: 'none',
  '--one-hit-slop': 8,
})

const siteList = style(column, { gap: 'var(--c-space-2-5)' })

const siteRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  padding: 'var(--c-space-3) var(--c-space-3-5)',
  minHeight: 64,
  borderRadius: 'var(--c-radius-8)',
  backgroundColor: { default: 'var(--color2)', active: 'var(--color3)' },
  borderColor: 'var(--color5)',
  borderStyle: 'solid',
  borderWidth: 'var(--hairline)',
  userSelect: 'none',
})

const siteIcon = style(column, {
  width: 34,
  height: 34,
  borderRadius: 'var(--c-radius-5)',
  alignItems: 'center',
  justifyContent: 'center',
  backgroundColor: 'var(--color4)',
})

const siteCopy = style(column, fill, { minWidth: 0, gap: 'var(--c-space-0-5)' })

const siteTitle = style(textSize[5], singleLine, { color: 'var(--color12)', fontWeight: '700' })

export type SitesSafeAreaInsets = {
  top: number
  bottom: number
}

// The Sites list surface: header + live-site rows (or an empty state). Shared by
// the web/desktop SitesScreen (which opens a tapped site inline via SiteView) and
// the iOS SitesScreen.native (which opens it in the floating WebView card) — they
// differ ONLY in `onOpenSite`, so the list/rows live here once.
export const SitesList = memo(function SitesList(props: SitesListProps) {
  const { sites } = useSites()
  const sessions = useSessions()
  const sessionById = useMemo(
    () => new Map(sessions.rows.map((session) => [session.id, session])),
    [sessions.rows]
  )
  const safeAreaInsets = useSafeAreaInsets()
  return (
    <SitesListView
      sites={sites}
      sessionById={sessionById}
      safeAreaInsets={safeAreaInsets}
      {...props}
    />
  )
})

type SitesListProps = {
  onOpenSite: (site: Site, event?: PipPressEvent) => void
  showHeader?: boolean
  topInset?: number
  scrollOffset?: Value<number>
  onPopOut?: (site: Site) => void
  scrollViewRef?: RefObject<HTMLDivElement | null>
}

export const SitesListView = memo(function SitesListView({
  sites,
  sessionById,
  safeAreaInsets,
  onOpenSite,
  showHeader = true,
  topInset,
  scrollOffset,
  onPopOut,
  scrollViewRef,
}: SitesListProps & {
  sites: Site[]
  sessionById: ReadonlyMap<string, SessionRow>
  safeAreaInsets: SitesSafeAreaInsets
}) {
  const insets = safeAreaInsets
  const contentTopInset = topInset ?? insets.top + 8
  const scrollOffsetRef = useScrollOffset(scrollOffset)
  const mergedScrollRef = useCallback(
    (node: HTMLDivElement | null) => {
      if (scrollViewRef) scrollViewRef.current = node
      return scrollOffsetRef(node)
    },
    [scrollOffsetRef, scrollViewRef]
  )

  const header = showHeader ? (
    <div {...headerRow}>
      <div {...headerCopy}>
        <span {...headerTitle}>
          Sites
        </span>
        <span {...headerSubtitle}>
          {sites.length} live {sites.length === 1 ? 'site' : 'sites'}
        </span>
      </div>
    </div>
  ) : null

  // Empty state: no list to scroll, so skip the ScrollView and center the message
  // in the space below the header (SITES-EMPTY-VPOS).
  if (sites.length === 0) {
    return (
      <div {...emptySitesContent} style={{ paddingTop: contentTopInset, paddingBottom: insets.bottom + 48 }}>
        {header}
        <div {...mobileSitesEmpty} data-testid="mobile-sites-empty">
          <span {...sitesEmptyMessage}>
            {'No live sites. An agent exposes one with “tm share <port>”.'}
          </span>
        </div>
      </div>
    )
  }

  return (
    <div {...sitesScreen}>
      <div {...sitesScroll} ref={mergedScrollRef}>
        <div {...sitesContent} style={{ paddingTop: contentTopInset, paddingBottom: insets.bottom + 48 }}>
          {header}
          <div {...siteList}>
            {sites.map((site) => (
              <SiteRow
                key={site.id}
                site={site}
                sessionTitle={sessionTitleFor(sessionById, site)}
                onOpenSite={onOpenSite}
                onPopOut={onPopOut}
              />
            ))}
          </div>
        </div>
      </div>
    </div>
  )
})

function sessionTitleFor(sessionById: ReadonlyMap<string, SessionRow>, site: Site) {
  const session = sessionById.get(site.sessionId)
  return session ? sessionDisplayTitle(session) : site.sessionId
}

const SiteRow = memo(function SiteRow({
  site,
  sessionTitle,
  onOpenSite,
  onPopOut,
}: {
  site: Site
  sessionTitle: string
  onOpenSite: (site: Site, event?: PipPressEvent) => void
  onPopOut?: (site: Site) => void
}) {
  const handlePress = useCallback((event?: PipPressEvent) => {
    onOpenSite(site, event)
  }, [onOpenSite, site])

  const copyUrl = useCallback(() => {
    void copyText(site.url)
  }, [site.url])

  const openExternal = useCallback(() => {
    void openExternalUrl(site.url)
  }, [site.url])

  const reload = useCallback(() => {
    // reopening the site remounts its SiteView
    onOpenSite(site)
  }, [onOpenSite, site])

  const popOut = useCallback(() => {
    if (onPopOut) {
      onPopOut(site)
    } else {
      void popOutSiteUrl(site.url)
    }
  }, [onPopOut, site])

  return (
    <UI.Button
      {...siteRow}
      data-testid={`site-row:${site.id}`}
      onClick={handlePress}
      nativeButton={false}
      render={<div />}
      aria-label={`Open ${site.title}`}
      aria-description={`Opens ${site.url} in a mini browser`}
    >
      <div {...siteIcon}>
        <GlobeIcon size={20} color="color11" />
      </div>
      <div {...siteCopy}>
        <span {...siteTitle}>
          {site.title}
        </span>
        <span {...headerSubtitle}>
          {site.url}, {sessionTitle}
        </span>
      </div>
      {/* pop out — opens the site in a new window */}
      <UI.Button
        {...siteRowButton}
        onClick={(event) => {
          event.stopPropagation()
          popOut()
        }}
        aria-label={`Open ${site.title} in new window`}
      >
        <Webhook size={17} color="color11" />
      </UI.Button>
      <div onClick={(event) => event.stopPropagation()}>
        <SiteActionsMenu label={`Site menu for ${site.title}`} onCopyUrl={copyUrl} onOpenExternal={openExternal} onReload={reload}>
          <div {...siteRowMenuButton}>
            <Ellipsis size={17} color="color11" />
          </div>
        </SiteActionsMenu>
      </div>
      <ChevronRight size={16} color="color10" />
    </UI.Button>
  )
})

export const SiteActionsMenu = memo(function SiteActionsMenu({
  label,
  onCopyUrl,
  onOpenExternal,
  onReload,
  children,
}: {
  label: string
  onCopyUrl: () => void
  onOpenExternal: () => void
  onReload: () => void
  children: ReactNode
}) {
  return (
    <UI.Menu.Root>
      <UI.Menu.Trigger className="tm-menu-trigger" aria-label={label}>
        {children}
      </UI.Menu.Trigger>
      {menuPopup({ align: 'end', children: (
        <>
            <UI.Menu.Item className="tm-menu-item" label="Copy URL" onClick={onCopyUrl}>
              <UI.Menu.ItemIcon ios={{ name: 'doc.on.doc' }}>
                <Clipboard size={14} color="color11" />
              </UI.Menu.ItemIcon>
              Copy URL
            </UI.Menu.Item>
            <UI.Menu.Item className="tm-menu-item" label="Open in Browser" onClick={onOpenExternal}>
              <UI.Menu.ItemIcon ios={{ name: 'safari' }}>
                <ExternalLink size={14} color="color11" />
              </UI.Menu.ItemIcon>
              Open in Browser
            </UI.Menu.Item>
            <UI.Menu.Item className="tm-menu-item" label="Reload" onClick={onReload}>
              <UI.Menu.ItemIcon ios={{ name: 'arrow.clockwise' }}>
                <RefreshCw size={14} color="color11" />
              </UI.Menu.ItemIcon>
              Reload
            </UI.Menu.Item>
        </>
      ) })}
    </UI.Menu.Root>
  )
})

export const BackChip = memo(function BackChip({ onPress, label }: { onPress: () => void; label?: string }) {
  return (
    <UI.Button {...backChip} onClick={onPress} aria-label={label ? `Back to ${label}` : 'Back'}>
      <ChevronLeft size={MOBILE_BACK_CARET_SIZE} color="color11" />
    </UI.Button>
  )
})
