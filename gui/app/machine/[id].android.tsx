import { useParams } from 'one'
import { FleetPage } from '~/interface/tm/mobile/FleetPage.android'

export default function MachineRoute() {
  const { id } = useParams<{ id: string }>()
  return <FleetPage scope={`machine:${id ?? ''}`} />
}
