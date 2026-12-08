import './markdown.css'
import { Markdown } from 'one/markdown'
import { style } from 'one'
import { memo, useCallback } from 'react'
import { IS_MOBILE } from '~/features/tm/platform'
import { column, scrollY } from '~/interface/layout'
import { Linking } from '~/interface/platform/linking'
import { useAppTheme } from '~/interface/platform/useAppTheme'
import type { MarkdownPreviewProps } from './markdownPreviewTypes'
import { openMentionLink } from './openMentionLink'
import { SharedAttachmentMarkdown } from './mobile/SharedAttachmentMarkdown'

const BODY_INSET = 16
const DESKTOP_BODY_INSET = 24
const DESKTOP_MAX_WIDTH = 760
const TOP_INSET = 20
const previewBody = style(column, {
  minWidth: 0,
  paddingLeft: IS_MOBILE ? BODY_INSET : DESKTOP_BODY_INSET,
  paddingRight: IS_MOBILE ? BODY_INSET : DESKTOP_BODY_INSET,
  width: '100%',
  ...(IS_MOBILE ? {} : { maxWidth: DESKTOP_MAX_WIDTH, marginLeft: 'auto', marginRight: 'auto' }),
})
// a phone's markdown bleeds through the body's side padding so wide tables reach the edges
const bleed = IS_MOBILE ? style({ minWidth: 0, marginLeft: -BODY_INSET, marginRight: -BODY_INSET }) : undefined
const bleedInset = IS_MOBILE ? { left: BODY_INSET, right: BODY_INSET } : undefined
const previewClass = IS_MOBILE ? 'tm-md-preview tm-md-phone' : 'tm-md-preview'

function openPreviewLink(url: string) {
  if (!openMentionLink(url) && /^(?:https?:|mailto:)/i.test(url)) {
    void Linking.open(url).catch(console.error)
  }
}

export const MarkdownPreview = memo(function MarkdownPreview({
  source,
  topInset = 0,
  bottomInset = 0,
  transparent,
  fitContent,
  inset,
  renderBlock,
  scroll,
}: MarkdownPreviewProps) {
  const palette = useAppTheme()
  const backgroundColor = transparent ? 'transparent' : palette.color1

  const renderText = useCallback((text: string) => {
    const markdown = (
      <Markdown
        source={text}
        className={previewClass}
        renderBlock={renderBlock}
        onLinkPress={openPreviewLink}
        inset={bleedInset}
      />
    )
    return bleed ? <div {...bleed}>{markdown}</div> : markdown
  }, [renderBlock])

  const body = (
    <div
      {...previewBody}
      style={inset == null
        ? { backgroundColor, paddingTop: TOP_INSET + topInset, paddingBottom: 24 + bottomInset }
        : { backgroundColor, padding: inset }}
    >
      <SharedAttachmentMarkdown source={source} renderText={renderText} />
    </div>
  )
  return fitContent ? body : <div {...scrollY} {...scroll} style={{ backgroundColor }}>{body}</div>
})
