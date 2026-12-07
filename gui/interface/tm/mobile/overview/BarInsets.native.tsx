import { useContext, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from 'react'
import { ChatsTabActive } from '../next/shellListMargin'
import { useHeaderHeight, useSafeAreaInsets } from 'one'
import { useSize } from '~/interface/useSize'
import { usePipLeftAvoidance, usePipTopAvoidance } from '../../FloatingPip'
import { useCoverDisplay } from '../coverDisplay'
import { column, row } from '~/interface/layout'

// the insets of the nearest safe-area provider, handed to a render function.
// the column width goes to the pip leaf through a ref, so a width that changes
// every frame while the sidebar slides re-renders nothing here.
export function BarInsets({ focused, wide, children }: { focused: boolean; wide: boolean; children: (insets: BarInsetsValue, measure: (element: Element | null) => void) => ReactNode }) {
  const insets = useSafeAreaInsets()
  const header = useHeaderHeight()
  const top = Math.max(insets.top, header ?? 0)
  const widthSink = useRef<(width: number) => void>(null)
  const measure = useSize((width) => widthSink.current?.(width))
  return (
    <>
      <BarPipAvoidance focused={focused} wide={wide} top={top + TOP_BAR_HEIGHT} widthSinkRef={widthSink} />
      {children({ ...insets, top, safeTop: insets.top }, measure)}
    </>
  )
}

// the pip keeps clear of the list while the chats tab shows it. a leaf of its
// own, so a tab switch re-renders this and not the board. a width change
// settles for 150 ms before it commits, so a slide commits once at its end.
// the floating card keeps below the toolbar row on the cover display.
const TOP_BAR_HEIGHT = 40

function BarPipAvoidance({ focused, wide, top, widthSinkRef }: { focused: boolean; wide: boolean; top: number; widthSinkRef: RefObject<((width: number) => void) | null> }) {
  const active = useContext(ChatsTabActive) && focused
  const cover = useCoverDisplay()
  const [width, setWidth] = useState(0)
  const settled = useRef(0)
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  useLayoutEffect(() => {
    settled.current = width
  }, [width])
  useLayoutEffect(() => {
    widthSinkRef.current = (next) => {
      clearTimeout(timer.current)
      if (settled.current === 0) setWidth(next)
      else timer.current = setTimeout(() => setWidth(next), 150)
    }
    return () => {
      widthSinkRef.current = null
      clearTimeout(timer.current)
    }
  }, [widthSinkRef])
  usePipTopAvoidance(top, active && cover)
  usePipLeftAvoidance(width, active && wide && width > 0)
  return null
}

type EdgeInsets = ReturnType<typeof useSafeAreaInsets>
type BarInsetsValue = EdgeInsets & { safeTop: number }
