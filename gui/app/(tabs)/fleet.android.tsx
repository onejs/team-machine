import { useRouter } from 'one'
import { TabScene } from '~/interface/tm/mobile/TabScene.android'
import { fleetHref } from '~/interface/tm/workspace/sections'
import { FleetDetail } from '~/screens/tabs/FleetTab'

export default function Fleet() {
  const router = useRouter()
  return <TabScene><FleetDetail selection={{ select: (scope) => void router.push(fleetHref(scope)) }} /></TabScene>
}
