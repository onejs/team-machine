import { memo, type ReactNode } from 'react'
import { style } from 'one'
import logo from '../../../assets/ios.xcassets/TeamMachineLogo.imageset/logo-tm.png?url'
import { fill, row, singleLine, textSize } from '~/interface/layout'

const mobileSessionHeaderTitleRow = style(row, { alignItems: 'flex-start', minWidth: 0, height: 22 })

const mobileSessionHeaderSubtitleRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  minWidth: 0,
})

const mobileSessionHeaderModel = style(textSize[2], singleLine, { fontWeight: '700', flexShrink: 0 })

const mobilePaneHeaderTitle = style(textSize[9], singleLine, { fontWeight: '800' })

const mobilePaneHeaderCountSubtitle = style(textSize[3], singleLine)

const mobileSessionHeaderTitle = style(textSize[4], singleLine, fill, { minWidth: 0, fontWeight: '700' })

const mobileSessionHeaderSubtitle = style(textSize[2], singleLine, fill, { minWidth: 0 })

// the chrome "tm" wordmark, replacing the plain "Sessions" title on the overview.
// the soft drop shadow is baked into the asset rather than applied as a native
// shadow: the mark is a scattered script with fine tendrils, and a view-level
// shadow would trace the opaque bounding box, not the glyph.
// intrinsic asset is 387x216 (mark + shadow padding), so height drives width.
const BRAND_LOGO_ASPECT = 387 / 216
const brandLogo = style({ display: 'block', objectFit: 'contain' })

export const MobilePaneHeaderTitle = memo(function MobilePaneHeaderTitle({
  title,
  color = 'color12',
}: {
  title: ReactNode
  color?: string
}) {
  return (
    <span {...mobilePaneHeaderTitle} style={{ color: `var(--${color})` }}>
      {title}
    </span>
  )
})

export const MobileBrandLogo = memo(function MobileBrandLogo({ height = 38 }: { height?: number }) {
  return (
    <img
      src={logo}
      // this replaces the screen's text title, so it has to stay a reachable
      // heading for VoiceOver
      {...brandLogo}
      role="heading"
      aria-label="Team Machine"
      style={{ height, width: height * BRAND_LOGO_ASPECT }}
    />
  )
})

export const MobilePaneHeaderCountSubtitle = memo(function MobilePaneHeaderCountSubtitle({
  count,
  singular,
  plural,
  color = 'color10',
}: {
  count: number
  singular: string
  plural: string
  color?: string
}) {
  return (
    <span {...mobilePaneHeaderCountSubtitle} style={{ color: `var(--${color})` }}>
      {count} live {count === 1 ? singular : plural}
    </span>
  )
})

export const MobileSessionHeaderTitle = memo(function MobileSessionHeaderTitle({
  title,
  color = 'color12',
}: {
  title: ReactNode
  color?: string
}) {
  return (
    <div {...mobileSessionHeaderTitleRow}>
      <span {...mobileSessionHeaderTitle} style={{ color: `var(--${color})` }}>
        {title}
      </span>
    </div>
  )
})

export const MobileSessionHeaderSubtitle = memo(function MobileSessionHeaderSubtitle({
  model,
  subtitle,
  color = 'color10',
}: {
  model?: ReactNode
  subtitle: ReactNode
  color?: string
}) {
  return (
    <div {...mobileSessionHeaderSubtitleRow}>
      {model ? (
        <span {...mobileSessionHeaderModel} style={{ color: `var(--${color})` }}>
          {model}
        </span>
      ) : null}
      <span {...mobileSessionHeaderSubtitle} style={{ color: `var(--${color})` }}>
        {subtitle}
      </span>
    </div>
  )
})
