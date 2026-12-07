import type { ReactNode } from 'react'
import type { Site } from '~/features/tm/types'

// the surface every MiniWebView renderer shares. it lives apart from MiniWebView.tsx so a
// renderer variant (MiniWebView.desktop.tsx, .native.tsx) imports it without its own
// resolver order sending './MiniWebView' back to itself.

export type MiniWebViewNavigationState = {
  url: string
  canGoBack: boolean
  canGoForward: boolean
}

export type MiniWebViewHandle = {
  goBack: () => void
  goForward: () => void
  reload?: () => void
}

export type MiniWebViewProps = {
  // the site's canonical url (`http://localhost:<port>`). Web and desktop run on
  // the daemon machine, so this loopback url is reachable directly.
  url: string
  // a daemon-origin reverse-proxy url for the same site, used by the native
  // (real-device) renderer where `localhost` is the phone (see sites.ts
  // `siteProxyUrl`). Ignored by the web/desktop renderers, which are co-located
  // with the daemon and load `url` directly.
  proxyUrl?: string
  // Native cloud mode registers this exact Zero site row with the app-local,
  // capability-backed bridge. The bridge is unavailable without an owning
  // session/machine, so passing only a URL must never become a cloud fallback.
  cloudSite?: Site
  // points to inset the scrolled content from the top, so the page's first line
  // clears the SiteView header. Native-only (a WKWebView in the iOS nav stack
  // renders content under the header without it — SITE-WEBVIEW-TOPTUCK); the
  // web/desktop renderers lay the webview out below the header and ignore it.
  topInset?: number
  // content shown above the page that scrolls away with it (a share's
  // question). Native-only; it should pass drags through to the page.
  lead?: ReactNode
  openLinksExternally?: boolean
  reloadKey?: number
  onNavigationStateChange?: (state: MiniWebViewNavigationState) => void
}
