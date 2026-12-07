import { FeedTab } from '~/interface/tm/ControlRoomFeed'
import { openMobileChat } from '~/interface/tm/mobile/openMobileChat'
import { TabScene } from '~/interface/tm/mobile/TabScene.android'

export default function Feed() {
  return <TabScene><FeedTab onOpenSession={openMobileChat} /></TabScene>
}
