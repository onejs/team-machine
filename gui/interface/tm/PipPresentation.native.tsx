import type { ReactNode } from 'react'
import { style } from 'one'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'

const pipTitleText = style(textSize[4], singleLine, { textAlign: 'center' })

const pipActionRows = style(column, fill, { userSelect: 'none' })

const actionRow = style(row, fill, { alignItems: 'stretch' })
const actionRowPrimary = style(actionRow, { paddingTop: 3 })
const actionRowSecondary = style(actionRow, { paddingBottom: 2 })
const actionSlot = style(column, fill, { position: 'relative' })

const pipTitleFrame = style(column, { position: 'absolute', zIndex: 20, pointerEvents: 'none' })

const actionRule = style(column, { height: 'var(--hairline)', backgroundColor: 'rgba(127,127,127,0.3)' })
const verticalActionRule = style({
  position: 'absolute',
  left: 0,
  top: 10,
  bottom: 10,
  width: 'var(--hairline)',
  backgroundColor: 'rgba(127,127,127,0.3)',
  pointerEvents: 'none',
})

export type PipTitleFrameProps = { compact: boolean; hasAgent: boolean; children: ReactNode }
export type PipTitleTextProps = {
  compact?: boolean
  secondary?: boolean
  maxWidth: number
  children: string
}
export type PipActionRowsProps = {
  compact: boolean
  primary: ReactNode[]
  secondary: ReactNode[]
}

export function PipTitleFrame({ compact, hasAgent, children }: PipTitleFrameProps) {
  return (
    <div
      {...pipTitleFrame}
      style={{
        top: compact ? 5 : hasAgent ? -46 : -32,
        left: compact ? 10 : 0,
        right: compact ? undefined : 0,
        alignItems: compact ? 'flex-start' : 'center',
      }}
    >
      {children}
    </div>
  )
}

export function PipTitleText({ compact, secondary, maxWidth, children }: PipTitleTextProps) {
  return (
    <span
      {...pipTitleText}
      style={{ maxWidth, fontSize: secondary ? 11 : compact ? 10 : 13, lineHeight: secondary ? '14px' : compact ? '13px' : '16px', fontWeight: secondary ? '500' : '600', color: secondary ? 'var(--color11)' : 'var(--color12)' }}
    >
      {children}
    </span>
  )
}

export function PipActionRows({ compact, primary, secondary }: PipActionRowsProps) {
  return (
    <div {...pipActionRows}>
      {compact ? (
        <ActionRow>{[...primary, ...secondary]}</ActionRow>
      ) : (
        <>
          {primary.length ? <><ActionRow variant="primary">{primary}</ActionRow><div {...actionRule} /></> : null}
          <ActionRow variant="secondary">{secondary}</ActionRow>
        </>
      )}
    </div>
  )
}

function ActionRow({
  children,
  variant,
}: {
  children: ReactNode[]
  variant?: 'primary' | 'secondary'
}) {
  const rowStyle = variant === 'primary' ? actionRowPrimary : variant === 'secondary' ? actionRowSecondary : actionRow
  return (
    <div {...rowStyle}>
      {children.map((child, index) => (
        <div {...actionSlot} key={index}>
          {child}
          {index > 0 ? <div {...verticalActionRule} /> : null}
        </div>
      ))}
    </div>
  )
}
