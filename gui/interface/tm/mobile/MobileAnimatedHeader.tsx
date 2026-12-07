import { memo, type ReactNode, type RefObject } from 'react'
import { type Value } from 'one'
import { useValue } from 'one/values'

export const MOBILE_HEADER_COLLAPSE_DISTANCE = 56

export function useMobileHeaderScrollY(): Value<number> {
  return useValue(0)
}

export const MobileAnimatedHeader = memo(function MobileAnimatedHeader(_: {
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
  scrollViewRef?: RefObject<unknown | null>
}) {
  return null
})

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
