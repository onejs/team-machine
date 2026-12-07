import type { ReactNode } from 'react'
import { style, systemColor } from 'one'
import * as UI from 'one/ui'
import { IS_MACOS } from '~/features/tm/platform'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'
import { SIDEBAR_SELECTED_BACKGROUND } from './workspace/appearance'

// Shared geometry for every desktop sidebar mode so rows, headers, controls,
// and dividers line up to the exact same left and right edges as Chats.
export const SIDEBAR_ROW_INSET = 6
export const SIDEBAR_TEXT_INSET = 16
export const SIDEBAR_ROW_PADDING = SIDEBAR_TEXT_INSET - SIDEBAR_ROW_INSET
export const SIDEBAR_ROW_RADIUS = 8
export const SIDEBAR_CONTROL_INSET = IS_MACOS ? 10 : 12

const rowBase = style(row, {
  marginLeft: SIDEBAR_ROW_INSET,
  marginRight: SIDEBAR_ROW_INSET,
  // a web button sizes to its content even in a block row, which pushes a long title past the pane
  width: IS_MACOS ? undefined : `calc(100% - ${SIDEBAR_ROW_INSET * 2}px)`,
  paddingLeft: SIDEBAR_ROW_PADDING,
  paddingRight: SIDEBAR_ROW_PADDING,
  paddingTop: 5,
  paddingBottom: 5,
  minHeight: 30,
  alignItems: 'center',
  gap: 8,
  borderRadius: SIDEBAR_ROW_RADIUS,
  userSelect: 'none',
  backgroundColor: {
    default: 'transparent',
    hover: IS_MACOS ? '-apple-system-quaternary-fill' : 'var(--color3)',
    active: IS_MACOS ? '-apple-system-tertiary-fill' : 'var(--color4)',
  },
})

const selectedRow = style(rowBase, {
  backgroundColor: {
    default: SIDEBAR_SELECTED_BACKGROUND,
    hover: SIDEBAR_SELECTED_BACKGROUND,
    active: SIDEBAR_SELECTED_BACKGROUND,
  },
})

const rowTextColumn = style(column, fill, { minWidth: 0, gap: 1 })
const rowLabel = style(textSize[3], singleLine, {
  fontSize: 13,
  lineHeight: '17px',
  fontWeight: '400',
  color: IS_MACOS ? '-apple-system-label' : 'var(--color12)',
})
const selectedRowLabel = style(rowLabel, {
  color: IS_MACOS ? '-apple-system-label' : 'var(--color12)',
})
const rowSubtitle = style(textSize[1], singleLine, {
  fontSize: 11,
  lineHeight: '14px',
  color: IS_MACOS ? '-apple-system-secondary-label' : 'var(--color10)',
})
const selectedRowSubtitle = style(rowSubtitle, {
  color: IS_MACOS ? '-apple-system-secondary-label' : 'var(--color11)',
})
const rowTrailing = style(row, {
  alignItems: 'center',
  gap: 6,
  flexShrink: 0,
})
const countText = style(textSize[1], singleLine, {
  fontSize: 11,
  lineHeight: '14px',
  fontVariantNumeric: 'tabular-nums',
  color: IS_MACOS ? '-apple-system-tertiary-label' : 'var(--color9)',
})
const selectedCountText = style(countText, {
  color: IS_MACOS ? '-apple-system-secondary-label' : 'var(--color11)',
})

const sectionHeader = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 8,
  paddingLeft: SIDEBAR_TEXT_INSET,
  paddingRight: SIDEBAR_TEXT_INSET,
  paddingTop: 12,
  paddingBottom: 4,
})
const sectionTitle = style(textSize[1], singleLine, {
  fontSize: 11,
  lineHeight: '15px',
  fontWeight: '600',
  color: IS_MACOS ? systemColor.secondaryLabel : 'var(--color10)',
})

const divider = style(column, {
  height: 1,
  marginLeft: SIDEBAR_TEXT_INSET,
  marginRight: SIDEBAR_TEXT_INSET,
  marginTop: 6,
  marginBottom: 4,
  backgroundColor: IS_MACOS ? systemColor.separator : 'var(--color4)',
  flexShrink: 0,
})

const controlBand = style(column, {
  paddingLeft: SIDEBAR_CONTROL_INSET,
  paddingRight: SIDEBAR_CONTROL_INSET,
  paddingBottom: 8,
  gap: 6,
  flexShrink: 0,
})

const emptyText = style(textSize[2], {
  paddingLeft: SIDEBAR_TEXT_INSET,
  paddingRight: SIDEBAR_TEXT_INSET,
  paddingTop: 12,
  paddingBottom: 12,
  color: IS_MACOS ? '-apple-system-secondary-label' : 'var(--color10)',
})

export const SIDEBAR_ICON_COLOR = IS_MACOS ? '-apple-system-secondary-label' : 'color10'
export const SIDEBAR_SELECTED_ICON_COLOR = IS_MACOS ? '-apple-system-label' : 'color12'

export function SidebarRow({
  icon,
  label,
  subtitle,
  count,
  trailing,
  selected = false,
  expanded,
  indent = 0,
  dimmed = false,
  testID,
  ariaLabel,
  onPress,
}: {
  icon?: ReactNode
  label: string
  subtitle?: string
  count?: string | number
  trailing?: ReactNode
  selected?: boolean
  expanded?: boolean
  indent?: number
  dimmed?: boolean
  testID?: string
  ariaLabel?: string
  onPress: () => void
}) {
  const rowStyle = indent || dimmed
    ? {
        ...(indent ? { paddingLeft: SIDEBAR_ROW_PADDING + indent } : null),
        ...(dimmed ? { opacity: 0.55 } : null),
      }
    : undefined
  return (
    <UI.Button
      {...(selected ? selectedRow : rowBase)}
      data-testid={testID}
      aria-label={ariaLabel ?? label}
      aria-pressed={expanded === undefined ? selected : undefined}
      aria-expanded={expanded}
      onClick={onPress}
      style={rowStyle}
    >
      {icon}
      <div {...rowTextColumn}>
        <span {...(selected ? selectedRowLabel : rowLabel)}>{label}</span>
        {subtitle ? <span {...(selected ? selectedRowSubtitle : rowSubtitle)}>{subtitle}</span> : null}
      </div>
      {count !== undefined || trailing ? (
        <div {...rowTrailing}>
          {count !== undefined ? <span {...(selected ? selectedCountText : countText)}>{count}</span> : null}
          {trailing}
        </div>
      ) : null}
    </UI.Button>
  )
}

export function SidebarSectionLabel({ title, trailing }: { title: string; trailing?: ReactNode }) {
  return (
    <div {...sectionHeader}>
      <span {...sectionTitle}>{title}</span>
      {trailing}
    </div>
  )
}

export function SidebarDivider() {
  return <div {...divider} />
}

export function SidebarControlBand({ children }: { children: ReactNode }) {
  return <div {...controlBand}>{children}</div>
}

export function SidebarEmpty({ text }: { text: string }) {
  return <span {...emptyText}>{text}</span>
}
