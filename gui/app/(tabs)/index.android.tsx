import { style } from 'one'
import { Android } from 'one/android'
import { useEffect } from 'react'
import { hideLaunchSplash } from '~/features/tm/launchSplash'
import { DesktopLaunchSheet, useLaunchSheet } from '~/interface/tm/DesktopLaunchSheet'
import { openMobileChat } from '~/interface/tm/mobile/openMobileChat'
import { TabScene } from '~/interface/tm/mobile/TabScene.android'
import { ChatsSidebar } from '~/interface/tm/workspace/chats/ChatsSidebar'

// material's extended fab, where compose and messages put their new conversation
const fab = style({ position: 'absolute', right: 16, bottom: 16 })
// compose takes its width from layout: the icon, label and material's padding
const fabSize = { width: 148 }
const NEW_CHAT = { mode: 'new' } as const

export default function Chats() {
  useEffect(() => { hideLaunchSplash() }, [])
  const openLaunchSheet = useLaunchSheet()
  return (
    <TabScene>
      <ChatsSidebar onOpenSession={openMobileChat} />
      <div {...fab}>
        <Android.ExtendedFloatingActionButton testID="new-chat" accessibilityLabel="New chat" style={fabSize} onClick={() => openLaunchSheet?.(NEW_CHAT)}>
          <Android.ExtendedFloatingActionButton.Icon>
            <Android.Icon name="edit" size={24} />
          </Android.ExtendedFloatingActionButton.Icon>
          <Android.ExtendedFloatingActionButton.Text>
            <Android.Text text="New chat" />
          </Android.ExtendedFloatingActionButton.Text>
        </Android.ExtendedFloatingActionButton>
      </div>
      <DesktopLaunchSheet onOpen={openMobileChat} />
    </TabScene>
  )
}
