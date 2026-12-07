import { memo } from 'react'
import { ShareFileViewer } from './ShareFileViewer'
import { ShareFolderBrowser } from './ShareFolderBrowser'
import { ShareStageHeader } from './ShareStageHeader'
import { siteForShareUrl } from './sharePip'
import type { ShareStageRequest } from './shareStage'
import { SiteView } from './SiteView'
import { style } from 'one'
import { column, fill, textSize } from '~/interface/layout'

const shareStage = style(column, fill)

const shareStageEmpty = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
  paddingLeft: 'var(--c-space-5)',
  paddingRight: 'var(--c-space-5)',
})

const shareStageEmptyMessage = style(textSize[3], { color: 'var(--color9)', textAlign: 'center' })

// One opened share, filling the stage. Each kind gets the surface that actually
// renders it: a url is a live SiteView, a folder is explorable in place, and a
// file goes to the viewer that types it (image, video, markdown, code, text).
//
// Nothing here paints a background across the content rect. Each viewer paints
// its own surface; the header is a sibling above the content, so it can be opaque.
export const ShareStageView = memo(function ShareStageView({
  request,
  onBack,
}: {
  request: ShareStageRequest
  onBack?: () => void
}) {
  const { item } = request

  if (item.kind === 'url') {
    return (
      <SiteView
        site={request.site ?? siteForShareUrl(item)}
        proxyUrl={request.proxyUrl}
        onBack={onBack}
      />
    )
  }

  if (item.kind === 'folder') {
    return <ShareFolderBrowser root={item} onBack={onBack} />
  }

  return (
    <div {...shareStage} data-testid={`share-stage-file:${item.id}`}>
      {onBack ? (
        <ShareStageHeader title={item.title} subtitle={item.subtitle ?? item.path} onBack={onBack} />
      ) : null}
      {request.viewUrl ? (
        <ShareFileViewer item={item} viewUrl={request.viewUrl} onBack={onBack ?? (() => {})} showHeader={false} />
      ) : (
        <ShareStageEmpty message="This shared file is unavailable." />
      )}
    </div>
  )
})

const ShareStageEmpty = memo(function ShareStageEmpty({ message }: { message: string }) {
  return (
    <div {...shareStageEmpty}>
      <span {...shareStageEmptyMessage}>{message}</span>
    </div>
  )
})
