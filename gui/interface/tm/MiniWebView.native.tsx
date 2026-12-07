import { LoadingSurface } from '~/interface/Loader'
import { forwardRef, useCallback, useEffect, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import { registerCloudSiteProxy } from '~/features/tm/cloud/cloudLoopbackProxy'
import { isLoopbackUrl } from '~/features/tm/shareUrl'
import { MiniWebViewPage } from './MiniWebViewPage'
import type { MiniWebViewPageHandle } from './miniWebViewPageContract'
import type { MiniWebViewHandle, MiniWebViewProps } from './miniWebViewTypes'
import { style } from 'one'
import * as UI from 'one/ui'
import { useValue } from 'one/values'
import { column, fill, singleLine, textSize } from '~/interface/layout'
import './floating-pip.css'

const miniWebViewBox = style(column, fill, { backgroundColor: 'var(--color1)' })

const miniWebViewColumn = style(column, {
  position: 'absolute',
  top: 0,
  left: 0,
  right: 0,
  bottom: 0,
  alignItems: 'center',
  justifyContent: 'center',
  gap: 'var(--c-space-3)',
  paddingLeft: 'var(--c-space-6)',
  paddingRight: 'var(--c-space-6)',
  backgroundColor: 'var(--color1)',
})

const miniWebViewText = style(textSize[5], {
  fontWeight: '700',
  color: 'var(--color12)',
  textAlign: 'center',
})

const webErrorMessage = style(textSize[3], { color: 'var(--color10)', textAlign: 'center' })

const webErrorUrl = style(textSize[2], singleLine, { color: 'var(--color9)', textAlign: 'center' })

const webRetryButton = style(column, {
  position: 'relative',
  marginTop: 'var(--c-space-2)',
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  height: 40,
  justifyContent: 'center',
  borderRadius: 'var(--c-radius-6)',
  backgroundColor: { default: 'var(--accent9)', active: 'var(--accent10)' },
  '--one-hit-slop': 8,
})

const webRetryLabel = style(textSize[4], { fontWeight: '700', color: 'var(--color1)' })

const webLoading = style(column, {
  position: 'absolute',
  top: 0,
  left: 0,
  right: 0,
  bottom: 0,
  alignItems: 'center',
  justifyContent: 'center',
  pointerEvents: 'none',
})

// Mini web view (iOS renderer). On a real device `http://localhost:<port>` is
// the phone, not the daemon machine, so a loopback url is only reachable through
// a route the daemon gives us: the daemon-origin reverse proxy (`proxyUrl`, from
// sites.ts `siteProxyUrl`) or, on a cloud connection, the capability-backed
// loopback bridge. Changing the resolved url or `reloadKey` remounts → reloads.
// box-none: only the lead's own controls take touches
const webLead = style(column, { position: 'absolute', left: 0, right: 0, pointerEvents: 'none' })

export const MiniWebView = forwardRef<MiniWebViewHandle, MiniWebViewProps>(function MiniWebView(
  { url, proxyUrl, cloudSite, topInset: headerInset = 0, lead, openLinksExternally, reloadKey = 0, onNavigationStateChange },
  ref
) {
  // The bridge addresses a real daemon site row; the stand-in Site a url share
  // gets when its site is gone carries no session or machine, so this stays
  // false for it (sharePip.ts `siteForShareUrl`).
  const cloud =
    cloudConnectionMode() === 'edge' && !!(cloudSite?.machineId || cloudSite?.sessionId)
  function isDaemonRoute(raw: string | undefined): boolean {
    if (!raw) return false
    try {
      const pathname = new URL(raw).pathname
      return pathname.startsWith('/api/') || pathname.startsWith('/ws/')
    } catch {
      return false
    }
  }

  // With neither route, requesting a loopback url reaches THIS device and paints
  // a blank page — the bug this fixes. Say why instead, in the resolver's words
  // when it already knows what happened. Keyed on the url actually being loaded,
  // so typing a public address into the card's address bar still navigates.
  const unreachableReason =
    !cloud && !proxyUrl && isLoopbackUrl(url) && !isDaemonRoute(url)
      ? cloudSite?.unreachableReason ?? 'This device has no route to that machine.'
      : undefined
  const [cloudTarget, setCloudTarget] = useState<string>()
  // the lead sits in the page's top inset and follows its scroll offset, so it
  // reads as the top of the page. the page waits for its height so it first
  // lays out below it.
  const [leadHeight, setLeadHeight] = useState(0)
  const leadShift = useValue(0)
  const leadMotion = useMemo(() => ({ y: leadShift }), [leadShift])
  const leadFrame = useRef<HTMLDivElement>(null)
  // the lead's own content sets its height; read it after each render it may
  // have changed in.
  useLayoutEffect(() => {
    const frame = requestAnimationFrame(() => {
      const height = leadFrame.current?.getBoundingClientRect().height
      if (height) setLeadHeight(Math.ceil(height))
    })
    return () => cancelAnimationFrame(frame)
  })
  const topInset = headerInset + leadHeight
  const leadReady = !lead || leadHeight > 0
  const target = unreachableReason || !leadReady ? undefined : cloud ? cloudTarget : proxyUrl ?? url
  const webViewRef = useRef<MiniWebViewPageHandle>(null)
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<string | undefined>(undefined)
  const error = unreachableReason ?? loadError
  // a manual retry bumps the key so the WebView remounts and re-requests.
  const [retryKey, setRetryKey] = useState(0)

  useEffect(() => {
    if (!cloud) {
      setCloudTarget(undefined)
      return
    }
    if (!cloudSite) {
      setLoadError('This cloud site has no authenticated machine route.')
      setLoading(false)
      setCloudTarget(undefined)
      return
    }
    let active = true
    let dispose: (() => void) | undefined
    setLoading(true)
    setLoadError(undefined)
    setCloudTarget(undefined)
    registerCloudSiteProxy(cloudSite, url).then(
      (registration) => {
        if (!active) {
          registration.dispose()
          return
        }
        dispose = registration.dispose
        setCloudTarget(registration.url)
      },
      (cause) => {
        if (!active) return
        setLoading(false)
        setLoadError(cause instanceof Error ? cause.message : 'Could not start cloud site bridge.')
      },
    )
    return () => {
      active = false
      dispose?.()
    }
  }, [cloud, cloudSite, retryKey, url])
  useImperativeHandle(
    ref,
    () => ({
      goBack: () => webViewRef.current?.goBack(),
      goForward: () => webViewRef.current?.goForward(),
      reload: () => webViewRef.current?.reload(),
    }),
    []
  )

  const onRetry = useCallback(() => {
    setLoadError(undefined)
    setLoading(true)
    setRetryKey((n) => n + 1)
  }, [])

  return (
    <div {...miniWebViewBox}>
      {target ? (
        <MiniWebViewPage
          ref={webViewRef}
          key={`${target}:${reloadKey}:${retryKey}`}
          url={target}
          openLinksExternally={openLinksExternally}
          // site-webview-toptuck: keep the first line and indicator below the site's header.
          inset={{ top: topInset, left: 0, right: 0, bottom: 0 }}
          onScroll={lead ? ({ y }) => leadShift.set(-(y + topInset)) : undefined}
          onLoadStart={() => {
            setLoading(true)
            setLoadError(undefined)
          }}
          onNavigationStateChange={onNavigationStateChange}
          onLoadEnd={() => setLoading(false)}
          onError={(description) => {
            setLoading(false)
            setLoadError(description || 'Could not load this site.')
          }}
          onHttpError={(statusCode) => {
            setLoading(false)
            // only the main document should cover the preview with a load error.
            if (statusCode >= 400) setLoadError(`Server responded ${statusCode}.`)
          }}
        />
      ) : null}

      {error ? (
        <div {...miniWebViewColumn}>
          <span {...miniWebViewText}>
            Site unavailable
          </span>
          <span {...webErrorMessage}>
            {error}
          </span>
          <span {...webErrorUrl}>
            {url}
          </span>
          {/* retry re-requests the same target; with no route to request there
              is nothing for it to do, so it only shows for a load failure. */}
          {unreachableReason ? null : (
            <UI.Button {...webRetryButton} aria-label="Retry loading site" onClick={onRetry}>
              <span {...webRetryLabel}>
                Retry
              </span>
            </UI.Button>
          )}
        </div>
      ) : loading ? (
        <div {...webLoading}>
          <LoadingSurface style={{ width: '100%', height: '100%' }} />
        </div>
      ) : null}
      {lead ? (
        <div ref={leadFrame} {...webLead} style={{ top: headerInset }} motion={leadMotion}>
          <div className="tm-pip-pass" style={{ pointerEvents: 'auto' }}>
            {lead}
          </div>
        </div>
      ) : null}
    </div>
  )
})
