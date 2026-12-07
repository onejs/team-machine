/** @jsxImportSource react */
import { forwardRef, useEffect, useImperativeHandle } from 'react'
import type { MiniWebViewHandle, MiniWebViewProps } from './miniWebViewTypes'

// Mini web view (web renderer) — a sandboxed <iframe> at the exposed localhost
// URL. The `.native.tsx` (react-native-webview) variant presents the same
// `{ url, reloadKey }` surface, so callers (SiteView) are renderer-agnostic. Changing `url` or
// `reloadKey` remounts the frame, which reloads — one reload path on every
// platform.

export const MiniWebView = forwardRef<MiniWebViewHandle, MiniWebViewProps>(function MiniWebView(
  { url, reloadKey = 0, topInset = 0, lead, onNavigationStateChange },
  ref
) {
  useImperativeHandle(ref, () => ({ goBack: () => {}, goForward: () => {} }), [])
  useEffect(() => {
    onNavigationStateChange?.({ url, canGoBack: false, canGoForward: false })
  }, [url, onNavigationStateChange])

  const frame = (
    <iframe
      key={`${url}:${reloadKey}`}
      src={url}
      title={url}
      // dev servers are same-origin localhost; allow scripts + forms so the
      // previewed app actually runs. (A server sending X-Frame-Options: DENY
      // can't be framed — that's a server choice, surfaced as a blank frame.)
      sandbox="allow-scripts allow-same-origin allow-forms allow-popups allow-modals"
      // transparent so dark mode doesn't get a white flash while the framed app
      // mounts; the framed page paints its own bg (and we want the SiteView
      // theme to show through on a blank/X-Frame-Options-DENY response).
      style={{ border: 'none', width: '100%', height: '100%', flex: 1, minHeight: 0, background: 'transparent' }}
    />
  )

  if (!topInset && !lead) return frame
  return (
    <div style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0, width: '100%', paddingTop: topInset }}>
      {lead}
      {frame}
    </div>
  )
})
