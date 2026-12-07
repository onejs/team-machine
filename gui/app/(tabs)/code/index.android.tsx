import { CodeTab } from '~/screens/tabs/CodeTab'
import { openMobileChat } from '~/interface/tm/mobile/openMobileChat'

export default function Code() {
  return <CodeTab onOpenSession={openMobileChat} />
}
