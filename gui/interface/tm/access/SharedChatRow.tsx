import { useRouter, style } from 'one'
import * as UI from 'one/ui'
import { connectLink } from '~/features/tm/access/links'
import { column, row } from '~/interface/layout'
import { renderMenuActions } from '../menuActions'
import type { OverviewListSharedItem } from '../overviewGridNativeTypes'
import { overviewTitleStyle } from '../OverviewChatTitle'
import { POINTER_ROW_INSET, POINTER_ROW_PADDING } from '../overviewRowMetrics'
import { sidebarHoverFill, sidebarPressFill } from '../style'
import { SIDEBAR_SELECTED_BACKGROUND } from '../workspace/appearance'
import { useIsValueSelected, activeSharedRoute } from '../workspace/workspaceSignals'
import { sharedChatHref, sharedChatKey } from '../workspace/chats/chatUrl'
import { confirmLeave } from './leaveSharedChats'

const trigger = style(column, { alignSelf: 'stretch' })
// one line on the same edges, height and type as the chats above it
const line = style(row, {
  height: 'var(--density-child-row)', alignItems: 'center', border: 0, borderRadius: 8,
  marginInline: POINTER_ROW_INSET, paddingInline: POINTER_ROW_PADDING, paddingBlock: 0,
  backgroundColor: {
    default: 'transparent',
    hover: `light-dark(${sidebarHoverFill('light')}, ${sidebarHoverFill('dark')})`,
    active: `light-dark(${sidebarPressFill('light')}, ${sidebarPressFill('dark')})`,
  },
})
const selectedLine = style(line, { backgroundColor: SIDEBAR_SELECTED_BACKGROUND })
const titleSize = { fontSize: 'var(--density-title-size)', lineHeight: 'var(--density-title-line)', textAlign: 'left' } as const
const title = overviewTitleStyle(titleSize)
const quiet = overviewTitleStyle({ ...titleSize, color: 'var(--color10)' })

// a chat another person shares, or the state of the link to them, under that person's group
export function SharedChatRow({ item, testID }: { item: OverviewListSharedItem; testID: string }) {
  const router = useRouter()
  const { device, target } = item
  const selected = useIsValueSelected(activeSharedRoute, target && sharedChatKey(device, target))
  const open = target ? () => void router.replace(sharedChatHref(device, target), { scroll: false })
    : item.retry ? () => connectLink(device)
    : () => confirmLeave(device)
  return (
    <UI.ContextMenu.Root>
      <UI.ContextMenu.Trigger {...trigger}>
        <UI.Button
          {...(selected ? selectedLine : line)}
          data-testid={testID}
          aria-label={[item.title, item.detail].filter(Boolean).join(', ')}
          aria-pressed={selected}
          onClick={open}
        >
          <span {...(target ? title : quiet)}>{item.retry ? `${item.title}, try again` : item.title}</span>
        </UI.Button>
      </UI.ContextMenu.Trigger>
      <UI.ContextMenu.Popup className="tm-menu">
        {renderMenuActions([{ id: 'leave', title: 'Leave…', icon: 'rectangle.portrait.and.arrow.right', onSelect: () => confirmLeave(device) }])}
      </UI.ContextMenu.Popup>
    </UI.ContextMenu.Root>
  )
}
