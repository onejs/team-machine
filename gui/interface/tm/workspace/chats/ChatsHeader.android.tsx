import { style, useRouter } from 'one'
import { Android } from 'one/android'
import { fill, row, singleLine, textSize } from '~/interface/layout'
import { useOwnerStatusSheet } from '../../OwnerStatusAction'
import { workspaceFeedFilter } from '../feedState'

// a material top app bar: the title, then 48dp icon actions
const chatsHeader = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-1)',
  padding: 'var(--c-space-2) var(--c-space-1) var(--c-space-1) var(--c-space-4)',
})

const chatsTitle = style(textSize[7], fill, { fontWeight: '700', color: 'var(--color12)' })

const liveCount = style(textSize[2], singleLine, { color: 'var(--color10)', flexShrink: 0, marginRight: 4 })

const action = { width: 48, height: 48 }

// new chat is the screen's floating action button
export function ChatsHeader({ live }: { live: number }) {
  const router = useRouter()
  const status = useOwnerStatusSheet()
  return (
    <div {...chatsHeader}>
      <span {...chatsTitle}>Chats</span>
      <span {...liveCount}>{live} live</span>
      <Android.IconButton
        accessibilityLabel="Saved"
        style={action}
        onClick={() => {
          workspaceFeedFilter.set('saved')
          void router.navigate('/feed')
        }}
      >
        <Android.Icon name="bookmark" size={24} />
      </Android.IconButton>
      <Android.IconButton
        testID="owner-status-button"
        accessibilityLabel={status.count > 0 ? `Status notes, ${status.count}` : 'Status notes'}
        style={action}
        onClick={status.open}
      >
        <Android.Icon name="campaign" filled={status.count > 0} size={24} />
      </Android.IconButton>
      <Android.IconButton
        accessibilityLabel="Settings"
        style={action}
        onClick={() => void router.navigate('/settings')}
      >
        <Android.Icon name="settings" size={24} />
      </Android.IconButton>
      {status.sheet}
    </div>
  )
}
