import { Stack } from 'one'
import { TabScene } from '~/interface/tm/mobile/TabScene.android'

export default function CodeLayout() {
  return <TabScene><Stack screenOptions={{ headerShown: false }} /></TabScene>
}
