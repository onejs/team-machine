import { style } from 'one'
import * as UI from 'one/ui'
import { column, cover, fill, quietScroll, row, scrollX } from '~/interface/layout'
import { LinearGradient } from '~/interface/LinearGradient'
import { memo, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'

const EDGE_PADDING = 12
const LEADING_GAP = 12
const TRAILING_GAP = 12
const MASK_FADE = 40
const MASK_OVERLAP = 4
const MASK_COLORS = ['transparent', 'black'] as const
const GRADIENT_START = { x: 0, y: 0.5 } as const
const GRADIENT_END = { x: 1, y: 0.5 } as const

const scrollRowHost = style(column, { width: '100%', height: '100%', position: 'relative' })

const laneScroll = style(scrollX, quietScroll, cover)

const laneContent = style(row, { alignItems: 'center', gap: 8 })

const leadingControl = style(column, { position: 'absolute', zIndex: 2, left: EDGE_PADDING, top: 0, bottom: 0, justifyContent: 'center' })
const trailingControl = style(column, { position: 'absolute', zIndex: 2, right: EDGE_PADDING, top: 0, bottom: 0, justifyContent: 'center' })

const maskFrame = { position: 'absolute', top: 0, right: 0, bottom: 0, left: 0 } as const

const maskFade = style(column, { width: MASK_FADE })

const maskRow = style(row, fill)

const maskTransparent = style(column, { backgroundColor: 'transparent' })

const maskOpaque = style(column, fill, { backgroundColor: 'black' })

// Fixed controls with a horizontally scrolling lane behind them. Used by both
// the overview filters and every workspace-scoped tab so the overlap, fade,
// and scroll behavior stay identical.
export const FixedLeadingScrollRow = memo(function FixedLeadingScrollRow({
  leading,
  trailing,
  children,
}: {
  leading?: ReactNode
  trailing?: ReactNode
  children?: ReactNode
}) {
  const [leadingWidth, setLeadingWidth] = useState(0)
  const [trailingWidth, setTrailingWidth] = useState(0)
  const leadingRef = useRef<HTMLDivElement>(null)
  const trailingRef = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const leadingElement = leadingRef.current
    const trailingElement = trailingRef.current
    const observer = new ResizeObserver((entries) => {
      for (const entry of entries) {
        const next = Math.ceil(entry.contentRect.width)
        if (entry.target === leadingElement) setLeadingWidth((current) => current === next ? current : next)
        if (entry.target === trailingElement) setTrailingWidth((current) => current === next ? current : next)
      }
    })
    if (leadingElement) observer.observe(leadingElement)
    if (trailingElement) observer.observe(trailingElement)
    return () => observer.disconnect()
  }, [!!leading, !!trailing])
  const scrollContentStyle = useMemo(
    () => ({
      paddingLeft: leading && leadingWidth ? EDGE_PADDING + leadingWidth + LEADING_GAP : EDGE_PADDING,
      paddingRight: trailing && trailingWidth ? EDGE_PADDING + trailingWidth + TRAILING_GAP : EDGE_PADDING,
    }),
    [leading, leadingWidth, trailing, trailingWidth]
  )
  const maskLeadStyle = useMemo(
    () => ({ width: Math.max(0, EDGE_PADDING + leadingWidth - MASK_OVERLAP) }),
    [leadingWidth]
  )
  const maskTrailStyle = useMemo(
    () => ({ width: Math.max(0, EDGE_PADDING + trailingWidth - MASK_OVERLAP) }),
    [trailingWidth]
  )
  const scroll = children ? (
    <div {...laneScroll}>
      <div {...laneContent} style={scrollContentStyle}>
        {children}
      </div>
    </div>
  ) : null

  return (
    <div {...scrollRowHost}>
      {scroll ? (
        (leading && leadingWidth) || (trailing && trailingWidth) ? (
          <UI.Mask
            style={maskFrame}
            maskElement={
              <div {...maskRow}>
                {leading && leadingWidth ? (
                  <>
                    <div {...maskTransparent} style={maskLeadStyle} />
                    <LinearGradient
                      colors={MASK_COLORS}
                      start={GRADIENT_START}
                      end={GRADIENT_END}
                      {...maskFade}
                    />
                  </>
                ) : null}
                <div {...maskOpaque} />
                {trailing && trailingWidth ? (
                  <>
                    <LinearGradient
                      colors={MASK_COLORS}
                      start={GRADIENT_END}
                      end={GRADIENT_START}
                      {...maskFade}
                    />
                    <div {...maskTransparent} style={maskTrailStyle} />
                  </>
                ) : null}
              </div>
            }
          >
            {scroll}
          </UI.Mask>
        ) : (
          scroll
        )
      ) : null}
      {leading ? (
        <div {...leadingControl} ref={leadingRef}>
          {leading}
        </div>
      ) : null}
      {trailing ? (
        <div {...trailingControl} ref={trailingRef}>
          {trailing}
        </div>
      ) : null}
    </div>
  )
})
