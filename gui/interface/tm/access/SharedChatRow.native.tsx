import { router, style } from 'one'
import * as UI from 'one/ui'
import { ChevronRight } from '~/interface/icons/lucide'
import { fill, row, singleLine, textSize } from '~/interface/layout'
import { connectLink } from '~/features/tm/access/links'
import { SHARED_ROW_HEIGHT } from '../overviewGridNativeConstants'
import type { OverviewListSharedItem } from '../overviewGridNativeTypes'
import { confirmLeave } from './leaveSharedChats'

const line = style(row, {
  height: SHARED_ROW_HEIGHT, alignSelf: 'stretch', alignItems: 'center', gap: 8,
  paddingLeft: 16, paddingRight: 'var(--c-space-3)',
  opacity: { default: 1, active: 0.6 },
})
const title = style(textSize[4], fill, singleLine, { fontSize: 15, color: 'var(--color12)' })
const quiet = style(title, { color: 'var(--color10)' })
const detail = style(textSize[3], { fontSize: 13, color: 'var(--color9)' })

export function SharedChatRow({ item, testID }: { item: OverviewListSharedItem; testID: string }) {
  const { device, target } = item
  const open = target ? () => router.push(`/shared/${device}/${target}`)
    : item.retry ? () => connectLink(device)
    : () => confirmLeave(device)
  return (
    <UI.ContextMenu.Root>
      <UI.ContextMenu.Trigger>
        <UI.Button {...line} data-testid={testID} aria-label={[item.title, item.detail].filter(Boolean).join(', ')} onClick={open}>
          <span {...(target ? title : quiet)}>{item.title}</span>
          {item.detail ? <span {...detail}>{item.detail}</span> : null}
          {target ? <ChevronRight size={14} color="color8" /> : null}
        </UI.Button>
      </UI.ContextMenu.Trigger>
      <UI.ContextMenu.Popup>
        <UI.ContextMenu.Item label="Leave…" onClick={() => confirmLeave(device)}>
          <UI.ContextMenu.ItemIcon ios={{ name: 'rectangle.portrait.and.arrow.right' }} />
          Leave…
        </UI.ContextMenu.Item>
      </UI.ContextMenu.Popup>
    </UI.ContextMenu.Root>
  )
}
