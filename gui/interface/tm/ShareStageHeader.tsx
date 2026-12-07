import { memo } from 'react'
import { BackChip } from './mobile/SitesList'
import { style } from 'one'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'

const shareHeader = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2-5)',
  padding: 'var(--c-space-2) var(--c-space-3)',
  borderBottomWidth: 1,
  borderColor: 'var(--color4)',
  borderStyle: 'solid',
})

const shareHeaderDetails = style(column, fill, { minWidth: 0, gap: 'var(--c-space-0-5)' })

const shareHeaderSubtitle = style(textSize[1], singleLine, { color: 'var(--color9)' })
const shareHeaderTitle = style(textSize[3], { fontWeight: '700', color: 'var(--color12)' })
const singleLineShareHeaderTitle = style(shareHeaderTitle, singleLine)

// The one header above an opened share: optional back, the item's name, and
// one line of context. SiteView carries its own header (address + reload +
// menu), so a url share never renders this one. A share opened as a tab omits
// back; closing the tab is how you leave.
export const ShareStageHeader = memo(function ShareStageHeader({
  title,
  subtitle,
  onBack,
  bg = 'color2',
  wrap = false,
}: {
  title: string
  subtitle?: string
  onBack?: () => void
  bg?: 'color1' | 'color2' | 'transparent'
  wrap?: boolean
}) {
  return (
    <div {...shareHeader} style={{ backgroundColor: bg === 'transparent' ? bg : `var(--${bg})` }}>
      {onBack ? <BackChip onPress={onBack} label="Back" /> : null}
      <div {...shareHeaderDetails}>
        <span {...(wrap ? shareHeaderTitle : singleLineShareHeaderTitle)}>
          {title}
        </span>
        {subtitle ? (
          <span {...shareHeaderSubtitle}>
            {subtitle}
          </span>
        ) : null}
      </div>
    </div>
  )
})
