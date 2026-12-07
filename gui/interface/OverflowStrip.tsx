import * as UI from 'one/ui'
import { useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { IS_LINUX, IS_MACOS } from '~/features/tm/platform'

type OverflowStripProps = {
  fade: number
  style?: {
    width?: number | string
    minWidth?: number | string
    height?: number
    marginInline?: number
    flexGrow?: number
    flexShrink?: number
  }
  children: ReactNode
}

export function OverflowStrip(props: OverflowStripProps) {
  if (IS_MACOS || IS_LINUX) return <DesktopOverflowStrip {...props} />
  const { fade, style, children } = props
  return <UI.EdgeFade left={fade} right={fade} mode="mask" style={style}>{children}</UI.EdgeFade>
}

function DesktopOverflowStrip({ fade, style, children }: OverflowStripProps) {
  const container = useRef<HTMLDivElement>(null)
  const [maskImage, setMaskImage] = useState<string>()
  useLayoutEffect(() => {
    const scroller = container.current?.children[0]
    if (!scroller) return
    const rtl = getComputedStyle(scroller).direction === 'rtl'
    const measure = () => {
      const overflow = Math.max(0, scroller.scrollWidth - scroller.clientWidth)
      const offset = Math.min(overflow, Math.abs(scroller.scrollLeft))
      const left = Math.min(fade, rtl ? overflow - offset : offset)
      const right = Math.min(fade, rtl ? offset : overflow - offset)
      const start = left >= 1 ? `transparent, black ${left}px` : 'black'
      const end = right >= 1 ? `black calc(100% - ${right}px), transparent` : 'black'
      setMaskImage(left >= 1 || right >= 1 ? `linear-gradient(to right, ${start}, ${end})` : undefined)
    }
    const observer = new ResizeObserver(measure)
    observer.observe(scroller)
    for (const child of Array.from(scroller.children)) observer.observe(child)
    scroller.addEventListener('scroll', measure)
    measure()
    return () => {
      observer.disconnect()
      scroller.removeEventListener('scroll', measure)
    }
  }, [children, fade])
  return <div ref={container} style={{ ...style, maskImage }}>{children}</div>
}
