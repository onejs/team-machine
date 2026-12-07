import { memo, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { style } from 'one'
import { column, fill } from '~/interface/layout'
import { downloadOrShareItem } from '~/features/share/shareDownload'
import { openExternalUrl } from '~/interface/platform/siteActions'
import type { Site } from '~/features/tm/types'
import { FloatingPipCard } from './FloatingPipCard.native'
import { shareLead, useShareDecision } from './ShareDecision'
import type { FloatingPipStackProps } from './floatingPipStack'
import { MiniWebView } from '~/interface/tm/MiniWebView'
import type { MiniWebViewHandle, MiniWebViewNavigationState } from './miniWebViewTypes'
import { displaySiteNavigationUrl } from './siteNavigation'

const browserShell = style(column, fill, { backgroundColor: '#fff' })

type FloatingWebCardProps = {
  site: Site
  proxyUrl?: string
  // the session that shared this url. A live site carries its owner on the Site
  // itself, but a url share whose machine no longer exposes a site gets a
  // stand-in Site with no session on it, and that is exactly the case where the
  // reader most needs to ask the sender what happened. FloatingPip resolves it
  // once, from whichever of the two knows.
  owningSessionId?: string
  sharedAtMs?: number
  inboxQuestionId?: string
  caption?: ReactNode
  // a share restored at launch before its site is known: the frame shows, the page waits.
  resolving?: boolean
} & FloatingPipStackProps

export const FloatingWebCard = memo(function FloatingWebCard({ site, proxyUrl, owningSessionId, sharedAtMs, inboxQuestionId, caption, resolving, ...stack }: FloatingWebCardProps) {
  const decision = useShareDecision(inboxQuestionId)
  const webViewRef = useRef<MiniWebViewHandle | null>(null)
  const [navigation, setNavigation] = useState<MiniWebViewNavigationState>({
    url: proxyUrl ?? site.url,
    canGoBack: false,
    canGoForward: false,
  })
  const displayedUrl = useMemo(
    () => displaySiteNavigationUrl(navigation.url, site.url, proxyUrl),
    [navigation.url, proxyUrl, site.url]
  )

  useEffect(() => {
    setNavigation({ url: proxyUrl ?? site.url, canGoBack: false, canGoForward: false })
  }, [site.id, site.url, proxyUrl])

  // the band names the SITE, which does not change as you browse.
  const bandTitle = useMemo(() => {
    // parseSiteUrl fills an absent port with the scheme default and uses 0 for a
    // url that would not parse, so a shared public url reads "github.com:443"
    // unless those are dropped. Only a real port is part of a site's identity.
    const implicitPort = site.port === 0 || site.port === (site.scheme === 'https' ? 443 : 80)
    return {
      title: site.title || site.host,
      subtitle: implicitPort ? site.host : `${site.host}:${site.port}`,
    }
  }, [site.title, site.host, site.port, site.scheme])

  const handleDownload = useCallback(() => {
    const url = displayedUrl || site.url
    if (url) {
      void downloadOrShareItem({
        id: site.id,
        kind: 'url',
        title: site.title || displayedUrl || 'Shared link',
        url,
        createdAtMs: Date.now(),
      })
    }
  }, [displayedUrl, site])
  const shownUrl = displayedUrl || site.url
  const handleOpen = useCallback(() => {
    if (shownUrl) void openExternalUrl(shownUrl)
  }, [shownUrl])
  const browser = useMemo(() => ({
    canGoBack: navigation.canGoBack,
    canGoForward: navigation.canGoForward,
    onBack: () => webViewRef.current?.goBack(),
    onForward: () => webViewRef.current?.goForward(),
    onReload: () => webViewRef.current?.reload?.(),
  }), [navigation.canGoBack, navigation.canGoForward])

  return (
    <FloatingPipCard
      closeLabel="Close site"
      archiveLabel="Archive site"
      instanceKey={site.id}
      compactTitle={site.title || displayedUrl}
      bandTitle={bandTitle}
      bandBrowser={browser}
      bandChatSessionId={owningSessionId}
      bandReply={decision.reply}
      bandApprovalMessage={decision.reply ? 'Approved.' : undefined}
      sharedAtMs={sharedAtMs}
      {...stack}
      onDownload={handleDownload}
      copyText={shownUrl || undefined}
      onOpen={shownUrl ? handleOpen : undefined}
      openLabel="Open in the browser"
    >
      {() => (
        <div {...browserShell} data-testid="site-pip-card">
          {resolving ? null : (
            <MiniWebView
              ref={webViewRef}
              url={site.url}
              proxyUrl={proxyUrl}
              cloudSite={site}
              lead={shareLead(decision.question, caption)}
              onNavigationStateChange={setNavigation}
            />
          )}
        </div>
      )}
    </FloatingPipCard>
  )
})
