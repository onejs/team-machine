import {
  ArrowLeft,
  ArrowRight,
  ExternalLink,
  Ellipsis,
  RefreshCw,
  Webhook,
} from '~/interface/icons/lucide'
import { memo, useCallback, useEffect, useRef, useState } from 'react'
import type { Site } from '~/features/tm/types'
import { GlobeIcon } from '~/interface/icons/phosphor/GlobeIcon'
import { copyText, openExternalUrl, popOutSiteUrl } from '../platform/siteActions'
import { MiniWebView } from '~/interface/tm/MiniWebView'
import { SiteActionsMenu } from './mobile/SitesList'
import type { MiniWebViewHandle, MiniWebViewNavigationState } from './miniWebViewTypes'
import { displaySiteNavigationUrl } from './siteNavigation'
import { style } from 'one'
import * as UI from 'one/ui'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'

const siteSurface = style(column, fill, { backgroundColor: 'var(--color1)' })

const siteHeader = style(row, {
  alignItems: 'center', gap: 'var(--c-space-2-5)',
  padding: 'var(--c-space-2) var(--c-space-3)', backgroundColor: 'var(--color2)',
  borderWidth: 0, borderBottomWidth: 'var(--hairline)', borderColor: 'var(--color4)', borderStyle: 'solid',
})

const siteHeaderDetails = style(column, fill, { minWidth: 0, gap: 'var(--c-space-0-5)' })

const siteTitle = style(textSize[3], singleLine, { fontWeight: '700', color: 'var(--color12)' })

const siteAddress = style(textSize[1], singleLine)

const siteIconButton = style(column, {
  position: 'relative',
  width: 36,
  height: 36,
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 'var(--c-radius-10)',
  backgroundColor: { default: 'var(--color4)', active: 'var(--color6)' },
  '--one-hit-slop': 4,
})

const siteIconButtonDisabled = style(siteIconButton, {
  opacity: 0.5,
  backgroundColor: 'var(--color3)',
})

const siteBrowser = style(column, fill)

// Shared site surface: a thin header (title · url + reload/open) over the mini
// web view. Renders the same on web, macOS and iOS — MiniWebView is
// the only renderer-specific leaf. Used by the session "Site" tab and the
// home Sites list. `proxyUrl` (when supplied by a mobile caller) is the
// daemon-origin url the native renderer loads instead of raw localhost; the
// header still shows the human-recognizable `site.url`.
export const SiteView = memo(function SiteView({
  site,
  proxyUrl,
  onBack,
}: {
  site: Site
  proxyUrl?: string
  onBack?: () => void
}) {
  const webViewRef = useRef<MiniWebViewHandle | null>(null)
  const [reloadKey, setReloadKey] = useState(0)
  const [openFailed, setOpenFailed] = useState(false)
  const [navigation, setNavigation] = useState<MiniWebViewNavigationState>({
    url: site.url,
    canGoBack: false,
    canGoForward: false,
  })
  // measured header height → the webview's top content inset, so the page's
  // first line clears the header instead of tucking under it (SITE-WEBVIEW-TOPTUCK).
  const [headerHeight, setHeaderHeight] = useState(0)
  const headerRef = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const element = headerRef.current
    if (!element) return
    const observer = new ResizeObserver(([entry]) => {
      const box = entry?.borderBoxSize[0]
      if (box) setHeaderHeight(box.blockSize)
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [])
  const reload = useCallback(() => {
    setReloadKey((n) => n + 1)
  }, [])
  const goBack = useCallback(() => webViewRef.current?.goBack(), [])
  const goForward = useCallback(() => webViewRef.current?.goForward(), [])
  // "Open" hands off to the system browser. Prefer the proxy url on a real
  // device (raw localhost wouldn't resolve there either); fall back to site.url.
  const openTarget = proxyUrl ?? site.url
  const openExternal = useCallback(() => {
    setOpenFailed(false)
    openExternalUrl(openTarget).then((ok) => {
      if (!ok) setOpenFailed(true)
    })
  }, [openTarget])
  // pop out into a new window/tab.
  const popOut = useCallback(() => {
    popOutSiteUrl(openTarget).then((ok) => {
      if (!ok) setOpenFailed(true)
    })
  }, [openTarget])
  // copy the site url to the clipboard
  const copyUrl = useCallback(() => {
    void copyText(openTarget)
  }, [openTarget])
  useEffect(() => {
    setNavigation({ url: site.url, canGoBack: false, canGoForward: false })
    setOpenFailed(false)
  }, [site.id, site.url, proxyUrl])

  const displayedUrl = openFailed
    ? "Couldn't open in browser"
    : displaySiteNavigationUrl(navigation.url, site.url, proxyUrl)

  return (
    <div {...siteSurface}>
      <div {...siteHeader} ref={headerRef}>
        {onBack ? <SiteIconButton label="Back" icon={ArrowLeft} onPress={onBack} /> : null}
        <GlobeIcon size={18} color="color10" />
        <div {...siteHeaderDetails}>
          <span {...siteTitle}>
            {site.title}
          </span>
          <span {...siteAddress} style={{ color: openFailed ? 'var(--red10)' : 'var(--color9)' }}>
            {displayedUrl}
          </span>
        </div>
        <SiteIconButton label="Back in site" icon={ArrowLeft} onPress={goBack} disabled={!navigation.canGoBack} />
        <SiteIconButton label="Forward in site" icon={ArrowRight} onPress={goForward} disabled={!navigation.canGoForward} />
        <SiteIconButton label="Reload site" icon={RefreshCw} onPress={reload} />
        <SiteIconButton label="Open in browser" icon={ExternalLink} onPress={openExternal} />
        {/* pop out — opens the site in a new window/tab */}
        <SiteIconButton label="Pop out to new window" icon={Webhook} onPress={popOut} />
        <SiteActionsMenu label="Site menu" onCopyUrl={copyUrl} onOpenExternal={openExternal} onReload={reload}>
          <div {...siteIconButton}>
            <Ellipsis size={17} color="color11" />
          </div>
        </SiteActionsMenu>
      </div>
      <div {...siteBrowser}>
        <MiniWebView
          ref={webViewRef}
          url={site.url}
          proxyUrl={proxyUrl}
          cloudSite={site}
          topInset={headerHeight}
          reloadKey={reloadKey}
          onNavigationStateChange={setNavigation}
        />
      </div>
    </div>
  )
})

const SiteIconButton = memo(function SiteIconButton({
  label,
  icon: Icon,
  onPress,
  disabled = false,
}: {
  label: string
  icon: typeof ArrowLeft
  onPress: () => void
  disabled?: boolean
}) {
  return (
    <UI.Button
      {...(disabled ? siteIconButtonDisabled : siteIconButton)}
      onClick={onPress}
      disabled={disabled}
      aria-label={label}
      aria-disabled={disabled}
    >
      <Icon size={17} color={disabled ? 'color7' : 'color11'} />
    </UI.Button>
  )
})
