import { useParams } from 'one'
import { MachineScreen } from '~/interface/tm/mobile/next/Dashboard.native'

export default function SessionMachineRoute() {
  const { machineId } = useParams<{ machineId: string }>()
  return <MachineScreen machineId={machineId ?? ''} />
}
