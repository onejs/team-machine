import { useIsFocused, useParams } from 'one'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import { MachineScreen } from '~/interface/tm/mobile/next/Dashboard.native'

export default function MachineRoute() {
  const { id, inspectShare } = useParams<{ id: string; inspectShare?: string }>()
  const isFocused = useIsFocused()
  usePipHidden(isFocused && inspectShare === '1')
  return <MachineScreen machineId={id ?? ''} />
}
