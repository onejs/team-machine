import { useIsFocused, useParams } from 'one'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import { FleetPage } from '~/interface/tm/mobile/FleetPage.android'

export default function AccountRoute() {
  const { id, inspectShare } = useParams<{ id: string; inspectShare?: string }>()
  usePipHidden(useIsFocused() && inspectShare === '1')
  return <FleetPage scope={`account:${id ?? ''}`} />
}
