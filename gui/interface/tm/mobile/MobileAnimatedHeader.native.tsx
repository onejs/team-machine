import { useMemo, type ReactNode, type RefObject } from 'react'
import { style, type Value } from 'one'
import { Values, useValue } from 'one/values'
import { column, row } from '~/interface/layout'

export const MOBILE_HEADER_COLLAPSE_DISTANCE = 56
type MobileScrollViewRef = RefObject<unknown | null>

const headerFrame = style(column, {
  pointerEvents: 'none',
  position: 'absolute',
  top: 0,
  left: 0,
  right: 0,
  zIndex: 100,
  overflow: 'visible',
  backgroundColor: 'var(--pageBg)',
})

const headerHairline = style(column, {
  position: 'absolute',
  bottom: 0,
  left: 0,
  right: 0,
  height: 0.5,
  backgroundColor: 'var(--color6)',
  opacity: 0.35,
})

const headerTitleLeft = style(column, { minWidth: 0 })

const headerTitleFrame = style(column, { pointerEvents: 'auto', position: 'relative' })

const headerTitleLeftScale = style(column, {
  alignSelf: 'stretch',
  flexGrow: 1,
  flexShrink: 1,
  minWidth: 0,
  transformOrigin: 'top left',
})

const headerSubtitle = style(column, {
  pointerEvents: 'none',
  overflow: 'hidden',
  transformOrigin: 'top left',
})

const headerTitleRightScale = style(column, { flexShrink: 0, transformOrigin: 'top right' })

const headerSubHeader = style(column, { pointerEvents: 'auto' })

const headerTitleRow = style(row, { alignItems: 'center' })

const headerTitleRowSplit = style(headerTitleRow, { justifyContent: 'space-between' })

const headerTitleRowStart = style(headerTitleRow, { justifyContent: 'flex-start' })

// the list offset a screen writes and its header collapses on
export function useMobileHeaderScrollY(): Value<number> {
  return useValue(0)
}

export function MobileAnimatedHeader({
  scrollY,
  topInset,
  titleHeight,
  titleContent,
  titleLeftContent,
  titleSubtitleContent,
  titleRightContent,
  compactHeight = 52,
  leftCompactScale = 0.86,
  rightCompactScale = 0.94,
  rowPaddingHorizontal = 16,
  rowGap = 12,
  subtitleHeight = 22,
  subHeader,
  subHeaderHeight = 44,
  subHeaderGap = 8,
  collapseOffset,
  collapsible = true,
}: {
  scrollY?: Value<number>
  topInset: number
  titleHeight: number
  titleContent?: ReactNode
  titleLeftContent?: ReactNode
  titleSubtitleContent?: ReactNode
  titleRightContent?: ReactNode
  compactHeight?: number
  leftCompactScale?: number
  rightCompactScale?: number
  rowPaddingHorizontal?: number
  rowGap?: number
  subtitleHeight?: number
  subHeader?: ReactNode
  subHeaderHeight?: number
  subHeaderGap?: number
  collapseOffset?: number
  collapsible?: boolean
  scrollViewRef?: MobileScrollViewRef
}) {
  const offset = collapseOffset ?? Math.max(0, titleHeight - compactHeight)
  const left = titleLeftContent ?? titleContent

  // bottom-anchored chat-style lists (feed, session chat) open scrolled to the
  // bottom, so a scroll-driven collapse runs backwards — the header would start
  // compact and only expand when you scroll UP into history. those screens pass
  // collapsible={false} (and no scrollY) to keep the header fully expanded always.
  const motion = useMemo(() => {
    if (!collapsible || !scrollY) return undefined
    const over = (to: readonly number[], distance = MOBILE_HEADER_COLLAPSE_DISTANCE) =>
      Values.interpolate(scrollY, [0, distance], to, { left: 'clamp', right: 'clamp' })
    const lift = over([0, -4])
    return {
      header: { y: over([0, -offset]) },
      left: { y: lift, scale: over([1, leftCompactScale]) },
      right: { y: lift, scale: over([1, rightCompactScale]) },
      subtitle: {
        opacity: over([1, 0], MOBILE_HEADER_COLLAPSE_DISTANCE * 0.72),
        y: lift,
        scaleY: over([1, 0.72]),
      },
    }
  }, [collapsible, scrollY, offset, leftCompactScale, rightCompactScale])

  return (
    <div {...headerFrame} style={{ paddingTop: topInset }} motion={motion?.header}>
      <div {...headerTitleFrame} style={{ height: titleHeight }}>
        <div
          {...(titleRightContent ? headerTitleRowSplit : headerTitleRowStart)}
          style={{
            height: titleHeight,
            paddingLeft: rowPaddingHorizontal,
            paddingRight: rowPaddingHorizontal,
            gap: rowGap,
          }}
        >
          {left ? (
            <div {...headerTitleLeftScale} motion={motion?.left}>
              <div {...headerTitleLeft}>
                {left}
                {titleSubtitleContent ? (
                  <div {...headerSubtitle} style={{ height: subtitleHeight }} motion={motion?.subtitle}>
                    {titleSubtitleContent}
                  </div>
                ) : null}
              </div>
            </div>
          ) : null}
          {titleRightContent ? (
            <div {...headerTitleRightScale} motion={motion?.right}>
              {titleRightContent}
            </div>
          ) : null}
        </div>
      </div>
      {subHeader ? (
        <div {...headerSubHeader} style={{ height: subHeaderHeight, marginTop: subHeaderGap }}>
          {subHeader}
        </div>
      ) : null}
      <div {...headerHairline} />
    </div>
  )
}

export function mobileHeaderTotalHeight({
  topInset,
  titleHeight,
  subHeaderHeight = 44,
  subHeaderGap = 8,
  contentGap = 12,
}: {
  topInset: number
  titleHeight: number
  subHeaderHeight?: number
  subHeaderGap?: number
  contentGap?: number
}) {
  return topInset + titleHeight + subHeaderGap + subHeaderHeight + contentGap
}
