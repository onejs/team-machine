import { One, style, systemColor } from 'one'
import * as UI from 'one/ui'
import { Skinned } from 'one/skin'
import { memo, useCallback, useContext } from 'react'
import { ChevronRight } from '~/interface/icons/lucide'
import { IS_MACOS } from '~/features/tm/platform'
import { GROUP_SEPARATOR_HEIGHT } from './overviewGridNativeConstants'
import type { OverviewListGroupItem } from './overviewGridNativeTypes'
import { OverviewSidebarRowsContext } from './OverviewAdminRow'
import { DESKTOP_ROW_TITLE_INSET } from './overviewRowMetrics'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { column, fill, row, singleLine, textSize } from '~/interface/layout'

// desktop headers line up with the text of the inset rows under them, in a source
// list's sentence case, bold and secondary. the Mac sets the label low, with most of the
// group's air above it and a little before its first row
const DESKTOP_HEADER_INSET = DESKTOP_ROW_TITLE_INSET
const desktopGroupHeader = style(row, {
  height: GROUP_SEPARATOR_HEIGHT,
  paddingLeft: DESKTOP_HEADER_INSET,
  paddingRight: DESKTOP_HEADER_INSET,
  alignSelf: 'stretch',
  alignItems: IS_MACOS ? 'flex-end' : 'center',
  paddingBottom: IS_MACOS ? 5 : 0,
  gap: 'var(--c-space-2)',
})
const desktopGroupText = style(textSize.true, {
  fontFamily: 'system-ui',
  fontSize: 11,
  lineHeight: IS_MACOS ? '13px' : undefined,
  fontWeight: '600',
  color: systemColor.secondaryLabel,
})
const desktopGroupName = style(desktopGroupText, fill, singleLine)
const desktopGroupCount = style(desktopGroupText, { fontWeight: '400', fontVariantNumeric: 'tabular-nums' })
const mobileGroupHeader = style(row, {
  height: GROUP_SEPARATOR_HEIGHT,
  paddingLeft: 'var(--c-space-3)',
  paddingRight: 'var(--c-space-3)',
  paddingTop: 8,
  paddingBottom: 4,
  alignSelf: 'stretch',
  alignItems: 'center',
  justifyContent: 'space-between',
})
const groupLabel = style(textSize[2], fill, singleLine, {
  position: 'relative',
  minWidth: 0,
  fontFamily: 'system-ui',
  fontSize: 13,
  lineHeight: '18px',
  fontWeight: '600',
  color: 'var(--color9)',
})
const groupCount = style(textSize[2], {
  fontFamily: 'system-ui',
  fontSize: 13,
  lineHeight: '18px',
  fontWeight: '400',
  fontVariantNumeric: 'tabular-nums',
  color: 'var(--color8)',
})

const groupExpandButton = style(row, {
  alignItems: 'center',
  justifyContent: 'center',
  gap: 4,
  paddingLeft: 6,
  paddingRight: 6,
})

const groupAddButton = style(row, {
  paddingLeft: 6,
  paddingRight: 6,
  // level with the header's low label
  height: 13,
  alignItems: 'center',
  justifyContent: 'center',
})

const groupPlusButton = style(column, {
  position: 'relative',
  justifyContent: 'center',
  alignItems: 'center',
  opacity: { default: 1, active: 0.5 },
  '--one-hit-slop-top': 14,
  '--one-hit-slop-bottom': 14,
  '--one-hit-slop-left': 18,
  '--one-hit-slop-right': 18,
})

const groupPlusButtonCollapsed = style(groupPlusButton, { '--one-hit-slop-left': 0 })

const groupAddLabel = style(textSize[4], {
  color: 'var(--color10)',
  fontSize: 13,
  fontWeight: '700',
  lineHeight: '14px',
})

const groupPlusLabel = style(groupAddLabel, { fontWeight: '800' })

// an iPad sidebar's headers line up with the text of its inset rows
// a retro section bar lines its title up with the avatars and its + with the ages
const RETRO_EDGE = { paddingLeft: 12, paddingRight: 10, paddingTop: 0, paddingBottom: 0 }

function useRowsEdge() {
  const sidebar = useContext(OverviewSidebarRowsContext)
  const retro = useAppSkinId() === 'retro'
  if (retro) return RETRO_EDGE
  return sidebar ? { paddingLeft: sidebar.inset + 8, paddingRight: sidebar.inset + 8 } : undefined
}

// a collapsed group shows how many rows it hides beside its disclosure chevron,
// as a disclosure row carries its value
export const OverviewGroupSeparator = memo(function OverviewGroupSeparator({
  name,
  id,
  workspaceGroupKey,
  onNewChat,
  canCreateChat: canCreateChatTarget,
  collapsed = false,
  count,
  onToggleCollapsed,
}: Pick<OverviewListGroupItem, 'id' | 'name' | 'themeName' | 'workspaceGroupKey' | 'collapsed' | 'count'> & {
  onNewChat?: (workspaceGroupKey: string) => void
  canCreateChat: boolean
  onToggleCollapsed: (id: string) => void
}) {
  const skinId = useAppSkinId()
  const groupSkin = skinId === 'hardware' ? 'hardware.group' : 'retro.timeline.group'
  const groupTitleSkin = skinId === 'hardware' ? 'hardware.group.title' : 'retro.timeline.group.title'
  const rowsEdge = useRowsEdge()
  const toggleCollapsed = useCallback(() => onToggleCollapsed(id), [id, onToggleCollapsed])
  const canCreateChat = canCreateChatTarget && !!onNewChat
  const startNewChat = useCallback(() => {
    if (!onNewChat) return
    void One.Haptics.selection()
    onNewChat(workspaceGroupKey)
  }, [workspaceGroupKey, onNewChat])
  const expandLabel = count ? `Expand ${name}, ${count} hidden` : `Expand ${name}`
  if (IS_MACOS) {
    return (
      <Skinned skin="retro.timeline.group" {...desktopGroupHeader} data-testid={`overview-group:${id}`}>
        <UI.Button
          {...desktopGroupName}
          skin="retro.timeline.group.title"
          onClick={toggleCollapsed}
          nativeButton={false}
          render={<span />}
          aria-label={collapsed ? expandLabel : `Collapse ${name}`}
          aria-expanded={!collapsed}
        >
          {name}
        </UI.Button>
        {collapsed ? (
          <UI.Button
            {...groupExpandButton}
            data-testid={`overview-group-expand:${id}`}
            onClick={toggleCollapsed}
            aria-label={expandLabel}
          >
            {count ? <span {...desktopGroupCount}>{count}</span> : null}
            <ChevronRight size={12} color="color10" />
          </UI.Button>
        ) : null}
        {canCreateChat ? (
          <UI.Button
            {...groupAddButton}
            data-testid={`overview-group-plus:${id}`}
            aria-label={`New chat in ${name}`}
            onClick={startNewChat}
          >
            <span {...groupAddLabel}>
              +
            </span>
          </UI.Button>
        ) : null}
      </Skinned>
    )
  }

  return (
    <Skinned skin={groupSkin} {...mobileGroupHeader} style={rowsEdge} data-testid={`overview-group:${id}`}>
      <UI.Button {...groupLabel} skin={groupTitleSkin} onClick={toggleCollapsed} nativeButton={false} render={<span />}
        aria-label={collapsed ? expandLabel : `Collapse ${name}`} aria-expanded={!collapsed}>
        {name}
      </UI.Button>
      {collapsed ? (
        <UI.Button
          {...groupExpandButton}
          data-testid={`overview-group-expand:${id}`}
          onClick={toggleCollapsed}
          aria-label={expandLabel}
        >
          {count ? <span {...groupCount}>{count}</span> : null}
          <ChevronRight size={12} color="color9" />
        </UI.Button>
      ) : null}
      {canCreateChat ? (
        <UI.Button
          {...(collapsed ? groupPlusButtonCollapsed : groupPlusButton)}
          data-testid={`overview-group-plus:${id}`}
          onClick={startNewChat}
          aria-label={`New chat in ${name}`}
          style={{ marginRight: 2 }}
        >
          <span {...groupPlusLabel}>
            +
          </span>
        </UI.Button>
      ) : null}
    </Skinned>
  )
})
