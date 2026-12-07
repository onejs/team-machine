import { memo, useCallback } from 'react'
import { OVERVIEW_ALL_ID, type OverviewWorkspace } from './overviewModel'
import { style } from 'one'
import * as UI from 'one/ui'
import { column, quietScroll, row, scrollX, singleLine, textSize } from '~/interface/layout'
import { OverflowStrip } from '~/interface/OverflowStrip'

const filterScroll = style(scrollX, quietScroll)
const FILTER_FADE = 16
const filterFadeBox = { flexGrow: 0, flexShrink: 0 }

const filterPills = style(row, { paddingTop: 3, paddingBottom: 3, gap: 8 })

const filterPill = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-1-5)',
  paddingLeft: 'var(--c-space-2-5)',
  paddingRight: 'var(--c-space-2-5)',
  borderRadius: 'var(--c-radius-10)',
  backgroundColor: { default: 'var(--color4)', hover: 'var(--color5)' },
  userSelect: 'none',
  opacity: { active: '0.85' },
})
const selectedFilterPill = style(filterPill, { backgroundColor: { default: 'var(--color12)', hover: 'var(--color12)' } })

const filterSpacer = style(column, { height: 4 })

const filterDot = style(column, {
  width: 8,
  height: 8,
  borderRadius: 999,
  backgroundColor: 'var(--color9)',
})

const filterCount = style(textSize[1], { fontWeight: '700' })

const filterLabel = style(textSize[2], singleLine, {
  fontWeight: '700',
  color: 'var(--color11)',
  transform: 'translateY(-1px)',
})
const selectedFilterLabel = style(filterLabel, { color: 'var(--color1)' })

// the filter / legend row: a horizontally-scrollable strip of pills — All, then one
// per workspace with its accent dot + session count. tap to scope the board; the
// colored dots are the key that decodes each card's border hue. shared by the
// desktop grid (rendered at the top of the board) and the mobile header (rendered
// as the pinned subtitle).
export const OverviewFilterRow = memo(function OverviewFilterRow({
  workspaces,
  total,
  active,
  onSelect,
  paddingHorizontal = 12,
  pillPaddingVertical = 4,
}: {
  workspaces: OverviewWorkspace[]
  total: number
  active: string
  onSelect: (id: string) => void
  paddingHorizontal?: number
  pillPaddingVertical?: number
}) {
  if (workspaces.length <= 1) {
    // a single workspace (or none) needs no filter — the board is already scoped.
    return <div {...filterSpacer} />
  }
  return (
    <OverflowStrip fade={FILTER_FADE} style={filterFadeBox}>
      <div {...filterScroll}>
      <div {...filterPills} style={{ paddingLeft: paddingHorizontal, paddingRight: paddingHorizontal }}>
        <FilterPill
          id={OVERVIEW_ALL_ID}
          label="All"
          count={total}
          selected={active === OVERVIEW_ALL_ID}
          paddingVertical={pillPaddingVertical}
          onSelect={onSelect}
        />
        {workspaces.map((ws) => (
          <FilterPill
            key={ws.id}
            id={ws.id}
            label={ws.name}
            count={ws.count}
            themeName={ws.themeName}
            selected={active === ws.id}
            paddingVertical={pillPaddingVertical}
            onSelect={onSelect}
          />
        ))}
      </div>
      </div>
    </OverflowStrip>
  )
})

const FilterPill = memo(function FilterPill({
  id,
  label,
  count,
  themeName,
  selected,
  paddingVertical,
  onSelect,
}: {
  id: string
  label: string
  count: number
  themeName?: OverviewWorkspace['themeName']
  selected: boolean
  paddingVertical: number
  onSelect: (id: string) => void
}) {
  const handlePress = useCallback(() => onSelect(id), [id, onSelect])
  return (
    <UI.Button {...(selected ? selectedFilterPill : filterPill)} style={{ paddingTop: paddingVertical, paddingBottom: paddingVertical }}
      onClick={handlePress} aria-label={`Filter: ${label}`} aria-selected={selected} data-theme={themeName}>
      {themeName ? <div {...filterDot} /> : null}
      <span {...(selected ? selectedFilterLabel : filterLabel)}>{label}</span>
      <span {...filterCount} style={{ color: selected ? 'var(--color1)' : 'var(--color9)' }}>
        {count}
      </span>
    </UI.Button>
  )
})
