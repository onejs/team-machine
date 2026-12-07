import { IS_MOBILE } from '~/features/tm/platform'
import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { style, useSafeAreaInsets } from 'one'
import { siteProxyUrl } from '~/features/tm/sites'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import type { TeamMachineConnection, Site } from '~/features/tm/types'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { useSessions } from '~/features/session/useSession'
import { useSites } from '~/features/site/useSite'
import { popOutSiteUrl } from '~/interface/platform/siteActions'
import { useSiteCard } from '~/interface/tm/SiteCard'
import { pipPressOrigin } from '~/interface/tm/floatingPipStack'
import { column, fill, row } from '~/interface/layout'
import { SiteView } from '../SiteView'
import { MobileAnimatedHeader, mobileHeaderTotalHeight, useMobileHeaderScrollY } from './MobileAnimatedHeader'
import { MobilePaneHeaderCountSubtitle, MobilePaneHeaderTitle } from './MobileHeaderTitleContent'
import { BackChip, SitesList, SitesListView, type SitesSafeAreaInsets } from './SitesList'


const SITES_TITLE_HEIGHT = 76
const SITES_COMPACT_HEIGHT = 52

const sitesScreenViewColumn = style(column, fill, { backgroundColor: 'var(--color1)' })

const sitesScreenViewRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  paddingBottom: 'var(--c-space-2)',
  paddingLeft: 'var(--c-space-3)',
  paddingRight: 'var(--c-space-3)',
  backgroundColor: 'var(--color2)',
  borderColor: 'var(--color4)',
  borderStyle: 'solid',
  borderWidth: 0,
  borderBottomWidth: 'var(--hairline)',
})

// the home "Sites" card opens this: active sites across sessions. On web/desktop
// a tapped row opens the mini web view inline; on mobile it opens the floating
// WebView card hosted at the native root (SiteCardProvider in app/_layout).
export const SitesScreen = memo(function SitesScreen() {
  return IS_MOBILE ? <SitesScreenMobile /> : <SitesScreenDesktop />
})

function SitesScreenMobile() {
  const connection = useTeamMachineConnectionValue()
  const { sites } = useSites()
  const { open } = useSiteCard()
  const insets = useSafeAreaInsets()
  const scrollY = useMobileHeaderScrollY()
  const headerScrollViewRef = useRef(null)
  const headerHeight = mobileHeaderTotalHeight({
    topInset: insets.top + 8,
    titleHeight: SITES_TITLE_HEIGHT,
    subHeaderHeight: 0,
    subHeaderGap: 0,
    contentGap: 12,
  })
  useEffect(() => {
    if (sites.length === 0) scrollY.set(0)
  }, [sites.length, scrollY])

  return (
    <div {...sitesScreenViewColumn} data-testid="mobile-sites-screen">
      <SitesList
        showHeader={false}
        topInset={headerHeight}
        scrollViewRef={headerScrollViewRef}
        scrollOffset={scrollY}
        onOpenSite={(site, event) =>
          open(site, { proxyUrl: siteProxyUrl(connection, site), origin: pipPressOrigin(event) })
        }
      />
      <MobileAnimatedHeader
        scrollY={scrollY}
        topInset={insets.top + 8}
        titleHeight={SITES_TITLE_HEIGHT}
        compactHeight={SITES_COMPACT_HEIGHT}
        leftCompactScale={0.84}
        subHeaderHeight={0}
        subHeaderGap={0}
        scrollViewRef={headerScrollViewRef}
        titleLeftContent={<MobilePaneHeaderTitle title="Sites" />}
        titleSubtitleContent={<MobilePaneHeaderCountSubtitle count={sites.length} singular="site" plural="sites" />}
      />
    </div>
  )
}

function SitesScreenDesktop() {
  const connection = useTeamMachineConnectionValue()
  const { sites } = useSites()
  const sessions = useSessions()
  const sessionById = useMemo(
    () => new Map(sessions.rows.map((session) => [session.id, session])),
    [sessions.rows]
  )
  const safeAreaInsets = useSafeAreaInsets()
  return (
    <SitesScreenView
      sites={sites}
      connection={connection}
      sessionById={sessionById}
      safeAreaInsets={safeAreaInsets}
    />
  )
}

export type SitesScreenData = {
  sites: Site[]
  connection: TeamMachineConnection
  sessionById: ReadonlyMap<string, SessionRow>
}

export const SitesScreenView = memo(function SitesScreenView({
  sites,
  connection,
  sessionById,
  safeAreaInsets,
}: SitesScreenData & {
  safeAreaInsets: SitesSafeAreaInsets
}) {
  const insets = safeAreaInsets
  const [activeId, setActiveId] = useState<string | undefined>(undefined)
  const active = useMemo(() => sites.find((s) => s.id === activeId), [sites, activeId])

  const onPopOut = useCallback((site: Site) => {
    const url = siteProxyUrl(connection, site) ?? site.url
    void popOutSiteUrl(url)
  }, [connection])

  const onOpenSite = useCallback((site: Site) => {
    setActiveId(site.id)
  }, [])

  if (active) {
    return (
      <div {...sitesScreenViewColumn}>
        <div {...sitesScreenViewRow} style={{ paddingTop: insets.top + 6 }}>
          <BackChip onPress={() => setActiveId(undefined)} label="Sites" />
        </div>
        <SiteView site={active} proxyUrl={siteProxyUrl(connection, active)} />
      </div>
    )
  }

  return (
    <SitesListView
      sites={sites}
      sessionById={sessionById}
      safeAreaInsets={safeAreaInsets}
      onOpenSite={onOpenSite}
      onPopOut={onPopOut}
    />
  )
})
