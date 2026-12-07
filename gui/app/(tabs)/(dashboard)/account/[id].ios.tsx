import { useIsFocused, useParams } from 'one'
import { usePipHidden } from '~/interface/tm/FloatingPip'
import { AccountScreen } from '~/interface/tm/mobile/next/Dashboard.native'

export default function AccountRoute() {
  const { id, inspectShare } = useParams<{ id: string; inspectShare?: string }>()
  const isFocused = useIsFocused()
  usePipHidden(isFocused && inspectShare === '1')
  return <AccountScreen accountId={id ?? ''} />
}
